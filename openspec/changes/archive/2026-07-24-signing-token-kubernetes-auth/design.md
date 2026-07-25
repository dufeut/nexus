## Context

The identity sidecar signs the per-request identity contract (ES256 JWS) with a key held
in OpenBao Transit. It runs in **Mode B**: it *exports* the active private key from
Transit and signs **locally**, touching Transit only at rotation/poll boundaries — never
on the request hot path (`identity-rs/sidecar/src/transit.rs`, `rotation.rs`).

Authentication to Transit today is a **static long-lived token**:
- read from `BAO_TOKEN` (fallback `VAULT_TOKEN`) at `bootstrap.rs:147-149`;
- fixed into the `vaultrs` client via `VaultClientSettingsBuilder::token(...)` at
  `transit.rs:43-53`, used verbatim for the process lifetime;
- **no renewal, no re-auth on 403** anywhere in `transit.rs` / `rotation.rs`;
- injected in prod as a Kubernetes `Secret` env var (`identity-plane` helm
  `_helpers.tpl:270-274`, `signing.yaml:54-64`); the lab uses the dev `root` token.

The pod has **no `serviceAccountName` and no projected token volume** today (zero matches
across `deploy/helm/**`) — it runs on the cluster `default` service account. Both the
chart header (`signing.yaml:8-9`) and the runbook (`docs/runbook-contract-signing-keys.md:65-66`)
already prescribe the fix — "bind to a Kubernetes-auth role for the plane's service
account" — but nobody finished it.

`vaultrs` 0.8.0 (`identity-rs/Cargo.toml:82`) ships native Kubernetes auth:
`vaultrs::auth::kubernetes::login(client, mount, role, jwt) -> AuthInfo{client_token,
lease_duration, renewable}`, plus `Client::set_token`. Not feature-gated by our
`default-features = false`.

## Goals / Non-Goals

**Goals:**
- Remove the last long-lived static secret over the signing key; bound credential
  exposure to a short lease.
- Preserve every existing signing invariant: fail-loud, break-glass PEM fallback, the
  two-key overlap rotation guarantee, no change to the request hot path.
- Keep the lab/compose static-token flow working, selected by config (reversible).
- Add the minimum deploy plumbing (service account + audience-scoped projected token).

**Non-Goals:**
- No change to key *rotation* lifecycle, JWKS serving, or the `KeyProvider` port shape.
- No move off OpenBao Transit; no new KMS.
- The ACME-account Transit consumer (`deploy/caddy/acme-account-transit-init.sh`, a
  different plane, same static-`root` smell) — noted, deferred.
- No mTLS / edge↔box work (that is the parked D program).

## Decisions

### Decision: custodian authentication — Adopt `vaultrs` native Kubernetes auth login (in-process)

- **Status**: approved (`/opsx:decide`, 2026-07-24)
- **Why**: lightest option on k3s — no new container, mutating webhook, CSI driver, or CRD;
  reuses the `vaultrs` dependency the sidecar already ships, which natively speaks k8s-auth
  against OpenBao. Keeps identity pods single-container. Adopting a critical auth flow beats
  hand-rolling it.
- **Considered**: *OpenBao Agent Injector sidecar* (Rent+Adopt) — battle-tested renewal but
  +1 container per identity pod + a cluster mutating webhook + memory token volume; the
  per-pod weight the k3s "keep it light" constraint rules out, and its only edge (someone
  else owns renewal) is neutralized by D2's reacquire-on-use. *Hand-rolled login vs OpenBao's
  k8s-auth HTTP endpoint* (Build) — re-implements a security-critical flow `vaultrs` already
  does; hard-rejected.
- **Isolation**: the `Authenticator` port (D1) — `KubernetesAuth` wraps
  `vaultrs::auth::kubernetes::login`; the custodian client and `KeyProvider`/rotation surface
  never see the auth mechanism.
- **Related infra (Rent, no gate)**: workload-identity issuance = Kubernetes projected
  service-account tokens; platform-provided, consumed as-is (D3 audience-scopes them).

### D1 — Own the token in-process; adopt `vaultrs` native k8s login. (build-vs-adopt gate → resolved above)

**Choice:** introduce an `Authenticator` seam in front of the `vaultrs` client inside the
sidecar, with two implementations — `KubernetesAuth` (adopts
`vaultrs::auth::kubernetes::login`) and `StaticToken` (today's env token). Reject the
external auth-agent sidecar.

**Alternatives considered:**
- *OpenBao/vault-agent sidecar* (Rent the whole auth problem): agent does auto-auth +
  renewal, writes a token to a shared volume, Rust reads a warm file. Battle-tested
  renewal, zero Rust auth code — but adds a **second container to every identity pod**,
  an agent HCL config to maintain, and a shared-token volume. Permanently breaks the
  single-container invariant and cuts against the standing "fewest moving parts" bar. Not
  justified when we already depend on `vaultrs` and it already speaks k8s-auth.
- *Bolt token logic directly into `TransitKeyProvider`*: fuses auth with key-export/
  rotate — the exact coupling this change exists to separate. Rejected.

**Rationale:** marginal maintenance cost is lowest where the code already lives — we
already have the `vaultrs` dependency, a `KeyProvider` port + `FakeKeyProvider` test
double, a `TEST_BAO_ADDR`-gated integration test, and single-container pods. The adopt
option keeps all four. This is the concern to record via `/opsx:decide` (Adopt OSS: the
custodian client's native login, over Build/Rent).

### D2 — Reacquire-on-use, not a background renewal loop.

The scary part of owning auth is renew-vs-relogin + lease tracking. Mode B deletes it:
the sidecar needs a token only at rotation/poll boundaries, so hold no long-lived token —

```
get_token():
  if cached && not near-expiry  -> return cached
  else -> k8s-login (re-read the projected SA JWT from disk), cache with its lease
```

Lazy reacquisition. No background loop, no lease-renew path, no max-TTL re-login branch,
and the "SA JWT rotates under you" problem vanishes because we re-read it at every login.
The `StaticToken` impl is a trivial constant `get_token`.

**Alternative:** a background renewal task calling `renew` before `lease_duration`
elapses. More moving parts, an extra failure surface, and no benefit given Mode B.
Rejected.

### D3 — Audience-scoped projected service-account token, not the default SA token.

Mount an explicit `serviceAccountToken` projected volume with `audience: <bao>` for the
signing container, rather than reusing `/var/run/secrets/kubernetes.io/serviceaccount/token`
(whose audience is the API server). An audience-bound assertion cannot be replayed
against the Kubernetes API or other services that trust the same SA — this is what the
spec's "credential is scoped to the custodian" requirement demands. Requires adding a
dedicated `serviceAccountName` to the deployment (none today).

### D4 — Precedence ladder mirrors the existing break-glass ladder.

Credential source resolves: **k8s-auth** (when a role is configured, e.g. `BAO_K8S_ROLE`)
→ **static `BAO_TOKEN`** → (Transit off → break-glass PEM per existing `build_signing`).
This reuses the fail-loud fallthrough already at `bootstrap.rs:122-137`; a Transit auth
failure still falls back to break-glass PEM, never to unsigned.

### D5 — Config surface stays convention-over-config.

Add `BAO_K8S_ROLE`, `BAO_K8S_AUTH_MOUNT` (default `kubernetes`), and the projected-token
path (default the standard mount path). Presence of `BAO_K8S_ROLE` selects k8s-auth;
absence keeps the static path. No new config file; one adapter seam.

## Risks / Trade-offs

- **We own the login correctness (D1/D2).** → Bounded: ~one small module over adopted
  `vaultrs` primitives; covered by the existing `TEST_BAO_ADDR` integration test extended
  with a k8s-auth login case, plus a `FakeAuthenticator` for unit paths.
- **Reacquire-on-use adds a login on the poll interval** (the poll calls Transit to detect
  out-of-band rotations). → A login/interval is cheap; if it ever matters, the in-memory
  expiry cache already coalesces it to one login per lease window, not per poll.
- **Clock skew near lease expiry** could cause a 403 mid-operation. → Treat auth 403 as a
  cache miss and reacquire once before failing the operation; and keep a skew margin in
  the "near-expiry" check.
- **Projected-token audience mismatch** with the OpenBao role's `bound_audiences` is a
  silent-until-runtime config error. → Runbook documents the required audience; the
  integration test asserts a real login against a configured role.
- **Break-glass reachability:** if k8s-auth is misconfigured in prod, we must still land
  on break-glass PEM, not unsigned. → D4 preserves the existing fallthrough; a startup
  test asserts "bad role → break-glass, never unsigned."

## Migration Plan

1. Land the `Authenticator` seam with `StaticToken` as the only wired impl — behavior
   identical to today (pure refactor, safe to ship alone).
2. Add `KubernetesAuth` + the reacquire cache behind `BAO_K8S_ROLE`.
3. Chart: add `serviceAccountName`, the audience-scoped projected token volume, and the
   OpenBao k8s-auth role/policy binding; keep `tokenExistingSecret` as the static fallback.
4. Roll one environment on k8s-auth; verify signing continuity + a live rotation; confirm
   no static token present. Rollback = unset `BAO_K8S_ROLE` (falls back to static token).
5. Update `docs/runbook-contract-signing-keys.md`: role-bound flow = production norm,
   static token = break-glass/lab.

## Open Questions

- OpenBao role binding: bind by `serviceaccount name + namespace` only, or also pin the
  audience list — confirm against the cluster's OpenBao k8s-auth config during `/opsx:decide`/apply.
- Default `BAO_K8S_AUTH_MOUNT` name — confirm the cluster's mount path (assume `kubernetes`).
