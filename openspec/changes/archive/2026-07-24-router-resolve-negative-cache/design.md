## Context

The tenant-router resolve path (`routing-rs/tenant-router/src/state.rs`) is a two-tier
cache (Moka L1 `future::Cache`, optional Redis L2) fronting the authoritative store.
`resolve()` returns the cached decision on an L1 hit (spawning a keep-warm refresh past
the refresh point), and on a miss increments `router_cache_misses{tier=l1}` and does a
single coalesced `try_get_with(load_decision)`. `load_decision` returns `Err("no_tenant")`
for an unknown/unverified host; `try_get_with` does not store an `Err`, so **negatives are
never cached** — every request for an unresolvable host pays the full two-hop store lookup
(`lookup_domain` exact → parent wildcard → `get_workspace`).

The N16 residual: a load-independent ~1/min/pod L1 miss survived the keep-warm fix.
Because the miss counter increments only on genuine L1 absence and keep-warm refreshes
never increment it, and because the hot host is never evicted (`max_capacity=200000`,
keep-warm renews at TTL/2), the residual miss must be a key L1 cannot hold — most
plausibly a fixed-cadence probe/scan/health-check hitting an unresolvable host once per
minute. Negatives being uncached makes each such hit a permanent slow miss.

There is already an accepted pattern for exactly this in the same binary: the authorize
`ask` gate runs a **negative cache** — `neg: Cache::builder().max_capacity(AUTHORIZE_NEG_CAPACITY)
.time_to_live(AUTHORIZE_NEG_TTL /* default 30s */)` (`main.rs:108-112,151-154`) — whose
own doc comment states the short TTL exists "so a host that becomes verified is
re-evaluated promptly" and the capacity "bounds the memory a flood of distinct unknown
SNIs can pin." This change applies the same, already-decided pattern to the resolve path.

## Goals / Non-Goals

**Goals:**
- A repeat unresolvable host costs one store resolution per short window, not one per
  request — removing the structural ~1/min slow miss if it is a recurring negative.
- Bound the memory and store load a flood of distinct unknown hosts can impose.
- Make the resolve miss signal decomposable by outcome (cold-real vs negative) so the
  mechanism is confirmable post-deploy — without raw-host cardinality.
- Preserve every resolution correctness invariant: C18 reject, no positive mapping for a
  negative, `NOTIFY` invalidation, single-label wildcard semantics.

**Non-Goals:**
- Not changing what any host resolves to; only the *cost* of a repeated negative.
- Not adding keep-warm for negatives (a negative is never a resident positive; keep-warm
  is irrelevant to it).
- Not identifying the specific prober here — the observability makes that a post-deploy
  read; the fix is robust whether it is one recurring host or several.
- Not the histogram fix — that is the separate `histogram-cumulative-temporality` change
  this one's *verification* depends on.

## Decisions

### Decision: Negative-result caching — Extend Moka (in-repo `neg` pattern)

- **Status**: approved
- **Why**: Moka is already adopted and the same binary already runs a reviewed negative
  cache (the authorize `neg` gate); reusing that exact pattern is the proportionate
  choice for a reliability-sensitive concern with no better dedicated primitive.
- **Considered**: `Result`-valued entry inside L1 (Build — conflates positive/negative
  lifetimes and the keep-warm path); bespoke hand-rolled negative store (Build —
  reinvents Moka).
- **Isolation**: a second `Cache` field on `AppState`, consulted/populated only inside
  `resolve()`/`load_decision`; all `opentelemetry`/`moka` types stay behind the router
  state boundary.

Add a resolve-side negative cache as a second Moka cache on `AppState` (a
`Cache<String, ()>` / marker keyed by normalized host, `time_to_live` = short window,
`max_capacity` bounded), consulted at the top of `resolve()` before the store load and
populated when `load_decision` yields the no-tenant `Err`. On an invalidation signal for
a host, invalidate its negative entry alongside the positive one.

**Build-vs-adopt (`/opsx:decide`): Extend (adopt the in-repo pattern).** Negative
caching with bounded staleness is a correctness/reliability-sensitive concern, and the
codebase already contains a reviewed, production implementation of it (the authorize
`neg` cache) on the same mature dependency (Moka). Reusing that exact pattern — same
crate, same TTL/capacity shape, same invalidation discipline — is the proportionate
choice over hand-rolling a bespoke structure. Moka already provides the TTL, capacity
bound, and coalesced loader the requirement needs.

**Alternatives considered:**
- *More keep-warm* — rejected: structurally impossible, a negative is never resident to
  refresh.
- *Cache the `Err` inside the existing L1 via a `Result`-valued entry* — rejected:
  conflates positive and negative lifetimes (positives live 600 s and are kept warm;
  negatives need a much shorter window and must never be kept warm or served as a
  routing decision), and would complicate the keep-warm path. A separate bounded cache
  keeps the two lifetimes and the "never route a negative" invariant cleanly isolated.
- *Observability-only first, decide the fix later* — rejected: the negative cache is a
  proactive robustness/anti-DoS win and an already-accepted pattern; shipping it now is
  cheap insurance robust to either sub-case, and the observability confirms the outcome
  regardless.

### Decision: Reuse the existing negative-cache config convention; add no gratuitous knob

The resolve-negative TTL/capacity SHALL follow the existing short-TTL, capacity-bounded
convention. Prefer reusing the established `AUTHORIZE_NEG_*` values or a single shared
negative-cache config concept over inventing an unrelated new knob; if a distinct
resolve-negative lifetime is genuinely needed, define its default in one place next to
the concept it owns (per single-source-of-truth). The short TTL is what makes a
newly-verified host re-resolve promptly; invalidation covers the immediate case.

### Decision: Miss-outcome observability — Adopt existing OTel + cardinality controls (bounded label)

- **Status**: approved
- **Why**: a fixed-enumeration `outcome={cold_real|negative}` label on the existing miss
  counter answers "recurring negative vs distinct cold-real" as a queryable time-series
  using the telemetry stack already in place; no new mechanism is built.
- **Considered**: sampled diagnostic log carrying the host (identifies the specific
  prober but is not queryable/aggregatable — dropped for cardinality/simplicity);
  label + log together (more diagnostic, more code — not needed to confirm the mechanism).
- **Isolation**: the label rides the existing metric instrument in `state.rs`; the
  bounded key is added to the collector `transform/cardinality` keep_keys allow-list.

Carry the miss outcome as a fixed-enumeration `outcome={cold_real|negative}` label on the
existing miss counter — never the raw host as an unbounded metric label, and (per the
approved decision) no sampled host log. The bounded label is added to the collector's
`transform/cardinality` keep_keys allow-list so it survives cardinality control
(`telemetry-cost-controls`). This is the adapter-isolated observability surface; core
resolve logic only reports the outcome it already computes.

## Risks / Trade-offs

- **[A newly-verified host is briefly rejected]** → Mitigation: the negative window is
  short (the existing 30 s convention) and a `NOTIFY` invalidation clears the negative
  immediately, so the worst case without a signal is one short window — the same
  bounded-staleness trade the authorize gate already accepts.
- **[Negative-cache and positive-cache coherence on invalidation]** → Mitigation:
  invalidation MUST clear the negative entry as well as the positive; the invalidation
  handler fans out to both caches for the affected host/domain.
- **[The residual miss is NOT a recurring negative but distinct cold-real hosts]** →
  Mitigation: the outcome-decomposed telemetry reveals this post-deploy; the negative
  cache does no harm in that case, and the residual would then be a benign traffic
  artifact (many rarely-read real tenants), already operationally harmless under fix #1.
- **[Added label cardinality]** → Mitigation: the outcome dimension is a fixed small
  enumeration on the allow-list; no per-host series is created.
- **[Verification blocked until the histogram is cumulative]** → Mitigation: the
  `router_cache_misses{tier=l1,outcome=...}` counter is a clean monotonic counter
  unaffected by the delta-histogram problem, so the *miss-count* drop is verifiable even
  before residual 1 ships; only the *slow-latency* corroboration waits on it.

## Migration Plan

1. Add the bounded short-TTL negative cache to `AppState`; construct it in `main.rs`
   mirroring the `neg` authorize cache; wire config per the convention above.
2. Consult the negative cache at the top of `resolve()`; on a no-tenant `Err` from
   `load_decision`, insert the negative; on invalidation, clear it with the positive.
3. Add the bounded `outcome` decomposition to the miss signal (or sampled log); update
   the collector cardinality allow-list.
4. Reproduction test (mirror the keep-warm repro): a repeated unresolvable host drives N
   store lookups before, one-per-window after; assert C18 reject still holds and no
   positive mapping is created.
5. Ship in a release bump + edge roll.
6. **Verify (post-deploy):** `router_cache_misses{tier=l1}` for the recurring negative
   drops toward ~1/window; with `histogram-cumulative-temporality` deployed, confirm the
   slow-count falls; record which outcome dominated in `docs/infra-findings.md` (N16
   residual 2 closed or reopened as cold-real).

## Open Questions

- ~~Reuse `AUTHORIZE_NEG_TTL`/`AUTHORIZE_NEG_CAPACITY` vs a sibling knob~~ — **resolved
  (apply):** reuse the same computed `neg_ttl`/`neg_capacity` values for both caches (no
  new env knob). Both remember "this host is not a verified tenant", so they age and
  bound identically; if the two windows ever need to diverge operationally, split then —
  not speculatively now.
- ~~Outcome signal as a metric label vs a sampled log~~ — **resolved (`/opsx:decide`):**
  bounded `outcome` label on the miss counter, no sampled host log.
