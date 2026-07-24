## 1. Confirm the SDK temporality API

- [x] 1.1 Grep the workspace `Cargo.toml` / `Cargo.lock` for the pinned
  `opentelemetry-otlp` and `opentelemetry-sdk` versions; confirm the exact temporality
  builder method and `Temporality::Cumulative` enum path for that version (do not
  assume `.with_temporality(...)`).
  → Both workspaces pin **opentelemetry 0.32 / opentelemetry_sdk 0.32.1 /
  opentelemetry-otlp 0.32.0**. Confirmed API: `MetricExporterBuilder::with_temporality(Temporality)`
  (available after `.with_tonic()`), enum at `opentelemetry_sdk::metrics::Temporality`.
  The builder docs note it **overrides the env-var preference**. Discovered the crate
  default is *cumulative*, so prod's delta is deploy-env-sourced (see task 4.5).
- [x] 1.2 Confirm the two telemetry adapters are byte-identical today
  (`routing-rs/router-core/src/telemetry.rs` vs `identity-rs/core/src/telemetry.rs`)
  so the edit can be applied identically to both.
  → Identical except the header doc wording (routing vs identity plane) and the tracer
  name string (`router-core`/`identity-core`); the exporter block is identical.

## 2. Set cumulative temporality in both telemetry adapters

- [x] 2.1 In `routing-rs/router-core/src/telemetry.rs`, set cumulative temporality on
  the `MetricExporter` builder in `build_providers()` (the
  `MetricExporter::builder().with_tonic()...build()` call), importing the temporality
  type through the existing `opentelemetry*` import block only.
  → Added `Temporality` to the existing `opentelemetry_sdk::metrics` import; exporter now
  `.with_tonic().with_temporality(Temporality::Cumulative).build()?`.
- [x] 2.2 Apply the identical edit to `identity-rs/core/src/telemetry.rs`; keep the two
  files byte-for-byte identical per their adapter-boundary contract.
  → Applied verbatim; post-edit diff shows only the pre-existing header/tracer
  differences (exporter block identical).
- [x] 2.3 Add/adjust the adapter-boundary doc comment if it enumerates exporter
  configuration, so the explicit temporality choice is recorded at the boundary.
  → Added an inline comment at the exporter explaining the cumulative choice and that it
  overrides any deploy-time `OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE`.

## 3. Build & local verification

- [x] 3.1 `cargo build` (or the workspace check task) is green across the routing and
  identity planes; no new dependency added.
  → `cargo check --workspace` green for both `routing-rs` and `identity-rs`; only
  pre-existing lint warnings; no new dependency.
- [x] 3.2 Diff-verify the two telemetry files are still identical after the edit.
  → Confirmed (only header wording + tracer name differ, as before).
- [x] 3.3 Run the workspace test suite for both planes; confirm no telemetry init
  regression (providers still build only when `OTEL_EXPORTER_OTLP_ENDPOINT` is set,
  fail-open otherwise).
  → `cargo test -p router-core` 67/67, `cargo test -p identity-core` 37/37 — all pass.

## 4. Post-deploy verification (gated on release + edge roll)

- [ ] 4.1 After the v0.0.9 bump and edge roll, confirm
  `histogram_quantile(0.99, rate(router_ext_proc_duration_seconds_bucket[5m]))` is
  non-negative and monotonic on VictoriaMetrics.
- [ ] 4.2 Confirm the 30m `tenant-router` latency SLI reads a sane, non-negative value
  under load (the negative-ratio symptom from N16 is gone).
- [ ] 4.3 Confirm the same for `sidecar_ext_proc_duration_seconds` on the
  identity-sidecar.
- [ ] 4.4 Record the readable-SLI confirmation in `docs/infra-findings.md` under N16
  (residual 1 closed) — this unblocks the residual-2 root-cause change.
- [ ] 4.5 Reconcile with infra: confirm whether the vendored chart sets
  `OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE` (`delta`/`lowmemory`) — the code
  override now wins regardless, but infra should know the preference is superseded and
  may drop it from the chart to avoid confusion. Note any counter-side implication of
  removing `lowmemory` (it also affects synchronous-counter memory shedding).
