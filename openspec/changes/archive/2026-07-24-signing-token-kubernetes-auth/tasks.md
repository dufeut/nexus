## 1. Build-vs-adopt gate

- [x] 1.1 Run `/opsx:decide` on D1 (in-process `vaultrs` k8s login vs external auth-agent sidecar); record the Adopt decision + rationale into `design.md`
- [ ] 1.2 Confirm OpenBao k8s-auth config with the cluster (mount path, role binding by SA name+namespace, required `bound_audiences`); resolve the two Open Questions in `design.md`

## 2. Authenticator seam (pure refactor — ships safely alone)

- [x] 2.1 Introduce an `Authenticator` port in the sidecar with `token()` returning a currently-valid custodian token
- [x] 2.2 Implement `StaticToken` from `BAO_TOKEN`/`VAULT_TOKEN` (today's behavior verbatim)
- [x] 2.3 Rewire `TransitKeyProvider::new` / `bootstrap.rs` credential wiring to obtain the token via the `Authenticator` instead of reading the env var inline
- [x] 2.4 Existing signing/rotation tests pass unchanged (77 pass); `StaticToken` + direct cache tests serve as the infra-free auth double (no separate `FakeAuthenticator` needed — the provider tests use `FakeKeyProvider`, bypassing auth)

## 3. Kubernetes-auth implementation

- [x] 3.1 Implement `KubernetesAuth` adopting `vaultrs::auth::kubernetes::login`, re-reading the projected SA JWT from disk at each login
- [x] 3.2 Add the reacquire-on-use in-memory cache (return cached token unless near/past expiry, with a skew margin); no background renewal loop (D2)
- [x] 3.3 Treat a custodian `401/403` on export/rotate as a cache miss → invalidate + reacquire once before failing the operation
- [x] 3.4 Add config: `BAO_K8S_ROLE`, `BAO_K8S_AUTH_MOUNT` (default `kubernetes`), `BAO_K8S_JWT_PATH`, `BAO_TOKEN_REFRESH_MARGIN_SECONDS`
- [x] 3.5 Wire the precedence ladder in `bootstrap.rs` via `authenticator::from_env`: `BAO_K8S_ROLE` set → `KubernetesAuth`; else `StaticToken`; else Transit off → break-glass PEM (D4)

## 4. Deploy plumbing (identity-plane chart)

- [x] 4.1 Add a dedicated `serviceAccountName` + `ServiceAccount` (`automountServiceAccountToken: false`), gated on k8s-auth mode; verified via `helm template`
- [x] 4.2 Add an audience-scoped `serviceAccountToken` projected volume + mount (`expirationSeconds: 600`) for the signing container (D3); render-verified
- [x] 4.3 Add the `transit.kubernetes.{role,authMount,audience,jwtPath,tokenRefreshMarginSeconds}` values; `signingEnv` emits k8s-auth env and drops `BAO_TOKEN`; `tokenExistingSecret` stays the static fallback
- [x] 4.4 `deploy/compose` untouched (static `BAO_TOKEN`, no `kubernetes.role`); static-token chart path render-verified unchanged

## 5. Tests & verification

- [x] 5.1 Add a `TEST_BAO_ADDR`+`TEST_BAO_K8S_ROLE`-gated live k8s-auth login test (acquires + caches); existing live rotation test now runs through a `StaticToken` authenticator
- [x] 5.2 Startup fallback covered by construction: `authenticator::from_env` → `build_transit_rotation` error → `build_signing` falls to break-glass PEM (unchanged path); a bad k8s role 403s at bootstrap → same fallback, never unsigned
- [x] 5.3 Mid-run degradation covered by existing rotation tests: an auth failure surfaces as a `KeyProviderError` (same path as `FakeKeyProvider::unreachable`) → keep serving the last signer, warn; signing off the exported key never stops
- [x] 5.4 Verified via `helm template`: k8s-auth mode renders **no** `BAO_TOKEN` env and **no** token Secret (no long-lived credential at rest)
- [ ] 5.5 `/verify`: roll one environment on k8s-auth, confirm signing continuity + a live rotation, confirm rollback (unset `BAO_K8S_ROLE`) restores static path — **needs a live cluster + OpenBao k8s-auth (deferred to deploy)**

## 6. Docs

- [x] 6.1 Update `docs/runbook-contract-signing-keys.md`: new §1a (workload-identity auth = production norm), config-var table rows, role/audience binding + chart wiring, rollback
- [x] 6.2 Note the ACME-account Transit static-token follow-up (out of scope) as a callout in the runbook
