## ADDED Requirements

### Requirement: Repeat unresolvable hosts are served from a bounded negative cache

A host that resolves to no tenant (unknown or unverified) MUST still be rejected, and
MUST NOT be cached as a positive routing mapping. However, the *negative* outcome for
such a host SHALL be cached for a short, bounded window, so that a host that is
requested repeatedly while still unresolvable incurs at most one authoritative store
resolution per window rather than one per request. The negative cache SHALL be
capacity-bounded, so that a flood of distinct unresolvable hosts cannot pin unbounded
memory or drive unbounded store load; entries beyond the bound are evicted. Serving a
cached negative SHALL produce the identical reject outcome as resolving the negative
live — nothing is routed, and no positive mapping is ever created.

#### Scenario: A repeated unresolvable host resolves the store once per window, not per request

- **WHEN** the same unresolvable host is requested many times within one negative
  window
- **THEN** the authoritative store is consulted at most once for that host in the
  window
- **AND** every one of those requests is rejected exactly as an uncached negative would
  be

#### Scenario: A negative never routes and never becomes a positive mapping

- **WHEN** a request for a negatively-cached host is served from the negative cache
- **THEN** the host is rejected and no tenant is selected
- **AND** no positive routing decision is stored for that host

#### Scenario: A flood of distinct unknown hosts is bounded

- **WHEN** many distinct unresolvable hosts are requested in a short interval, exceeding
  the negative cache's capacity
- **THEN** the negative cache stays within its capacity bound by evicting entries
- **AND** memory and store load attributable to negatives stay bounded

### Requirement: A newly-verified host escapes the negative cache promptly

The negative window MUST be short enough, and MUST honor change-propagation, so that a
host which becomes verified is re-evaluated promptly rather than being stuck rejected
for a long interval. A change-propagation (invalidation) signal for a host SHALL clear
any cached negative for it, and in the absence of such a signal the cached negative
SHALL expire on its own within the short bounded window.

#### Scenario: Invalidation clears a cached negative immediately

- **WHEN** a host has a cached negative and a change-propagation signal for that host
  arrives
- **THEN** the next request for that host resolves against the authoritative store
  rather than being served the stale negative

#### Scenario: A cached negative expires within the bounded window

- **WHEN** a host that was negatively cached becomes verified and no invalidation signal
  is received
- **THEN** the host is re-resolved and served correctly no later than the end of the
  short negative window

### Requirement: Resolve misses are decomposable by outcome under bounded cardinality

The resolve-path miss signal SHALL be decomposable by outcome — at minimum
distinguishing a miss that resolved to a real tenant (a cold but resolvable host) from a
miss that resolved to no tenant (a negative) — so that operators can attribute a
steady-state miss rate to the correct mechanism. This decomposition SHALL be carried on
a bounded, low-cardinality dimension (a fixed outcome enumeration) or a sampled
diagnostic log; the raw host value SHALL NOT be emitted as an unbounded metric label,
preserving the telemetry cost controls.

#### Scenario: Steady-state miss rate is attributable to an outcome

- **WHEN** an operator inspects the resolve-path miss signal over a window
- **THEN** the misses are separable into resolvable-cold versus unresolvable-negative
  outcomes
- **AND** the attribution does not require reading per-host high-cardinality series

#### Scenario: Host identity does not enter unbounded metric cardinality

- **WHEN** the resolve-path miss telemetry is inspected
- **THEN** no raw host value appears as a metric label
- **AND** the outcome dimension is a fixed, bounded enumeration

## MODIFIED Requirements

### Requirement: First-ever lookups and invalidations are unchanged

Keeping resident entries warm MUST NOT change how absent or explicitly-invalidated keys
behave. A key that has never been resolved, or one that has been evicted by a
change-propagation signal, MUST still be resolved on demand for the requesting caller,
**except** that a host whose *negative* (no-tenant) outcome is currently held in the
bounded negative cache MAY be served that cached negative instead of re-resolving — the
first-ever lookup of any host, positive or negative, still resolves on demand. Idle keys
that are no longer read MUST still age out rather than being kept warm indefinitely.

#### Scenario: First-ever lookup resolves on demand

- **WHEN** a request arrives for a key the cache has never held
- **THEN** the key is resolved from the store for that request, as before

#### Scenario: Invalidated key is re-resolved

- **WHEN** a change-propagation signal invalidates a key and a request for it then
  arrives
- **THEN** the key is resolved from the store and the fresh value is served and cached

#### Scenario: Idle key is not kept warm

- **WHEN** a key stops being read for longer than its lifetime
- **THEN** it is no longer kept warm and eventually leaves the cache
