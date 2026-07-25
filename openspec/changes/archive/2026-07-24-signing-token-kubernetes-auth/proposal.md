## Why

The identity signing plane authenticates to its key custodian (the Transit KMS that
holds the contract-signing key) with a **static, long-lived token** injected as a
Kubernetes Secret. That token is baked into the custodian client at process start and
used verbatim for the pod's entire lifetime — no expiry, no renewal, no re-auth on
rejection. It is the last load-bearing static secret guarding the signing key material,
and it is exactly the failure mode the automated-rotation work was meant to move away
from: a credential that, if leaked, grants read/export/rotate on the signing key until a
human notices. Both the chart and the runbook already record the intended fix ("bind to
a Kubernetes-auth role for the plane's service account rather than issuing a static
token") — this change completes that intent.

## What Changes

- The signing plane obtains its custodian credential from its **workload identity**
  (the pod's service-account identity), exchanged for a **short-lived** custodian token,
  instead of reading a pre-issued static token from a Secret.
- The credential is **acquired on demand and re-acquired on expiry**, so a leaked token
  is useful only for its short lease window, and there is no long-lived secret at rest.
- Custodian-auth failure **degrades to a stalled rotation, never to unsigned traffic**:
  because signing is done locally against the already-exported key, a token that cannot
  be obtained blocks only the *next* rotation/poll, and that must surface as a loud
  warning — preserving today's fail-loud / break-glass-fallback behavior.
- The static-token path is **retained as a fallback** for environments without a
  workload-identity provider (the local lab / compose flow), selected by configuration —
  the change is reversible.
- Deployment gains the workload-identity plumbing the plane lacks today (a dedicated
  service account and an audience-scoped projected identity credential); the runbook's
  key-custodian section is updated to describe the role-bound flow as the production norm.
- **Out of scope (noted, not addressed):** the separate ACME-account Transit consumer
  carries the same static-token smell for a different plane; it is left as a follow-up.

## Capabilities

### New Capabilities
- `signing-key-custodian-auth`: how the signing plane proves its identity to the key
  custodian and maintains a valid credential — workload-identity-derived, short-lived,
  re-acquired on expiry, with failure bounded to rotation (never to signing), and a
  configurable static-token fallback for non-workload-identity environments. The concrete
  authentication mechanism (adopt the custodian client's native workload-identity login
  vs. an external auth-agent that renews the token out-of-process) is a build-vs-adopt
  decision deferred to `/opsx:decide`.

### Modified Capabilities
<!-- None. The existing `identity-contract-signing` rotation requirement stays true as
     written; custodian authentication is an orthogonal concern captured in the new
     capability above. -->

## Impact

- **Code:** `identity-rs/sidecar` — the Transit integration (`transit.rs`, `bootstrap.rs`
  credential wiring) gains a credential-acquisition seam ahead of the custodian client;
  today the token is read at `bootstrap.rs:147-149` and fixed into the client at
  `transit.rs:43-53`. The `KeyProvider`/rotation surface is unchanged in shape.
- **Deploy:** `deploy/helm/identity-plane` — add a service account and an audience-scoped
  projected identity-credential volume for the signing container (neither exists today;
  the pod currently runs on the default service account), plus the custodian role/policy
  binding. `deploy/compose` keeps the static-token dev flow.
- **Dependency:** the custodian client library's workload-identity login capability (the
  adopt option) — no *new* external dependency is anticipated, but the concrete choice is
  gated by `/opsx:decide`.
- **Docs:** `docs/runbook-contract-signing-keys.md` — promote the role-bound flow to the
  documented production path; keep the static-token flow as break-glass/lab.
- **Security posture:** removes the last long-lived static secret over the signing key;
  bounds credential exposure to a short lease; no change to the request hot path.
