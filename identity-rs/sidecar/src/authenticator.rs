//! The custodian **authentication port** (`signing-key-custodian-auth`). Isolates HOW the
//! signing plane proves its identity to the key custodian (OpenBao) from WHAT it does with
//! the custodian — export/rotate signing keys, in [`crate::transit`]. The `vaultrs` client
//! is constructed from whatever token this port yields; the provider never sees the auth
//! mechanism.
//!
//! Two implementations behind one port:
//!   - [`StaticToken`] — a pre-issued token from the environment (`BAO_TOKEN`/`VAULT_TOKEN`).
//!     The break-glass / lab path, for environments with no workload-identity provider.
//!   - [`KubernetesAuth`] — exchanges the pod's own projected service-account JWT for a
//!     short-lived custodian token via the custodian's Kubernetes auth method (Adopt
//!     `vaultrs::auth::kubernetes::login`, design.md Decision: custodian auth). Reacquired
//!     on use (Decision D2): the token is held only in memory, refreshed before expiry, and
//!     the SA JWT is **re-read from disk at each login** so rotated identity material is
//!     honored. No long-lived custodian secret at rest.
//!
//! Mode B means the custodian is touched only at rotation/poll boundaries, never on the
//! request hot path — so a token that cannot be obtained stalls only rotation (a loud
//! warning), never signing (spec: custodian-auth failure never produces unsigned traffic).

use std::env;
use std::fmt;
use std::sync::Arc;

use tokio::fs;
use tokio::sync::Mutex;
use tokio::time::{Duration, Instant};
use tracing::info;
use vaultrs::auth::kubernetes;
use vaultrs::client::{VaultClient, VaultClientSettingsBuilder};

/// An authentication failure — opaque (message for logs only), mirroring
/// [`crate::keyprovider::KeyProviderError`]: no token material leaks to callers. The
/// provider maps this to a `KeyProviderError`, which the rotation manager treats as
/// "cannot refresh" — keep serving the last signer, warn, never serve unsigned.
#[derive(Debug)]
pub(crate) struct AuthError(String);

impl AuthError {
    /// Wrap a human-readable reason.
    pub(crate) const fn new(message: String) -> Self {
        Self(message)
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The port the Transit provider obtains its custodian token through. Implemented by
/// [`StaticToken`] (env token) and [`KubernetesAuth`] (workload-identity login).
#[async_trait::async_trait]
pub(crate) trait Authenticator: Send + Sync {
    /// A currently-valid custodian token, acquiring or refreshing as needed.
    ///
    /// # Errors
    /// Returns [`AuthError`] if a fresh credential cannot be obtained.
    async fn token(&self) -> Result<String, AuthError>;

    /// Drop any cached credential so the next [`Authenticator::token`] re-acquires — called
    /// after the custodian rejects a token mid-operation (revoked/stale before its
    /// advertised lease). A no-op for a static token.
    async fn invalidate(&self);
}

/// A pre-issued static custodian token from the environment — the break-glass / lab path.
/// Held for the process lifetime; `invalidate` is a no-op (there is nothing to re-acquire).
pub(crate) struct StaticToken(String);

impl StaticToken {
    /// Wrap the operator-supplied token.
    pub(crate) const fn new(token: String) -> Self {
        Self(token)
    }
}

#[async_trait::async_trait]
impl Authenticator for StaticToken {
    async fn token(&self) -> Result<String, AuthError> {
        Ok(self.0.clone())
    }

    async fn invalidate(&self) {}
}

/// The most recently acquired custodian token and when it expires (monotonic clock).
struct Cached {
    /// The custodian token as returned by the login exchange.
    token: String,
    /// When the token's lease ends — re-acquired once within `refresh_margin` of this.
    expires_at: Instant,
}

/// Kubernetes-auth custodian authentication (Adopt `vaultrs::auth::kubernetes::login`).
/// Logs in with the pod's projected service-account JWT, caches the returned short-lived
/// token in memory, and re-acquires lazily when it is within `refresh_margin` of expiry —
/// no background renewal loop (Decision D2). The SA JWT is re-read from disk at each login.
pub(crate) struct KubernetesAuth {
    /// The custodian API URL (e.g. `https://openbao:8200`).
    address: String,
    /// The custodian's Kubernetes auth mount (e.g. `kubernetes`).
    auth_mount: String,
    /// The custodian role bound to this plane's service account.
    role: String,
    /// Path to the pod's audience-scoped projected service-account JWT.
    jwt_path: String,
    /// Re-acquire once the token is within this margin of expiry (covers clock skew and the
    /// time an operation needs the token to stay valid).
    refresh_margin: Duration,
    /// The cached token, if any — the only place a custodian token lives.
    cache: Mutex<Option<Cached>>,
}

impl KubernetesAuth {
    /// Build the authenticator for `role`, presenting the JWT at `jwt_path` to the
    /// `auth_mount` on `address`, re-acquiring within `refresh_margin_secs` of expiry.
    pub(crate) fn new(
        address: String,
        auth_mount: String,
        role: String,
        jwt_path: String,
        refresh_margin_secs: u64,
    ) -> Self {
        Self {
            address,
            auth_mount,
            role,
            jwt_path,
            refresh_margin: Duration::from_secs(refresh_margin_secs),
            cache: Mutex::new(None),
        }
    }

    /// A token-less `vaultrs` client used only for the (unauthenticated) login call.
    fn login_client(&self) -> Result<VaultClient, AuthError> {
        let settings = VaultClientSettingsBuilder::default()
            .address(self.address.clone())
            .build()
            .map_err(|e| AuthError::new(format!("build login client settings: {e}")))?;
        VaultClient::new(settings).map_err(|e| AuthError::new(format!("build login client: {e}")))
    }
}

#[async_trait::async_trait]
impl Authenticator for KubernetesAuth {
    async fn token(&self) -> Result<String, AuthError> {
        // Fast path: return a cached token still comfortably before expiry. Scoped so the
        // lock is released before the (slow) login await below.
        {
            let guard = self.cache.lock().await;
            if let Some(token) = guard.as_ref().and_then(|cached| {
                (cached.expires_at > Instant::now() + self.refresh_margin)
                    .then(|| cached.token.clone())
            }) {
                return Ok(token);
            }
        }
        // Slow path — (re)acquire: re-read the projected SA JWT from disk (it rotates under
        // us), then exchange it for a fresh custodian token.
        let jwt = fs::read_to_string(&self.jwt_path).await.map_err(|e| {
            AuthError::new(format!("read service-account token {}: {e}", self.jwt_path))
        })?;
        let client = self.login_client()?;
        let auth = kubernetes::login(&client, &self.auth_mount, &self.role, jwt.trim())
            .await
            .map_err(|e| {
                AuthError::new(format!(
                    "kubernetes login (mount={}, role={}): {e}",
                    self.auth_mount, self.role
                ))
            })?;
        // A lease of 0 would mean "never near expiry" — floor at 1s so it is always treated
        // as short-lived and re-acquired.
        let lease = Duration::from_secs(auth.lease_duration.max(1));
        info!(
            role = self.role,
            lease_s = auth.lease_duration,
            "acquired custodian token via kubernetes auth"
        );
        let token = auth.client_token;
        let mut guard = self.cache.lock().await;
        *guard = Some(Cached {
            token: token.clone(),
            expires_at: Instant::now() + lease,
        });
        drop(guard);
        Ok(token)
    }

    async fn invalidate(&self) {
        *self.cache.lock().await = None;
    }
}

/// Resolve the custodian authenticator from the environment (precedence, design.md D4):
///   1. **Kubernetes auth** when `BAO_K8S_ROLE` is set — the workload-identity path.
///   2. **Static token** from `BAO_TOKEN`/`VAULT_TOKEN` — break-glass / lab.
///   3. `None` — no custodian credential configured (caller falls back to break-glass PEM).
///
/// `address` is the already-resolved custodian API URL (shared with the provider).
pub(crate) fn from_env(address: &str) -> Option<Arc<dyn Authenticator>> {
    if let Some(role) = env::var("BAO_K8S_ROLE").ok().filter(|v| !v.is_empty()) {
        let auth_mount =
            env::var("BAO_K8S_AUTH_MOUNT").unwrap_or_else(|_| "kubernetes".to_owned());
        let jwt_path = env::var("BAO_K8S_JWT_PATH")
            .unwrap_or_else(|_| "/var/run/secrets/openbao/serviceaccount/token".to_owned());
        let refresh_margin_secs = env::var("BAO_TOKEN_REFRESH_MARGIN_SECONDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(30);
        info!(
            role,
            auth_mount, jwt_path, "custodian auth: kubernetes workload identity"
        );
        return Some(Arc::new(KubernetesAuth::new(
            address.to_owned(),
            auth_mount,
            role,
            jwt_path,
            refresh_margin_secs,
        )));
    }
    if let Some(token) = env::var("BAO_TOKEN")
        .or_else(|_| env::var("VAULT_TOKEN"))
        .ok()
        .filter(|v| !v.is_empty())
    {
        info!("custodian auth: static token (break-glass / lab)");
        return Some(Arc::new(StaticToken::new(token)));
    }
    None
}

#[cfg(test)]
mod tests {
    //! Infra-free coverage of the reacquire cache (Decision D2). No network or filesystem
    //! is reached on the fast path; the slow path is forced to fail on a missing JWT so we
    //! can assert a *stale* token is never served.
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        reason = "test-only: asserting on values known to be present"
    )]

    use super::{Authenticator, Cached, KubernetesAuth, StaticToken};
    use tokio::time::{Duration, Instant};

    /// A `KubernetesAuth` whose slow path always fails (the JWT path does not exist), so any
    /// call that is NOT served from the fast-path cache surfaces as an error.
    fn k8s_auth(refresh_margin_secs: u64) -> KubernetesAuth {
        KubernetesAuth::new(
            "http://127.0.0.1:1".to_owned(),
            "kubernetes".to_owned(),
            "identity-plane".to_owned(),
            "/nonexistent/serviceaccount/token".to_owned(),
            refresh_margin_secs,
        )
    }

    #[tokio::test]
    async fn static_token_returns_value_and_invalidate_is_noop() {
        let auth = StaticToken::new("s3cr3t".to_owned());
        assert_eq!(auth.token().await.unwrap(), "s3cr3t");
        auth.invalidate().await;
        assert_eq!(auth.token().await.unwrap(), "s3cr3t");
    }

    #[tokio::test]
    async fn serves_cached_token_comfortably_before_expiry() {
        let auth = k8s_auth(30);
        *auth.cache.lock().await = Some(Cached {
            token: "cached".to_owned(),
            expires_at: Instant::now() + Duration::from_hours(1),
        });
        // Well before expiry -> the fast path returns it without touching the (missing) JWT.
        assert_eq!(auth.token().await.unwrap(), "cached");
    }

    #[tokio::test]
    async fn reacquires_when_within_refresh_margin_of_expiry() {
        let auth = k8s_auth(30);
        *auth.cache.lock().await = Some(Cached {
            token: "stale".to_owned(),
            expires_at: Instant::now() + Duration::from_secs(1),
        });
        // Inside the 30s margin -> must NOT serve "stale"; it reacquires and fails on the
        // missing JWT rather than hand back an about-to-expire token.
        assert!(auth.token().await.is_err());
    }

    #[tokio::test]
    async fn invalidate_forces_reacquisition() {
        let auth = k8s_auth(30);
        *auth.cache.lock().await = Some(Cached {
            token: "cached".to_owned(),
            expires_at: Instant::now() + Duration::from_hours(1),
        });
        auth.invalidate().await;
        // Cache cleared -> the next call reacquires (and fails on the missing JWT).
        assert!(auth.token().await.is_err());
    }

    /// The real wire path against a live OpenBao Kubernetes auth backend. Skipped silently
    /// unless `TEST_BAO_ADDR` + `TEST_BAO_K8S_ROLE` + `TEST_BAO_K8S_JWT_PATH` are set, so CI
    /// stays green without a server. Proves a projected JWT exchanges for a usable token and
    /// that a second call is served from the cache (same token, no second login).
    #[tokio::test]
    async fn live_kubernetes_login_acquires_and_caches() {
        use std::env;

        use rustls::crypto::ring;

        let (Ok(address), Ok(role), Ok(jwt_path)) = (
            env::var("TEST_BAO_ADDR"),
            env::var("TEST_BAO_K8S_ROLE"),
            env::var("TEST_BAO_K8S_JWT_PATH"),
        ) else {
            return;
        };
        drop(ring::default_provider().install_default());
        let mount = env::var("TEST_BAO_K8S_AUTH_MOUNT").unwrap_or_else(|_| "kubernetes".to_owned());
        // A wide margin so the second call is a guaranteed cache hit.
        let auth = KubernetesAuth::new(address, mount, role, jwt_path, 5);

        let first = auth.token().await.expect("live kubernetes login");
        assert!(!first.is_empty(), "login returns a non-empty token");
        let second = auth.token().await.expect("cached token");
        assert_eq!(first, second, "the second call is served from the cache");
    }
}
