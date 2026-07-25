# signing-key-custodian-auth

## Purpose

Governs how the signing plane proves its identity to the **key custodian** — the store that
holds the contract-signing key material `identity-contract-signing` exports and rotates. The
plane authenticates with its own **workload identity**, exchanged at runtime for a
**short-lived** custodian credential that is re-acquired on expiry, so there is no long-lived
custodian secret at rest. Because signing is performed locally, a failure to obtain a
credential bounds to **stalled rotation** and never to unsigned traffic. A static-credential
fallback is retained for environments without a workload-identity provider. This capability
owns the custodian *authentication* boundary; the key lifecycle it authenticates for is owned
by `identity-contract-signing`.

## Requirements

### Requirement: Custodian credential is derived from workload identity

The signing plane SHALL authenticate to the key custodian using a credential obtained
from its own workload identity, exchanged at runtime for a custodian credential. When
workload-identity authentication is configured, the plane MUST NOT rely on a
pre-issued, statically supplied custodian credential.

#### Scenario: Plane authenticates using its workload identity
- **WHEN** the signing plane starts with workload-identity authentication configured
- **THEN** it presents its workload identity to the custodian and obtains a custodian credential
- **AND** it does not read a pre-issued static custodian credential from configuration or secret storage

#### Scenario: No long-lived custodian credential is held at rest
- **WHEN** workload-identity authentication is in effect
- **THEN** no static custodian credential exists in the plane's configuration, environment, or mounted secrets

### Requirement: Custodian credential is short-lived and re-acquired on expiry

The custodian credential SHALL have a bounded lifetime. The plane SHALL re-acquire a
valid credential when the current one is near or past expiry, without operator
intervention, so a disclosed credential is usable only within its lease window.

#### Scenario: Credential is renewed before expiry blocks work
- **WHEN** the current custodian credential reaches the end of its lease and the plane needs to reach the custodian
- **THEN** the plane obtains a fresh credential from its workload identity before performing the custodian operation

#### Scenario: Underlying workload-identity material has rotated
- **WHEN** the plane's workload-identity material is rotated by the platform after the plane started
- **THEN** the next credential acquisition uses the current identity material and succeeds
- **AND** the plane does not depend on identity material captured only at process start

### Requirement: Custodian-authentication failure never produces unsigned traffic

A failure to obtain a custodian credential SHALL block only key rotation and refresh —
never the signing of in-flight requests — because signing is performed locally against
already-provisioned key material. Such a failure MUST surface as a loud, operator-visible
warning rather than degrade silently.

#### Scenario: Custodian unreachable while steady-state signing continues
- **WHEN** the plane cannot obtain or renew a custodian credential mid-run
- **THEN** it continues signing requests with the already-provisioned key material
- **AND** it does not serve unsigned traffic
- **AND** the blocked rotation/refresh is reported as a warning

#### Scenario: Custodian authentication fails at startup with no key material
- **WHEN** custodian authentication fails at startup and no fallback signing key material is available
- **THEN** the plane fails loudly and does not begin serving unsigned traffic

### Requirement: Custodian credential is scoped to the custodian

The workload-identity assertion presented to obtain the custodian credential SHALL be
audience-scoped to the custodian, so that a captured assertion cannot be replayed
against other services that trust the same workload identity.

#### Scenario: Identity assertion cannot be replayed elsewhere
- **WHEN** the plane presents its workload-identity assertion to obtain a custodian credential
- **THEN** that assertion is accepted only by the custodian it is scoped to
- **AND** it is not valid for authenticating to unrelated services

### Requirement: Static-credential fallback for environments without workload identity

The plane SHALL support a static-credential fallback for environments that do not provide
a workload-identity mechanism (for example local development), authenticating to the
custodian with a statically supplied credential. The authentication mode SHALL be
selectable by configuration, and switching modes SHALL NOT change any other signing behavior.

#### Scenario: Local environment uses a static credential
- **WHEN** the plane runs where no workload-identity provider is available and a static custodian credential is configured
- **THEN** it authenticates to the custodian using that static credential
- **AND** all other signing and rotation behavior is identical to the workload-identity mode

#### Scenario: Neither mode configured
- **WHEN** neither workload-identity authentication nor a static custodian credential is configured, and custodian-backed signing is requested
- **THEN** the plane fails loudly at startup rather than serving unsigned traffic
