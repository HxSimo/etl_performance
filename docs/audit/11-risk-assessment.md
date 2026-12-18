# 11 · Risk, requirements and readiness

[Audit index](00-executive-summary.md) · INFERRED risk estimates for a first implementation on the inspected host. Mitigations and scope choices are PROPOSED.

## Scope qualification

`ETL-Performance-Lab-v0.1.md`, `ETL-Performance-Lab-v1.0.md` and `ETL-Performance-Lab-plan-validation.md` were unavailable [during discovery](01-environment.md). This revision uses the supplied reconciliation requirements for v0.1 initial COPY. The original files remain unavailable in the workspace. Additional scope and validation criteria beyond those requirements remain unverified.

## Risk register

Probability and impact are qualitative judgments before mitigation. P0 can invalidate data or affect unrelated resources. P1 can invalidate comparisons or block an important capability. P2 limits convenience or future maintainability.

| Risk | Probability | Impact | Evidence | Mitigation | Priority |
|---|---|---|---|---|---|
| A stale URL, OID, pipeline or cleanup command touches another database | Medium | Critical | [Migrations, removal of stale tables and slot cleanup](03-initial-copy.md) | Owned cluster per trial, identity proof before SQL, reject external DSNs, fail closed on ambiguous cleanup | P0 |
| Secrets survive in arguments, diagnostics or published bundles | High | High | [Private timing and connection flags](09-feasibility-experiments.md) | Private host, ephemeral credentials, restrict paths, scrub at capture and test bundles for tokens | P0 |
| Timeout leaves connections, WAL, files or native work | Medium | High | [Blocking jobs and commit uncertainty](04-destinations.md) | Process group, disk limits, independent shutdown deadline, reaping and ownership journal | P0 |
| Acknowledged, dispatched or counted data differs from visible rows | Medium | Critical | [Accepted vs Durable, wrappers](04-destinations.md) | Require exit and barrier success, independent typed DuckLake readback through EOF, no favorable verdict on incorrect or incomplete validation | P0 |
| Wrong endpoint credited as COPY or catch-up | High | High | [Three different clocks](03-initial-copy.md), [12 s gap](09-feasibility-experiments.md) | Encode start and end events, report missing windows, prohibit mixed comparisons | P0 |
| Concurrent work and scheduler delay counted twice | High | High | [Child joins and completion timestamps](03-initial-copy.md) | Scope batch IDs to each COPY attempt, verify retry links, count shared operations once, use interval unions and label unattributed time | P0 |
| Incompatible CLI, feature or metric still parses | High | High | [CLI vs output naming and optional builds](09-feasibility-experiments.md) | Capability fixture per SHA, schema and unit checks, known input assertions, no fuzzy patch | P1 |
| Native builds or extensions drift between trials | Medium | High | [Pins and local toolchain mismatch](01-environment.md) | Locked release artifacts, build once, verify extension and binary digests, record allocator and compiler | P1 |
| Warm files, catalog mutations or concurrent builds bias timing | High | High | [Overlapping debug builds](09-feasibility-experiments.md) | Match backend, effective resources and warmup conditions. Use fresh stores and processes, run serially and balance order | P1 |
| One connection assumed to mean one worker thread or fixed batch count | High | Medium | [Apply, parent, child and governor](03-initial-copy.md) | Record effective partitions, targets, attempts and batch distributions | P1 |
| Deterministic correlated integers mask costs or data preparation drifts | Medium | High | [Generator, compression and preparation](08-benchmark-methodology.md) | Version SQL, verify ordered input, record physical footprint, add separate entropy sensitivity cell | P1 |
| Missing events or changes in either timing direction distort attribution | High | High | [Frequency and approach matrix](07-instrumentation.md) | Test multi-batch correlation early, verify sequences and drops, compare signed effects and batch distributions against stock, retain separate treatments | P1 |
| Incorrect byte or memory interpretation | High | High | [37,121 vs 176,000 bytes](09-feasibility-experiments.md) | Explicit domains, units and process boundaries. Never estimate allocations from peak RSS | P1 |
| VM counters absent and host contention hidden | High | High | [Guest probes](01-environment.md) | Process CPU and RSS first, dedicate a profile host and repeat A/A before gates | P1 |
| False regressions from selective retries, multiple tests or too few pairs | High | High | [Experimental design](08-benchmark-methodology.md) | Predeclare outcomes, save full schedule and denominators, confidence intervals, noise and confirmation gates | P1 |
| Historical control fails on newer build assumptions | Medium | Medium | [Parent and squash](04-destinations.md) are older than audited HEAD | Verify both drivers and probes, require stage evidence alongside stock effects, report unresolved confounding | P1 |
| TestStore smoke is mistaken for recovery evidence | Medium | High | [Persistent vs in-memory state](02-etl-architecture.md) | Separate restart tests with durable store and explicit watermarks later | P1 |
| Lab duplicates xtask, workloads or sink internals | Medium | Medium | [Existing matrix](05-existing-benchmarks.md) | Wrap `table_copy` and reuse upstream workloads where fit. Own missing controls, instrumentation and attribution | P2 |
| Maintaining patches, UI and multiple storage formats delays useful results | High | Medium | [Cost matrix](07-instrumentation.md) | Prefer raw artifacts and a small CLI. Add only validated diagnostics. Defer product surfaces | P2 |

## Requirement assessment

FEASIBLE means a supported path has adequate evidence for design. FEASIBLE_WITH_CONSTRAINTS requires the stated conditions. REQUIRES_EXPERIMENT identifies a specific missing empirical check. BLOCKED is local or documentary where specified. SHOULD_BE_RECONSIDERED identifies an unreliable interpretation or unnecessary first-release dependency.

| Brief requirement or assumption | Assessment | Evidence and consequence |
|---|---|---|
| Independent Rust tool on a local clone, no permanent changes | FEASIBLE | [09](09-feasibility-experiments.md) built an export and changed only a disposable copy. |
| Build ETL with equivalent flags and dependencies across revisions | FEASIBLE_WITH_CONSTRAINTS | [01](01-environment.md) pins compiler, root patches and features. Verify each revision independently. |
| Exact upstream-pinned release on this guest | REQUIRES_EXPERIMENT | Only newer stable debug was available. Recheck release compilation, limits and binary identities. |
| PG18 logical replication in isolation | FEASIBLE_WITH_CONSTRAINTS | [09 C](09-feasibility-experiments.md) works with temporary binaries. Future runs require separately available binaries and permissions. |
| Docker PG18 support in v0.1 | REQUIRES_EXPERIMENT | Validate isolation and teardown on a Docker host. [10](10-proposed-architecture.md) also supports native runs. Keep results separate. |
| BIGINT PK, INT4 and INT4[] widths 8, 32, 128 | FEASIBLE_WITH_CONSTRAINTS | [09 B–E](09-feasibility-experiments.md) proved decoding for all, persistence for width 8. Require full grid readback. |
| 100,000 rows as a meaningful scale | REQUIRES_EXPERIMENT | [08](08-benchmark-methodology.md) specifies the grid. Check dominance of startup, batching and capacity in a pilot. |
| One table sync worker and one copy connection | FEASIBLE | [03](03-initial-copy.md) and [09](09-feasibility-experiments.md) support both knobs. No single-thread guarantee. |
| Local DuckLake runs with PostgreSQL catalog, Parquet and immediate COPY | FEASIBLE_WITH_CONSTRAINTS | [04](04-destinations.md) and [09](09-feasibility-experiments.md) require matched extensions, fresh catalog and writable paths. |
| Null control and consumed row accounting | FEASIBLE_WITH_CONSTRAINTS | Reuse upstream wrapper, label as dispatch accounting. [04](04-destinations.md) |
| Treat DuckLake minus Null as pure sink latency | SHOULD_BE_RECONSIDERED | [04](04-destinations.md) shows changed pulls, flush and barrier behavior. Use paired system contrasts. |
| Startup, operational COPY, throughput and shutdown | FEASIBLE_WITH_CONSTRAINTS | [08](08-benchmark-methodology.md) defines clock windows, rounded totals and distinct byte units. |
| Full table synchronization separate from COPY | FEASIBLE_WITH_CONSTRAINTS | [09 G](09-feasibility-experiments.md) verified SyncDone with a continuing observer. Stock cannot supply this endpoint. |
| Require Ready or infer pure CDC from post-copy wait | SHOULD_BE_RECONSIDERED | [03](03-initial-copy.md) needs checkpoint promotion. Measure assignment and safe completion separately. |
| CPU, wall time and process peak RSS | FEASIBLE | [09 H](09-feasibility-experiments.md) captures process usage. Separate server and exit scope from COPY CPU. |
| Heap and per-stage allocation profiles | REQUIRES_EXPERIMENT | [07](07-instrumentation.md) requires allocator coverage checks, tooling and separate treatment. |
| Hardware-counter profiles and Heaptrack here | BLOCKED | No usable cycles/instructions events or Heaptrack [01](01-environment.md). Defer advanced profiling. |
| Native counters, histograms, gauges and structured logs | FEASIBLE_WITH_CONSTRAINTS | [06](06-telemetry.md) inventories aggregates. [09 F](09-feasibility-experiments.md) demonstrates render, with lost transients. |
| Attribute bottlenecks to decoder, encoding, staging or commit | REQUIRES_EXPERIMENT | [04](04-destinations.md) and [07](07-instrumentation.md) identify missing timers. Validate overhead and causal interpretation. |
| Required per-batch timelines and observable waits | REQUIRES_EXPERIMENT | [06](06-telemetry.md) lacks durable per-event correlation. Test dispatch, queue, preparation, write and completion links before campaigns. Expose overlap, missing events and gaps. |
| Exact storage waiting or exhaustive component percentages from aggregates | SHOULD_BE_RECONSIDERED | [03](03-initial-copy.md) and [04](04-destinations.md) show overlap and mixed native calls. Report unknown time. |
| Revision-compatible v0.1 diagnostics, opt-in per run | REQUIRES_EXPERIMENT | [07](07-instrumentation.md) requires matched treatments per supported pin. Validate the provisional 2% routine target and two-sided 10% diagnostic warning separately. Neither certifies validity. |
| Deterministic generation, repeated clean state, timeout and ownership | FEASIBLE_WITH_CONSTRAINTS | [09](09-feasibility-experiments.md) demonstrated fresh repeats. Add cancellation, collision and residue tests before automation. |
| Replicated-data correctness | FEASIBLE_WITH_CONSTRAINTS | [09 E](09-feasibility-experiments.md) verified contents for one shape. Extend to typed values and every cell. Null has no persistent oracle. |
| Paired Git revision comparison and A/A | FEASIBLE_WITH_CONSTRAINTS | [08](08-benchmark-methodology.md) defines common endpoints, matched artifacts and order controls. Collect a pilot. |
| Test sensitivity and attribution on PR 1329 | REQUIRES_EXPERIMENT | [04](04-destinations.md) isolates the change. Verify both builds and outputs, locate the affected stage from generic timing and representation evidence and check effects on stock without assuming speedup. |
| Confirmed regression decisions | REQUIRES_EXPERIMENT | [08](08-benchmark-methodology.md) requires stable A/A, fixed effects, enough pairs and fresh confirmation. Advisory only in v0.1. Defer automated CI enforcement. |
| Reproducible, shareable reports | FEASIBLE_WITH_CONSTRAINTS | [10](10-proposed-architecture.md) specifies raw and normalized records. Require redaction, clean replay and version checks. |
| Parquet results, persistent service and web UI in v0.1 | SHOULD_BE_RECONSIDERED | [10](10-proposed-architecture.md) needs no server to deliver local evidence. |
| Preserve room for CDC, recovery, concurrency and more sinks | FEASIBLE_WITH_CONSTRAINTS | [02](02-etl-architecture.md) identifies distinct ownership, checkpoint and acknowledgment semantics. Defer execution to later contracts. |

## Decision and unresolved questions

**READY WITH CONSTRAINTS.** Begin with isolated, correctness-checked COPY trials when Phase 1 is authorized. Only native debug smoke is proven. Verify diagnostic feasibility early. Release requires both PG18 backends, typed validation, usable per-batch evidence, measured overhead and historical validation. Regression decisions require the pilot and independent confirmation.

1. Which probe boundaries and event links survive multi-batch execution, retries and cancellation on each supported pin? Verify completeness against known workloads.
2. Which host, CPU controls, PG18 distribution and pinned compiler will be the reference environment? The guest supports feasibility work. Its noise floor remains unknown.
3. What minimum practical effect and false-positive budget should be ratified after A/A? How precisely can paired trials resolve observer overhead? [08](08-benchmark-methodology.md) gives provisional values.
4. What triggers the long idle handoff, and how does controlled WAL activity affect it? Is the sync observer stable through retries? Preserve original quiescent trials and test separate intervention cells.
5. Can both historical pins run the same driver, schema, feature treatment and compatible extensions? A source diff alone cannot settle this.

[Ordered Phase 1 backlog](12-phase-1-backlog.md)
