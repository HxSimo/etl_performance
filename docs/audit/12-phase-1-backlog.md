# 12 · Phase 1 backlog

[Audit index](00-executive-summary.md) · PROPOSED, in implementation order. This document authorizes no implementation or campaigns. IDs are dependencies within this plan. Use [the design](10-proposed-architecture.md), [protocol](08-benchmark-methodology.md) and [risk register](11-risk-assessment.md) as acceptance references.

## 1 · Define the experiment contract

- **Objective** — Make success, time boundaries and unknowns unambiguous before building.
- **Dependencies** — Phase 0 findings. Reconcile the three missing documents when available. Start with the explicit brief and label any remaining gaps.
- **Scope** — Agree on stock COPY as the first endpoint, diagnostic sync as separate, typed units, supported platform, approved resource ownership, failure taxonomy and artifact schema v1.
- **Non-goals** — Implementation of ETL, universal event schema, fixed performance thresholds.
- **Acceptance** — Every [assessed requirement](11-risk-assessment.md) maps to a task, a later decision or an explicit exclusion. A missing optional value differs from zero. No run through FinishedCopy can be labeled fully synchronized.
- **Tests** — Review example success, missing metrics, accepted-only write, timeout, invalid data and cleanup failure records against the contract.
- **Deliverables** — Scope crosswalk, endpoint glossary, versioned plan and result examples, open decision log.

## 2 · Bootstrap the local CLI and preflight

- **Objective** — Turn a plan into an explicit, validated experiment before any mutation.
- **Dependencies** — 1.
- **Scope** — One Rust package, Clap, Serde, TOML, typed overrides, deterministic plan hashing, host and tool probes, credential redaction and read-only `doctor`.
- **Non-goals** — Auto-installation, privilege changes, remote sources, UI.
- **Acceptance** — Detect missing PG18, toolchain, extension or disk capacity with actionable errors. Missing optional profilers remain visible without disabling stock smoke runs. Identical inputs resolve identically.
- **Tests** — Unknown fields, invalid widths and sizes, conflicting paths, injected secrets, absent PMU, unavailable PG, incompatible versions and offline mode.
- **Deliverables** — CLI skeleton, preflight report, configuration reference and smoke/reference plans.

## 3 · Resolve and build immutable ETL revisions

- **Objective** — Produce reproducible child binaries without writing to the original clone.
- **Dependencies** — 2.
- **Scope** — Local SHA and tree resolution, private export, isolated Cargo targets, locked release build with DuckLake for both sinks, effective dependency and extension manifest, CLI capability checks.
- **Non-goals** — Changing branches, fetching refs implicitly, hot patches, permanent dependency changes.
- **Acceptance** — Verify binary and manifest hashes, detect compiler drift, reject unsupported revisions, preserve dirty and untracked files byte-for-byte. Same build selected for each sink.
- **Tests** — Local disposable repo with dirty files, absent ref, missing inputs, wrong feature despite valid help, changed lockfile, interrupted build and cache mismatch.
- **Deliverables** — Revision/build module, compatibility record, reproducible release-build recipe.

## 4 · Own and release a PostgreSQL 18 cluster

- **Objective** — Make trial setup, failure and cancellation safe to repeat.
- **Dependencies** — 2, 3 for real ETL compatibility.
- **Scope** — Private directory, ephemeral credentials, loopback and private socket, logical WAL, identity checks, cluster and child journal, timeouts, reaping, disk monitoring and guarded cleanup.
- **Non-goals** — User-provided servers, Compose dependency, system service changes.
- **Acceptance** — Two isolated create/stop cycles leave no listener, PID, slots or owned files. Mismatched identities block SQL or deletion. Cleanup failure preserves the primary error and blocks automatic reuse.
- **Tests** — Collision, wrong server, symlink, insufficient privileges, disk limit, cancellation after each allocation, abandoned journal and unrelated sentinel process.
- **Deliverables** — Cluster lease, cancellation handling, residue report and recovery runbook.

## 5 · Generate and certify the reference workload

- **Objective** — Make each cell comparable before launching ETL.
- **Dependencies** — 4.
- **Scope** — Versioned [SQL](08-benchmark-methodology.md), publication, OID lookup, settings, ordered source read, independent expected values, canonical digest and physical footprint.
- **Non-goals** — General SQL generator, TPC-C, concurrent writers, remote data.
- **Acceptance** — Rebuilt sources agree on schema and value digest for N = 1,000 across all four shapes. The 100,000-row plan uses the same generator. Publication contains exactly the logged table.
- **Tests** — Duplicate or missing key, off-by-one array, scalar/list distinction, null element, schema mismatch, stale OID, zero-row control and repeatability.
- **Deliverables** — Fixture module, golden small vectors, generated source manifest and SQL hash.

## 6 · Supervise stock COPY and capture native reports

- **Objective** — Deliver the first end-to-end Null run and bounded child execution.
- **Dependencies** — 3–5.
- **Scope** — Upstream `table_copy` flags, process group, clock and resource scope, concurrent bounded output capture, report decoding, slot verification and atomic staging of failed and completed trials.
- **Non-goals** — Persistent Null validation, treating dispatch as a commit, profiler integration.
- **Acceptance** — Two fresh runs of 1,000 rows each pass the count and isolation checks. Retain raw JSON, normalized timing units and OS data. Failed exit, missing report or wrong count invalidates the run.
- **Tests** — Fake child hangs, floods output, exits before report, reports malformed fields, retries, emits a secret or leaves a descendant. Real Null single and multiple batches.
- **Deliverables** — Child supervisor, Null adapter, report decoder, sample sanitized run bundle.

## 7 · Add DuckLake and independent readback

- **Objective** — Verify persisted values before accepting timings.
- **Dependencies** — 5, 6.
- **Scope** — Fresh catalog and file URL, pinned extension root, pool 1, buffering off, reader subprocess, typed ordered comparison, file and snapshot observations, cleanup after readback.
- **Non-goals** — Compaction, object storage, alternate sink implementations, using file counts as proof.
- **Acceptance** — Two clean repeats for each 1,000-row shape pass independently, including types, element order, EOF and source digest. No silent skip on reader failure. Null records persistent checks as inapplicable.
- **Tests** — Empty table, many batches, malformed output, swapped values, reordered elements, same-count duplicate, unavailable extension, wrong catalog, readback timeout, reader crash and cleanup.
- **Deliverables** — DuckLake invocation, pinned reader contract, per-cell validation evidence and mismatch diagnostics.

**First usable milestone.** Stop expansion until tasks 1–7 can replay the [smoke experiments](09-feasibility-experiments.md) on an approved release host with clean teardown. A valid smoke bundle is the first deliverable with measured data.

## 8 · Schedule controlled paired trials and A/A

- **Objective** — Quantify repeatability and check whether 100,000 rows yield useful measurements.
- **Dependencies** — 6, 7.
- **Scope** — Persisted schedule, excluded warmups, balanced AB/BA, seed, resource controls, predeclared timeouts, fresh state, matched manifest checks and representative scale pilot.
- **Non-goals** — Unbounded campaigns or automatic significance decisions.
- **Acceptance** — Replay exactly the saved order. Both A/A labels reference one executable. Publish variance, drift, batch and file distributions and failed denominators. Uncontrolled environments or material order effects prevent a gate.
- **Tests** — Seed determinism, order balance, reset verification, plan interruption, validation failure, paired censoring and actual small A/A on an approved host.
- **Deliverables** — Scheduler, A/A packet, measured noise budget and reference-size decision.

## 9 · Compare runs and publish local reports

- **Objective** — Make comparison decisions independently reproducible from saved data.
- **Dependencies** — 1, 8.
- **Scope** — Schema validation, matched pairs, [paired log-ratio analysis](08-benchmark-methodology.md), interval and sensitivity calculation, Markdown and JSON, sanitized replay instructions.
- **Non-goals** — Server, dashboard, absolute hardware portability, causal attribution from a total.
- **Acceptance** — Offline rerender is deterministic. Every comparison lists attempted and valid pairs, direction, effect, uncertainty, noise and exclusions. Correctness failure, mismatched endpoints or inadequate data yield no performance verdict.
- **Tests** — Equal samples, known slowdown, reversed throughput, zero duration, outlier, order trend, missing pair, mismatched flags, mixed clocks, schema upgrade and output redaction.
- **Deliverables** — `compare` command, formula reference, golden reports and compatibility errors.

## 10 · Qualify optional native export and full-sync observation

- **Objective** — Close the highest-value gaps without contaminating baseline timings.
- **Dependencies** — 3, 7–9.
- **Scope** — Separate diagnostic entry for final recorder export, optional pre-registered completion observer, finite waits, bounded correlation events and [overhead checks](07-instrumentation.md). Record the gap before target assignment and time to safe completion independently when observable.
- **Non-goals** — Always-on per-row instrumentation, mandatory Ready, complete CDC support, modifying the original checkout.
- **Acceptance** — Reproduce singleton metrics and SyncDone on a supported pin. Detect missing notification, dropped event or incompatible store. Keep treatments separate unless the declared budget and correctness checks pass.
- **Tests** — Dormant vs active probes, singleton and multi-batch counts, early completion, timeout, cancelled wait, incompatible patch, empty finish, unchanged data and overhead pairs.
- **Deliverables** — Compatibility manifest, diagnostic bundles, overhead assessment and supported endpoint list.

## 11 · Validate historical sensitivity and decide release readiness

- **Objective** — Test the method on a known implementation change without building a special detector.
- **Dependencies** — 8–10 and an approved campaign environment.
- **Scope** — Use the [parent and squash](04-destinations.md), verify both drivers and extensions, compare balanced cells and controls, inspect generic representation counts and confirm material findings independently.
- **Non-goals** — Reproducing a promised ratio, optimizing ETL, hardcoded type or PR rules, CI enforcement.
- **Acceptance** — Both builds and all retained outputs are verified. Report observed effects, uncertainty and confounders or explain an inconclusive outcome. Release checklist covers ownership, reproducibility, compatibility, scope reconciliation and outstanding risks.
- **Tests** — A/A negative control, scalar and array cases, unsupported representation control, swapped revisions, deliberately incompatible manifest and report replay on a clean copy of the artifacts.
- **Deliverables** — Historical validation report, support matrix, reproducibility runbook and explicit go/no-go for advisory comparisons.

Later work starts with persistent-state restart tests, CDC watermarks and multi-worker correlation. Add new destinations, richer profiles or a UI only when a specific unanswered question requires them.
