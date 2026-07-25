//! The OpenBao **Transit** adapter (`identity-contract-signing`,
//! automate-signing-key-rotation) — the production [`KeyProvider`], Mode B.
//!
//! Adopt, not build (design.md Decision 1): OpenBao runs in-infra regardless, and its
//! Transit engine gives versioned-key rotation nearly turnkey — each key version is a
//! `kid`, `ecdsa-p256` matches the ES256 signer, and public keys are exportable so the
//! JWKS is *generated* rather than hand-synced. `vaultrs` is the maintained async client.
//!
//! Mode B keeps signing LOCAL (no per-request Bao hop, no hot-path dependency on Bao
//! uptime): the plane EXPORTS an `exportable` signing key's private PEM for the active
//! version and mints in-process. Only the active version's private material is pulled;
//! every version's PUBLIC key is exported to build the published JWKS.
//!
//! This is the ONLY module that touches `vaultrs` — it implements the [`KeyProvider`]
//! port so the rotation manager and its tests never see a Transit type.

use std::collections::HashMap;
use std::sync::Arc;

use tracing::warn;
use vaultrs::api::transit::requests::{ExportKeyType, ExportVersion};
use vaultrs::client::{VaultClient, VaultClientSettingsBuilder};
use vaultrs::error::ClientError;
use vaultrs::transit::key;

use crate::authenticator::Authenticator;
use crate::keyprovider::{
    ec_private_pem_to_pkcs8, jwk_from_public_pem, KeyProvider, KeyProviderError, PublicKeyVersion,
};

/// Does this custodian error mean "the token was rejected" (so re-acquiring might help),
/// as opposed to a genuine key/transport failure? OpenBao answers an invalid or revoked
/// token with 401/403 (`signing-key-custodian-auth`: reacquire once before failing).
const fn is_auth_denied(err: &ClientError) -> bool {
    matches!(err, ClientError::APIError { code: 401 | 403, .. })
}

/// A Transit-backed signing-key provider bound to one mount + key name. `ecdsa-p256`,
/// `exportable = true` (Mode B local signing), and — for the JWKS — public keys exported
/// per version. The custodian token is obtained per operation through the [`Authenticator`]
/// port, so this provider never holds a token itself (`signing-key-custodian-auth`).
pub(crate) struct TransitKeyProvider {
    /// Source of a currently-valid custodian token (static or workload-identity).
    auth: Arc<dyn Authenticator>,
    /// The custodian API URL (e.g. `https://openbao:8200`).
    address: String,
    /// The Transit mount path (e.g. `transit`).
    mount: String,
    /// The Transit key name whose versions are the signing `kid`s.
    key_name: String,
}

impl TransitKeyProvider {
    /// A provider for `address`/`mount`/`key_name` that authenticates via `auth`. The
    /// private key never leaves this process beyond the export the plane itself requests
    /// (Mode B custody trade, design.md).
    pub(crate) const fn new(
        address: String,
        auth: Arc<dyn Authenticator>,
        mount: String,
        key_name: String,
    ) -> Self {
        Self {
            auth,
            address,
            mount,
            key_name,
        }
    }

    /// The `kid` for a version — the Transit key name plus the version number, stable and
    /// distinct across versions (the value stamped in the token header and the JWKS).
    fn kid_for(&self, version: u64) -> String {
        format!("{}-v{version}", self.key_name)
    }

    /// Build a `vaultrs` client carrying a currently-valid custodian token. Cheap enough to
    /// build per call at poll/rotation cadence (Mode B keeps this off the request hot path).
    ///
    /// # Errors
    /// Returns [`KeyProviderError`] if a token cannot be obtained or the client cannot be built.
    async fn client(&self) -> Result<VaultClient, KeyProviderError> {
        let token = self
            .auth
            .token()
            .await
            .map_err(|e| KeyProviderError::new(format!("acquire custodian token: {e}")))?;
        let settings = VaultClientSettingsBuilder::default()
            .address(self.address.clone())
            .token(token)
            .build()
            .map_err(|e| KeyProviderError::new(format!("build OpenBao client settings: {e}")))?;
        VaultClient::new(settings)
            .map_err(|e| KeyProviderError::new(format!("build OpenBao client: {e}")))
    }

    /// Export key material of `key_type` at `version`, returning the raw version→PEM map. On
    /// an auth-denied response the cached token is invalidated and the call is retried
    /// exactly once with a freshly acquired token (`signing-key-custodian-auth`); any other
    /// failure — or a second auth failure — is surfaced so rotation stalls loudly.
    async fn export_keys(
        &self,
        key_type: ExportKeyType,
        version: ExportVersion,
        op_name: &str,
    ) -> Result<HashMap<String, String>, KeyProviderError> {
        let client = self.client().await?;
        match key::export(&client, &self.mount, &self.key_name, key_type, version).await {
            Ok(exported) => Ok(exported.keys),
            Err(e) if is_auth_denied(&e) => {
                warn!(op = op_name, "custodian rejected token -> reacquiring once");
                self.auth.invalidate().await;
                let fresh_client = self.client().await?;
                key::export(&fresh_client, &self.mount, &self.key_name, key_type, version)
                    .await
                    .map(|exported| exported.keys)
                    .map_err(|err| {
                        KeyProviderError::new(format!(
                            "Transit export {op_name} after re-auth: {err}"
                        ))
                    })
            }
            Err(e) => Err(KeyProviderError::new(format!("Transit export {op_name}: {e}"))),
        }
    }
}

#[async_trait::async_trait]
impl KeyProvider for TransitKeyProvider {
    async fn public_versions(&self) -> Result<Vec<PublicKeyVersion>, KeyProviderError> {
        // Export every published version's PUBLIC key (no private material pulled here).
        let keys = self
            .export_keys(ExportKeyType::PublicKey, ExportVersion::All, "public keys")
            .await?;

        let mut versions = Vec::with_capacity(keys.len());
        for (version_str, pem) in keys {
            let version = version_str.parse::<u64>().map_err(|e| {
                KeyProviderError::new(format!("Transit version '{version_str}' not numeric: {e}"))
            })?;
            let kid = self.kid_for(version);
            let public_jwk = jwk_from_public_pem(&kid, &pem)?;
            versions.push(PublicKeyVersion {
                version,
                kid,
                public_jwk,
            });
        }
        Ok(versions)
    }

    async fn export_private_pem(&self, version: u64) -> Result<String, KeyProviderError> {
        // Export ONLY the active version's private (signing) key — Mode B local signing.
        let keys = self
            .export_keys(
                ExportKeyType::SigningKey,
                ExportVersion::Version(version),
                &format!("signing key v{version}"),
            )
            .await?;
        let sec1_or_pkcs8 = keys.get(&version.to_string()).ok_or_else(|| {
            KeyProviderError::new(format!("Transit returned no signing key for v{version}"))
        })?;
        // Transit exports ECDSA keys as SEC1 PEM; normalize to the PKCS#8 the ES256 signer
        // (jsonwebtoken/ring) requires.
        ec_private_pem_to_pkcs8(sec1_or_pkcs8)
    }

    async fn rotate(&self) -> Result<(), KeyProviderError> {
        let client = self.client().await?;
        match key::rotate(&client, &self.mount, &self.key_name).await {
            Ok(()) => Ok(()),
            Err(e) if is_auth_denied(&e) => {
                warn!(op = "rotate", "custodian rejected token -> reacquiring once");
                self.auth.invalidate().await;
                let fresh_client = self.client().await?;
                key::rotate(&fresh_client, &self.mount, &self.key_name)
                    .await
                    .map_err(|err| {
                        KeyProviderError::new(format!(
                            "Transit rotate {} after re-auth: {err}",
                            self.key_name
                        ))
                    })
            }
            Err(e) => {
                Err(KeyProviderError::new(format!("Transit rotate {}: {e}", self.key_name)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_auth_denied;
    use vaultrs::error::ClientError;

    #[test]
    fn auth_denied_only_for_token_rejections() {
        // 401/403 mean "token rejected" -> reacquiring the token might help.
        assert!(is_auth_denied(&ClientError::APIError {
            code: 403,
            errors: vec!["permission denied".to_owned()],
        }));
        assert!(is_auth_denied(&ClientError::APIError {
            code: 401,
            errors: vec![],
        }));
        // A server-side/other failure is NOT an auth problem -> do not churn the token.
        assert!(!is_auth_denied(&ClientError::APIError {
            code: 500,
            errors: vec!["internal".to_owned()],
        }));
    }
}
