## Context

Every first-party Rust service builds its `SdkMeterProvider` in one of two
byte-identical telemetry adapters — `routing-rs/router-core/src/telemetry.rs` and
`identity-rs/core/src/telemetry.rs` — via
`MetricExporter::builder().with_tonic().build()`, pushing OTLP/gRPC to the OTel
collector, which forwards to VictoriaMetrics. Neither adapter sets a temporality. The
`opentelemetry-otlp` crate default is actually **cumulative**, so the **delta** observed
in prod is supplied by the deploy environment — an
`OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE` of `delta` or (most consistent with
the evidence) `lowmemory`, which forces synchronous histograms to delta while leaving
counters cumulative. That asymmetry is exactly what N16 saw: the
`router_cache_misses_total` counter read cleanly while `router_ext_proc_duration_seconds`
did not. No such env var exists in this repo's deploy config, so it is set in the
infra-vendored chart (a separate repo). VictoriaMetrics
answers PromQL and expects Prometheus-style **cumulative** histogram buckets; under
delta, the per-`le` counts are not monotonic across a `rate()`/`increase()` window,
so `histogram_quantile` and the N16 slow-count SLI (`count{result="hit"} −
count(le=0.1)`) go non-monotonic — at load the 30m `tenant-router` latency SLI read
**negative**. This is the N16 residual-1 observability blocker; the VM-delivery design
(`openspec/changes/archive/2026-07-15-victoriametrics-delivery/design.md`) already
listed "pin cumulative temporality" as a mitigation that was never implemented.

The affected latency instruments are `router_ext_proc_duration_seconds`
(`routing-rs/tenant-router/src/serve.rs`) and `sidecar_ext_proc_duration_seconds`
(`identity-rs/sidecar/src/serve.rs`); the fix is at the provider/exporter level, so
every metric these providers export moves together — no per-instrument change.

## Goals / Non-Goals

**Goals:**
- Export duration histograms with a temporality under which VictoriaMetrics'
  percentile and slow-count queries are well-defined (monotonic, non-negative).
- Keep the fix at the single adapter boundary; both telemetry files stay byte-identical.
- Make the temporality an explicit, reviewed choice rather than an SDK default.

**Non-Goals:**
- No change to instrument names, bucket boundaries, labels, or the collector pipeline.
- No `deltatocumulative` collector processor (considered and rejected — see Decisions).
- Not root-causing the ~1/min cold miss — that is the separate `router-...` change;
  this change only unblocks its measurement.
- No query, dashboard, or alert-rule edits.

## Decisions

### Decision: Histogram export temporality — Adopt/configure the OTel SDK (cumulative at the exporter)

- **Status**: approved
- **Why**: temporality is a correctness-of-observability control the mature, already-adopted
  OTel SDK exposes directly; the fix is one explicit builder option, not a build.
- **Considered**: collector-side `deltatocumulative` processor (stateful contrib
  component in shared infra, resets on restart — more moving parts); keep delta and
  special-case queries (entrenches the defect the spec now forbids).
- **Isolation**: the two byte-identical `telemetry.rs` adapters — the sole boundary for
  all `opentelemetry*` types; no core/business code touched.

Set cumulative temporality on the `MetricExporter` in `build_providers()` in **both**
telemetry adapters. In the pinned `opentelemetry-otlp`, this is a builder option
(recent versions: `.with_temporality(opentelemetry_sdk::metrics::Temporality::Cumulative)`);
the exact method name and enum path MUST be verified against the version pinned in the
workspace `Cargo.toml` before coding, as this API has churned across releases.

**Build-vs-adopt (`/opsx:decide`): Adopt / configure.** Temporality is a
correctness-of-observability concern, and the mature OTel SDK already exposes the
control — this is "use the adopted SDK correctly," not a build. The one-line option
on an existing dependency is the whole implementation.

**Alternatives considered:**
- *Collector-side `deltatocumulative` processor* — no service redeploy, but adds a
  stateful, still-maturing contrib processor to shared infra whose conversion state
  resets on collector restart, centralizing a per-producer concern. More moving parts
  in a shared component; rejected in favor of correctness at the source (matches the
  project's "fewest moving parts, convention over config" bar).
- *Keep delta, special-case queries* — the SLI would still be unreadable for
  percentiles; only the two edge buckets are trustworthy under delta. Rejected: it
  entrenches the defect the spec now forbids.

### Decision: Change stays inside the telemetry adapter boundary

The two telemetry modules are the sole adapter for all `opentelemetry*` types and are
kept byte-for-byte identical by contract. The edit is made to both together; no
tenant-router / sidecar / control-plane business code is touched. This preserves the
"concrete tools enter only through adapters" rule — the temporality choice is an
adapter detail, invisible to core.

## Risks / Trade-offs

- **[Pinned-version API mismatch]** → The builder method/enum path differs across
  `opentelemetry-otlp` releases. Mitigation: verify against the workspace-pinned
  version (grep `Cargo.lock`/`Cargo.toml`) before writing; the build fails loudly if
  wrong, so there is no silent-wrong-temporality risk.
- **[Series reset on pod restart]** → Cumulative counters reset to zero on restart.
  Mitigation: none needed — `rate()`/`increase()` on VictoriaMetrics detect counter
  resets natively; this is the normal Prometheus model.
- **[Per-replica memory]** → Cumulative temporality holds monotonic series in-process
  until restart. Mitigation: bounded by metric cardinality, which is already
  constrained by the collector's cardinality allow-list; at this fleet size the
  footprint is negligible.
- **[Effective only after redeploy]** → Delta persists until the services are rolled.
  Mitigation: none needed — this ships with the next version bump / edge roll
  (v0.0.9); it is observability-only and cannot regress request handling.
- **[Mixed delta+cumulative during roll]** → During the rolling deploy some replicas
  still emit delta briefly. Mitigation: transient; the SLI is already known-broken, so
  a short mixed window changes nothing operationally, and fix #1's rate-floor prevents
  a false page regardless.

## Migration Plan

1. Verify the temporality builder API against the pinned `opentelemetry-otlp` version.
2. Set cumulative temporality in both telemetry adapters (identical edit).
3. `cargo build` / workspace tests green; confirm the adapter files remain identical.
4. Ship in the next release bump (v0.0.9) and edge roll.
5. **Verify (post-deploy):** `histogram_quantile(0.99, rate(router_ext_proc_duration_seconds_bucket[5m]))`
   is non-negative and monotonic, and the 30m latency SLI reads a sane positive value
   under load. Rollback = revert the two-file edit and redeploy (observability-only,
   no data migration).

## Open Questions

- Exact temporality-selector API surface on the pinned crate version (resolved during
  task 1; not a design-level unknown).
