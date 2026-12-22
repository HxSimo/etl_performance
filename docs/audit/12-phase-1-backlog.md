# 12 · Phase 1 backlog

[Audit index](00-executive-summary.md) · PROPOSED, in implementation order. This document authorizes no implementation or campaigns. IDs are dependencies within this plan. Use [the design](10-proposed-architecture.md), [protocol](08-benchmark-methodology.md) and [risk register](11-risk-assessment.md) as acceptance references.

## 1 · Define the experiment contract

- **Objective** — Make success, time boundaries and unknowns unambiguous before building.
- **Dependencies** — Phase 0 findings and the supplied reconciliation requirements. Check any additional scope against the three specifications when available.
- **Scope** — Define the uninstrumented stock baseline and the required v0.1 diagnostic mode, enabled only on request. Specify typed units, byte domains, observation boundaries, supported platform, resource ownership, failure taxonomy and artifact schema v1.
- **Non-goals** — Implementation of ETL, universal event schema, fixed performance thresholds.
- **Acceptance** — Every [assessed requirement](11-risk-assessment.md) maps to a task, a later decision or an explicit exclusion. Distinguish process startup, destination initialization, pipeline startup, COPY wait, operational COPY (just before `Pipeline::start` to observed `FinishedCopy`), post-copy handoff, synchronization (`SyncDone` or `Ready` where supported), Ready observation and shutdown. Missing values carry reasons. FinishedCopy alone never proves synchronization.
- **Tests** — Review example success, missing metrics, accepted-only write, timeout, invalid data and cleanup failure records against the contract.
- **Deliverables** — Scope crosswalk, endpoint glossary, versioned plan and result examples, open decision log.

The [risk assessment](11-risk-assessment.md) maps to the following work. See the [time glossary](08-benchmark-methodology.md#time-contract), [schema 1 examples](10-proposed-architecture.md#inputs-and-comparison-identity) and [open decisions](11-risk-assessment.md#decision-and-unresolved-questions).

| Assessed requirement | Owner or disposition |
|---|---|
| Independent local tool, intent, endpoint and failure contracts, capabilities and redaction | Tasks 1–2. Task 3 verifies revisions, pinned release builds and driver support. |
| PG18 isolation on both backends, resource ownership, cancellation and reset | Tasks 4 and 6. Docker isolation and cleanup still need real trials. |
| Ordered BIGINT and INT4 fixtures, 1/1 COPY, Null accounting, DuckLake persistence, correctness | Tasks 5–7. Task 8 checks reference scale. Sink contrasts cannot isolate sink latency. |
| Timing, CPU, RSS, native telemetry, handoff and per-batch attribution | Tasks 6–7 and 10. Ready stays optional. No exact wait attribution from aggregate counters. Advanced PMU and heap profiles are deferred. |
| Repetition, A/A, paired comparisons, signed observer effects, replayable reports and historical validation | Tasks 8–11. Noise, overhead and sensitivity need experiments. Automated regression gates are excluded. |
| CDC, recovery, wider concurrency, other sinks, Parquet results, service and UI | Outside v0.1. Preserve extension points in the contracts. |

## 2 · Bootstrap the local CLI and preflight

- **Objective** — Turn a plan into an explicit, validated experiment before any mutation.
- **Dependencies** — 1.
- **Scope** — One independent Rust package with internal modules, Clap, Serde, TOML, typed overrides, deterministic plan hashing, host and tool probes, credential redaction and read-only `doctor`.
- **Non-goals** — Auto-installation, privilege changes, remote sources, UI.
- **Acceptance** — Check the selected native or Docker PG18 backend, toolchain, extensions and disk capacity. Report actionable errors. Missing optional profilers remain visible without disabling stock smoke runs. Identical inputs resolve identically.
- **Tests** — Unknown fields, invalid widths and sizes, conflicting paths, injected secrets, absent PMU, unavailable PG, incompatible versions and offline mode.
- **Deliverables** — CLI skeleton, preflight report, configuration reference and smoke/reference plans.

## 3 · Resolve and build immutable ETL revisions

- **Objective** — Produce reproducible child binaries without writing to the original clone.
- **Dependencies** — 2.
- **Scope** — Local SHA and tree resolution, private export or detached worktree of a private clone when Git metadata is needed, isolated Cargo targets, locked release build with DuckLake for both sinks, effective dependency and extension manifest, CLI capability checks.
- **Non-goals** — Changing branches, fetching refs implicitly, hot patches, permanent dependency changes.
- **Acceptance** — Verify binary and manifest hashes, detect compiler drift, reject unsupported revisions, preserve dirty and untracked files byte-for-byte. Use one stock build for both sinks. Map [required probes](07-instrumentation.md) to source boundaries per pin and compile a separate diagnostic build for gaps. Record SHA, patch hash or absence, build and measurement settings. Flag unsupported boundaries before trials.
- **Tests** — Local disposable repo with dirty files, absent ref, missing inputs, wrong feature despite valid help, changed lockfile, interrupted build and cache mismatch.
- **Deliverables** — Revision/build module, compatibility record, reproducible release-build recipe.

## 4 · Own and release a PostgreSQL 18 cluster

- **Objective** — Make trial setup, failure and cancellation safe to repeat.
- **Dependencies** — 2, 3 for real ETL compatibility.
- **Scope** — Both native PG18 and Docker Compose with a pinned PG18 image, private paths and volumes, ephemeral credentials, loopback and private sockets, logical WAL, identity checks, cluster and child journal, timeouts, reaping, disk monitoring and guarded cleanup.
- **Non-goals** — User-provided servers, requiring Docker for native runs, system service changes.
- **Acceptance** — On each backend, record version, backend identity and effective CPU, memory, storage and network configuration. Two isolated create/stop cycles leave no listener, PID, slots, owned files, containers or volumes. Mismatched identities block SQL or deletion. Cleanup failure preserves the primary error and blocks automatic reuse.
- **Tests** — Collision, wrong server, symlink, insufficient privileges, disk limit, cancellation after each allocation, abandoned journal and unrelated sentinel process.
- **Deliverables** — Cluster lease, cancellation handling, residue report and recovery runbook.

## 5 · Generate and certify the reference workload

- **Objective** — Make each cell comparable before launching ETL.
- **Dependencies** — 4.
- **Scope** — Versioned [SQL](08-benchmark-methodology.md) for one logged table with BIGINT primary key and INT4 scalar or INT4[] of length 8, 32 or 128, publication, OID lookup, settings, ordered source read, independent expected values, canonical digest and physical footprint.
- **Non-goals** — General SQL generator, TPC-C, concurrent writers, remote data.
- **Acceptance** — Rebuilt sources agree on schema and value digest for N = 1,000 across all four shapes. Use the same generator for the 100,000-row reference. Keep correctness fixtures separate. Publication contains exactly the logged table.
- **Tests** — Duplicate or missing key, off-by-one array, scalar/list distinction, null element, schema mismatch, stale OID, zero-row control and repeatability.
- **Deliverables** — Fixture module, golden small vectors, generated source manifest and SQL hash.

**Implemented through 1D.3.** The [fixture command and opt-in qualification](../workloads.md#streaming-certification--1d3) certify one selected source in its original lease. Inspect the smoke suite offline, then run each backend test separately. Five suite variants require twenty isolated reconstructions, including eight for the two 256-byte BYTEA masks. Compare full IDs, schema and input hashes, load SQL and encoding-v1 digests. Require all four families, the runtime recipe and its matrix, historical widths, substitution rejection and confirmed release on each backend. Mark unavailable prerequisites blocked. A 48-variant preview, a prepared catalog and an incomplete stream establish no complete-grid certification. Capacity checks at 100,000 rows remain outside timing. Task 6 still owns ETL execution.

## 6 · Supervise stock COPY and capture native reports

- **Objective** — Deliver the first end-to-end Null run and bounded child execution.
- **Dependencies** — 3–5.
- **Scope** — Stock `table_copy` subprocess with one table sync worker and one copy connection per table, process group, monotonic clocks, wall time, process CPU, peak RSS and throughput, concurrent bounded output capture, report decoding, slot verification and atomic staging of failed and completed trials.
- **Non-goals** — Persistent Null validation, treating dispatch as a commit, profiler integration.
- **Acceptance** — Two fresh 1,000-row runs pass source, dispatch count, completion and isolation checks. Retain raw JSON, normalized timing units and OS data. Failed exit, missing report or wrong count invalidates the run.
- **Tests** — Fake child hangs, floods output, exits before report, reports malformed fields, retries, emits a secret or leaves a descendant. In separate single- and multi-batch Null diagnostics, correlate COPY stream reception, observable pending time, PostgreSQL text decode, batch construction, dispatch and completion by attempt and batch ID.
- **Deliverables** — Child supervisor, Null adapter, report decoder, sample sanitized run bundle.

**1E.1 implementation, qualification pending.** [The stock Null runner](../stock-null.md) covers a single selected source, the live handoff, child supervision, stock measurements, independent slot inspection and atomic result publication. The synthetic report exercises the decoder. The exit criterion still requires two successful real runs in the same backend. A source-only check or simulated child cannot satisfy it. Separate diagnostic trials and internal attempt, partition and batch correlations remain pending for 1E.2.

## 7 · Add DuckLake and independent readback

- **Objective** — Verify persisted values before accepting timings.
- **Dependencies** — 5, 6.
- **Scope** — Fresh catalog and local file URL, pinned extension root, pool 1, buffering off, reader subprocess, typed ordered comparison, file and snapshot observations, cleanup after readback.
- **Non-goals** — Compaction, object storage, alternate sink implementations, using file counts as proof.
- **Acceptance** — Two clean repeats per 1,000-row shape verify logical types, counts, every key and scalar, array lengths, values and order, source digest and EOF. Require successful reader exit. Null records persistent checks as inapplicable. In a separate multi-batch diagnostic, verify identical data and distinguish DuckLake encoding and representation preparation from write calls, commits and finalization.
- **Tests** — Empty table, many batches, malformed output, swapped values, reordered elements, missing and duplicate keys at equal count, NULL and empty arrays, NULL elements, integer bounds, unavailable extension, wrong catalog, readback timeout, reader crash and cleanup.
- **Deliverables** — DuckLake invocation, pinned reader contract, per-cell validation evidence and mismatch diagnostics.

**First usable milestone.** Stop expansion until tasks 1–7 can replay the [stock smoke experiments](09-feasibility-experiments.md) on an approved release host with clean teardown and demonstrate the diagnostic paths in 6–7. Resolve missing required boundaries before scheduling campaigns.

## 8 · Schedule controlled paired trials and A/A

- **Objective** — Quantify repeatability and check whether 100,000 rows yield useful measurements.
- **Dependencies** — 6, 7.
- **Scope** — Persisted seeded schedule, excluded warmups, randomized balanced AB/BA, resource controls, predeclared timeouts, fresh state, matched manifest checks and 100,000-row reference grid across both sinks and all four shapes. Start with six independent A/A pairs per representative cell and twelve exploratory A/B pairs per cell. Both counts are configurable.
- **Non-goals** — Unbounded campaigns or automatic significance decisions.
- **Acceptance** — Replay exactly the saved order. Both A/A labels reference one executable. Reject mixed backends, resource settings or observation modes in revision pairs. Publish variance, drift, batch and file distributions and failed denominators. Uncontrolled environments or material order effects prevent a gate.
- **Tests** — Seed determinism, order balance, reset verification, plan interruption, validation failure, paired censoring and actual small A/A on an approved host.
- **Deliverables** — Scheduler, A/A packet, measured noise budget and reference-size decision.

## 9 · Compare runs and publish local reports

- **Objective** — Make comparison decisions independently reproducible from saved data.
- **Dependencies** — 1, 8.
- **Scope** — Schema validation, matched pairs, [paired log-ratio analysis](08-benchmark-methodology.md), seeded paired bootstrap confidence intervals, sensitivity analysis, predeclared practical effects, JSON manifests and trial results, JSONL timelines, Markdown and JSON comparisons, sanitized replay instructions.
- **Non-goals** — Server, dashboard, absolute hardware portability, causal attribution from a total.
- **Acceptance** — Offline rerender is deterministic. Every comparison lists attempted and valid run pairs, signed effect, uncertainty, noise and exclusions. Compare distributions across revisions. Require evidence of equivalence for individual batch matches. Report failures and censoring explicitly. Incorrect or incomplete validation, mismatched endpoints or inadequate data preclude a performance verdict. Keep exploratory findings advisory. Require independent confirmation on uninstrumented runs for regression decisions.
- **Tests** — Equal samples, known slowdown, reversed throughput, zero duration, missing or invalid baseline, inadequate clock resolution, excessive noise yielding an inconclusive result, outlier, order trend, missing pair, mismatched flags, mixed clocks, different batch splits across revisions, schema upgrade and output redaction.
- **Deliverables** — `compare` command, formula reference, golden reports and compatibility errors.

## 10 · Qualify optional native export and full-sync observation

- **Objective** — Qualify the mandatory v0.1 per-batch diagnostics introduced in 3, 6 and 7. Native export and extended synchronization observation remain selectable at run time.
- **Dependencies** — 3, 7–9.
- **Scope** — Use [native signals, structured traces, external observation and temporary probes](07-instrumentation.md) in that order. Reconstruct per-batch timelines across tasks and blocking calls. Time the stages in 6–7, observable queue waits, staging, insert and completion. Bound event buffers and check producer sequences, drops and final counts. Preserve observed links among reads, rows, batches, write attempts, transactions and commits using [scoped identities](10-proposed-architecture.md). Pre-register bounded sync observation and separate the wait for assignment from progress to target.
- **Non-goals** — Required per-row or per-cell tracing, mandatory Ready, complete CDC support, modifying the original checkout.
- **Acceptance** — Select a slow batch, inspect processing, waits, encoding choice, preparation and write-call durations, show overlap and unattributed intervals and check event completeness. Report the narrowest observable boundary and limits for each mixed interval. Never sum overlap or derive wait from wall minus CPU. Reproduce singleton metrics and SyncDone on a supported pin. Flag missing notifications and incomplete timelines. Reject incompatible probes. Keep COPY attempts distinct, retain batch identity only for proven retries with distinct write attempts, intervals, outcomes and backoff, and count logical rows and shared operations once. Report [signed effects](08-benchmark-methodology.md) against matched stock. Test the 2% routine budget separately and warn at or beyond ±10% by default. Keep all diagnostics separate and verify effects on stock.
- **Tests** — Stock, separately linked, dormant, active and export treatments. For synthetic pairs with 100 ms stock, expect no warning at 98 or 102 ms and warnings at 85, 90, 110 and 115 ms. Verify signs. Check changed batching below threshold and incorrect output despite speedup. Use synthetic timelines for single and multiple batches, first-try success, failed writes then successful retry, COPY restarts with reused ordinals and identical or changed boundaries, equal counts with different data, ambiguous cross-attempt links, several batches sharing one commit, missing correlation events, drops and unmatched events, early completion, timeout, cancellation and empty finish. Check incompatible stores and patches, unchanged data and overhead pairs.
- **Deliverables** — Compatibility manifest, diagnostic timelines with coverage and loss checks, overhead assessment and supported endpoint list.

## 11 · Validate historical sensitivity and decide release readiness

- **Objective** — Test the method on a known implementation change without building a special detector.
- **Dependencies** — 8–10 and an approved campaign environment.
- **Scope** — Use the [PR 1329 parent and squash](04-destinations.md), verify both drivers, probes and extensions, compare balanced stock cells and controls, then inspect diagnostic timelines, representation counts and stage deltas across equivalent workloads.
- **Non-goals** — Reproducing a promised ratio, optimizing ETL, hardcoded PR, type or implementation rules, CI enforcement.
- **Acceptance** — Verify both builds and all retained outputs. Demonstrate end-to-end sensitivity on uninstrumented trials and use generic stage measurements to locate the affected work. Report uncertainty, overhead and confounders. Confirm material effects independently. Keep validation open if results are inconclusive or only aggregate evidence is available. Review ownership, reproducibility, compatibility, scope and outstanding risks before release.
- **Tests** — A/A negative control, scalar and array cases, unsupported representation control, swapped revisions, deliberately incompatible manifest and report replay on a clean copy of the artifacts.
- **Deliverables** — Historical validation report, support matrix, reproducibility runbook and explicit go/no-go for advisory comparisons.

Later work starts with persistent-state restart tests, CDC watermarks and multi-worker correlation. Defer additional destinations, advanced profiling, Parquet results, DuckDB analysis and web dashboards.
