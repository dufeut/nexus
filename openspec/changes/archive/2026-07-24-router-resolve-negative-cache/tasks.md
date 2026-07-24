## 1. Confirm the pattern and config decision

- [x] 1.1 Re-read the existing authorize `neg` cache construction and usage
  (`routing-rs/tenant-router/src/main.rs:108-112,151-154` and its read sites) to mirror
  its TTL/capacity/invalidation shape exactly.
  → `neg` is the cert-issuance `ask` negative cache (`Cache<String, ()>`, 30s TTL,
  capacity-bounded). Mirrored the shape; kept a SEPARATE `neg_resolve` — a cert-refusal
  reason is not always "no tenant", so the two gates' negatives must not be conflated.
- [x] 1.2 Decide config: reuse `AUTHORIZE_NEG_TTL` / `AUTHORIZE_NEG_CAPACITY` vs a
  sibling resolve-negative default (single source of truth; short-TTL + capacity-bounded
  either way). Record the choice in design.md's Open Questions resolution.
  → **Reuse the existing `neg_ttl`/`neg_capacity` values** (no new env knob): both caches
  remember "this host is not a verified tenant", so they age and bound identically. Passed
  the same computed values to both caches in `main.rs`; documented at both sites.
- [x] 1.3 Confirm the invalidation path (`watch_invalidations` / `run_invalidations` in
  `serve.rs`) and how it currently evicts the positive L1, so the negative cache can be
  cleared on the same signal.
  → `run_invalidations` calls `state.l1.invalidate(&domain)` per NOTIFY item; added the
  matching `state.neg_resolve.invalidate(&domain)` right after.

## 2. Add the resolve-path negative cache

- [x] 2.1 Add a bounded, short-TTL negative cache field to `AppState` (`state.rs`),
  mirroring the `neg` authorize cache (Moka `Cache`, `time_to_live` = short window,
  `max_capacity` bounded); construct it in `main.rs`.
- [x] 2.2 In `resolve()`, consult the negative cache before the `try_get_with` store
  load; on a hit, return the reject outcome (C18) without touching the store — and never
  produce a positive routing decision.
  → Neg hit increments `cache_hits{tier="neg"}` and returns `None`.
- [x] 2.3 On a no-tenant `Err` from `load_decision`, insert the host into the negative
  cache. Ensure a positive resolution never lands in the negative cache and vice versa.
  → `try_get_with` `Err` → `neg_resolve.insert`; `Ok` never touches the negative cache
  (asserted by `negative_and_cold_real_misses_take_distinct_paths`).
- [x] 2.4 Extend the invalidation handler so a change-propagation signal for a host
  clears its negative entry alongside the positive L1 entry.

## 3. Decompose the miss signal by outcome

- [x] 3.1 Add a fixed-enumeration `outcome` decomposition to the resolve miss signal
  (e.g. `cold_real` vs `negative`) — a bounded label on `router_cache_misses`, or a
  sampled diagnostic log carrying the host. Never emit the raw host as a metric label.
  → `cache_misses{tier="l1", outcome="cold_real"|"negative"}`; no host label, no log.
- [x] 3.2 Add the bounded `outcome` label to the collector cardinality allow-list
  (`monitoring/otel-collector/otel-collector.yaml` `transform/cardinality` keep_keys) so
  it survives cardinality control.

## 4. Tests

- [x] 4.1 Reproduction test (mirror `idle_key_is_not_kept_warm` / keep-warm repro): a
  repeated unresolvable host drives N authoritative store lookups before the change and
  one-per-window after.
  → `repeated_unresolvable_host_hits_store_once_per_window`.
- [x] 4.2 Test that a cached negative still rejects (C18) and creates no positive mapping.
  → `cached_negative_rejects_and_is_never_a_positive_mapping`.
- [x] 4.3 Test that an invalidation signal clears a cached negative (next request
  re-resolves against the store).
  → `invalidation_clears_a_cached_negative`.
- [x] 4.4 Test the capacity bound: a flood of distinct unknown hosts stays within the
  negative cache's capacity.
  → `negative_cache_is_capacity_bounded`.
- [x] 4.5 Test the miss-outcome decomposition reports `negative` vs `cold_real` correctly.
  → `negative_and_cold_real_misses_take_distinct_paths` asserts the two outcomes take
  distinct cache paths (positive L1 vs negative cache). NOTE: the metric-label *value*
  is not asserted — that needs an installed SDK meter/reader (tests run with a no-op
  global meter); the behavioral distinction the label encodes is fully covered.

## 5. Build & local verification

- [x] 5.1 `cargo build` / workspace check green across the routing plane; no unrelated
  regression.
  → `cargo check --workspace` (routing-rs) green; only pre-existing lint warnings.
- [x] 5.2 Full tenant-router test suite green, including the existing keep-warm and
  resolution tests (no regression to positive-path behavior).
  → `cargo test -p tenant-router` 24/24 (incl. the existing keep-warm, resolution, and
  authorize `neg`-flood tests, plus the 5 new negative-resolve tests).

## 6. Post-deploy verification (gated on release + edge roll; slow-count gated on residual 1)

- [ ] 6.1 After release + edge roll, confirm `router_cache_misses{tier=l1}` for the
  recurring negative drops toward ~1/window (from ~1/min).
- [ ] 6.2 Read the `outcome` decomposition to confirm whether the residual ~1/min miss
  was a recurring unresolvable host (now absorbed; watch `router_cache_hits{tier="neg"}`
  rise) or distinct cold-real hosts (`outcome="cold_real"` dominates).
- [ ] 6.3 Once `histogram-cumulative-temporality` is deployed, confirm the slow-count
  (`count{result="hit"} − count(le=0.1)`) falls under load.
- [ ] 6.4 Record the outcome in `docs/infra-findings.md` under N16 — residual 2 closed
  (negative absorbed) or reopened/reclassified (cold-real / distinct ~60s mechanism).
