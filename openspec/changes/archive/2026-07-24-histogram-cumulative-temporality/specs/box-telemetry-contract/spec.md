## MODIFIED Requirements

### Requirement: Request-driven boxes emit RED metrics as aggregatable distributions

A compliant request-driven box SHALL emit the RED baseline — request rate, error
count/ratio, and request duration — with duration expressed as an aggregatable
distribution (histogram), such that percentiles (p50/p95/p99) are queryable and
correctly aggregatable across replicas. Pre-computed percentile values that cannot
be aggregated SHALL NOT be the canonical latency signal.

The distribution SHALL be exported with a temporality under which bucket-derived
queries — percentile estimation and slow-count differences over a time window — are
**well-defined on the target metric backend**: cumulative bucket counts SHALL be
monotonic and non-negative over the query window, so a percentile or a
`count − count(le=x)` slow-count never yields a negative or non-monotonic result. A
temporality that leaves per-bucket counts non-monotonic under the backend's
rate/increase operators (such that a percentile query can return a negative or
inverted value) SHALL be treated as a defect, even though the raw distribution is
still "a histogram". The chosen temporality SHALL be set explicitly rather than
inherited as an SDK default.

#### Scenario: Fleet-wide p99 is queryable

- **WHEN** an operator queries the 99th-percentile latency of a box running as
  multiple replicas
- **THEN** the result SHALL be computed across all replicas' distributions, not an
  average of per-replica percentiles

#### Scenario: Error ratio is queryable per service

- **WHEN** an operator queries a box's error ratio over a time window
- **THEN** the rate of error-classed requests relative to total requests SHALL be
  answerable from the emitted metrics alone

#### Scenario: A percentile query never returns a negative or inverted value

- **WHEN** an operator evaluates a percentile or bucket-derived slow-count over any
  query window against a box's emitted duration histogram, including under sustained
  load
- **THEN** the result SHALL be non-negative and consistent with monotonic bucket
  ordering (a lower-bound bucket count never exceeds the total count), and SHALL NOT
  yield a negative ratio or an inverted `le` bucket

#### Scenario: Export temporality is a deliberate, explicit choice

- **WHEN** a reviewer inspects how a box constructs its metric exporter
- **THEN** the histogram export temporality SHALL be set explicitly to a value under
  which the target backend's percentile queries are well-defined, not left to the
  telemetry SDK's default
