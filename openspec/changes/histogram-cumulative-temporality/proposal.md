## Why

The Rust services export their RED latency histograms with **delta** temporality,
and no code ever pins the temporality — so the export follows whatever the deploy
environment prefers. (The `opentelemetry-otlp` crate default is *cumulative*, so the
delta seen in prod comes from a deploy-time `OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE`
— `delta` or `lowmemory`, the latter forcing histograms to delta while leaving counters
cumulative, which matches the observed asymmetry: the `router_cache_misses_total`
counter read cleanly while the duration histogram did not.) Under delta the per-`le`
buckets are non-monotonic under `rate()`/`increase()`, so `histogram_quantile` on
VictoriaMetrics returns garbage: at load the 30m `tenant-router` latency SLI came back
**negative** (`le=0.1` bucket > total count), and the N16 investigation could not get a
precise slow-count or p99 read at all. The canonical latency signal is unreadable,
which blocks any precise SLO check and the root-cause of the residual ~1/min cold miss.
Pinning cumulative **in code** overrides any environment preference, so the readable-SLI
guarantee is owned by the service instead of depending on deploy config. The VM-delivery
design already named "pin cumulative temporality" as a risk and it was never
implemented; this is that unpaid debt (N16 residual 1).

## What Changes

- The first-party services' OTLP metric exporter emits latency histograms with a
  temporality under which percentile and slow-count queries are well-defined on the
  Prometheus-family backend (cumulative), instead of the SDK-default delta.
- After this change, `histogram_quantile(0.99, rate(<hist>_bucket[5m]))` and the
  slow-count SLI derived from the `le` buckets are monotonic and non-negative on
  VictoriaMetrics, making the `tenant-router` and `identity-sidecar` latency SLIs
  readable at load.
- Takes effect on the next service redeploy (a version bump / edge roll); no query,
  dashboard, alert rule, or collector pipeline changes.

## Capabilities

### New Capabilities

_None._

### Modified Capabilities

- `box-telemetry-contract`: the "Request-driven boxes emit RED metrics as
  aggregatable distributions" requirement is strengthened — the emitted duration
  distribution's temporality SHALL be one under which percentile and bucket-derived
  queries are well-defined (monotonic, non-negative) on the target metric backend.
  Today's delta export satisfies "is a histogram" but violates "percentiles are
  queryable"; the delta spec closes that gap.

## Impact

- **Code**: the OTLP `MetricExporter` construction in the two byte-identical
  telemetry adapters — `routing-rs/router-core/src/telemetry.rs` (routing plane:
  tenant-router, control-plane) and `identity-rs/core/src/telemetry.rs` (identity
  plane: sidecar, authz-admin, membership-sync). Both edited together per their
  adapter-boundary contract.
- **Affected signals**: `router_ext_proc_duration_seconds` and
  `sidecar_ext_proc_duration_seconds` (the two latency SLI sources), plus every other
  metric these providers export — all move to the chosen temporality uniformly.
- **Dependency**: relies only on a temporality option already present on the pinned
  `opentelemetry-otlp` / `opentelemetry-sdk` crates; no new dependency. The exact
  builder method must be verified against the pinned version.
- **Downstream**: VictoriaMetrics ingests cumulative datapoints natively; no
  collector processor (`deltatocumulative`) is added. Counter/histogram series reset
  on pod restart, which `rate()` handles via native reset detection.
- **Rollout**: no behavior change to request handling; observability-only. Effective
  after redeploy (v0.0.9) and edge roll.
