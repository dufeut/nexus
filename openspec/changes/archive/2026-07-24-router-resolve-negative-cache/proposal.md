## Why

N16's operational goal (no false page) is met, but the underlying **~1/min cold
resolve miss survived the v0.0.8 keep-warm fix** — the absolute slow count stayed at
~1/min/pod, load-independent. Root-cause from exploration: `router_cache_misses{tier=l1}`
increments only on a genuine L1 absence, and keep-warm refreshes never touch it, so the
miss is a key the cache *never holds*. With no size eviction (`max_capacity=200000`) and
keep-warm renewing the hot host every 300 s, that key can only be one L1 cannot cache: an
**unresolvable host hit ~once/min** — a health/uptime probe, a load-balancer check with a
raw-IP or unverified `Host`, an ACME/cert check, or a scanner spraying SNIs. Negatives are
never cached on the resolve path (`load_decision` returns `Err("no_tenant")` and
`try_get_with` does not store `Err`), so **every** such probe pays the full two-hop store
lookup (100–250 ms) forever, immune to keep-warm. Keep-warm structurally cannot fix this
because a negative is never resident to keep warm.

## What Changes

- The resolve path caches **negative** (unresolvable-host) outcomes for a short,
  bounded window, so a repeat unresolvable host costs one store lookup per window
  instead of one per request. A negative still **rejects** the host — nothing routes,
  no positive mapping is ever cached — and a host that becomes verified is re-evaluated
  promptly within the short window (and immediately on a change-propagation signal).
- The negative cache is **capacity-bounded**, so a flood of distinct unknown hosts
  (SNI spray) cannot pin unbounded memory and its miss traffic to the store is capped —
  a modest anti-DoS hardening of the resolve path.
- The resolve **miss signal becomes decomposable by outcome** (resolvable-cold vs
  unresolvable-negative) via a bounded, low-cardinality label (or sampled log of the
  missing key — never the raw host as a metric label), so operators can confirm which
  mechanism drives the residual ~1/min miss after deploy.
- **BREAKING**: none. Observability-additive plus a latency/cost reduction on repeat
  negatives; the routing decision for every host is unchanged.

## Capabilities

### New Capabilities

_None._

### Modified Capabilities

- `resolve-cache-keep-warm`: adds negative-result caching as a first-class cache
  behavior — repeat unresolvable hosts are served from a bounded, short-lived negative
  cache rather than re-resolved on every request; the existing "absent keys resolve on
  demand" requirement is narrowed to exclude a *recently-seen* unresolvable host within
  the negative window. Adds a requirement that the resolve miss signal is decomposable
  by outcome under a bounded-cardinality constraint.

## Impact

- **Code**: `routing-rs/tenant-router` — `AppState` and the `resolve` / `load_decision`
  path in `state.rs`; negative-cache construction in `main.rs` mirroring the existing
  `neg` authorize cache (`AUTHORIZE_NEG_TTL` / `AUTHORIZE_NEG_CAPACITY`, `main.rs:108-112,151-154`).
- **Config**: reuse the existing negative-cache TTL/capacity convention rather than
  introducing a new knob where possible; if a distinct resolve-negative TTL is needed it
  follows the same short-TTL, capacity-bounded pattern and defaults are set in one place.
- **Metrics**: one bounded outcome label on the existing miss counter (or a sampled
  debug log). The bounded label must be added to the collector's cardinality allow-list
  (`transform/cardinality` keep_keys) per `telemetry-cost-controls`; no raw host label.
- **Store load**: reduces repeat `lookup_domain`/`get_workspace` calls for recurring
  unknown hosts to one per negative window per key.
- **Correctness invariants preserved**: C18 reject on negative, `NOTIFY`-driven
  invalidation, single-label wildcard resolution semantics (`domain-host-resolution`) —
  all unchanged; only the *cost* of a repeated negative changes.
- **Dependency**: precise post-deploy verification of the slow-count/SLI is gated on the
  `histogram-cumulative-temporality` change (residual 1); this change's code does not
  depend on it.
