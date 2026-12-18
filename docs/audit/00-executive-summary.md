# ETL Performance Lab · Phase 0 audit

**READY WITH CONSTRAINTS** · 18 December 2026 · Supabase ETL [2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f](https://github.com/supabase/etl/commit/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f)

Use the upstream `table_copy` subprocess as the uninstrumented baseline for initial COPY to Null and local DuckLake. Prefer a private export of a local commit. The Lab owns experiment isolation, independent validation, resource accounting, paired comparisons and reproducible reports. **v0.1 requires opt-in per-batch diagnostics** to correlate events and attribute time across tasks. Disable them for baseline measurements. Use **the interval from just before `Pipeline::start` until the driver observes `FinishedCopy`** for the primary COPY measurement. A separate observer is necessary to measure full synchronization.

**Scope limit.** The three named specifications were unavailable during the initial audit. This revision incorporates the supplied reconciliation requirements. Additional requirements in the original documents remain unverified. [11](11-risk-assessment.md) records the qualification, individual assessments and unresolved questions. The decision supports starting Phase 1 after authorization. Performance regression gates remain unvalidated.

## What changes the design

| Finding | Engineering consequence |
|---|---|
| VERIFIED_FROM_SOURCE · The internal table timer ends before the parent transaction commits and any required empty durability write. The CLI waits for FinishedCopy, then begins shutdown. [03](03-initial-copy.md) | Name each window and keep its endpoints. Preserve both `pipeline_start_ms` and `copy_wait_ms`. Their sum approximates the primary window. |
| VERIFIED_EXPERIMENTALLY · Extra observers reached SyncDone on both sinks. One traced DuckLake run spent roughly 12.15 s before catch-up assignment and 6.9 ms from assignment log to target log. [09](09-feasibility-experiments.md) | Time pre-handoff delay separately. Its cause is UNKNOWN. A quiet source need not advance promptly to Ready. |
| VERIFIED_FROM_SOURCE · DuckLake reports Accepted for nonempty COPY, including the immediate path. Null returns Durable immediately and its wrapper counts dispatches. [04](04-destinations.md) | Verify the DuckLake snapshot independently. Null is a useful control for the shared source path. Subtracting times cannot isolate destination cost. |
| VERIFIED_EXPERIMENTALLY · In one-batch exports 37,121 bytes of COPY payload corresponded to a 176,000-byte decoded estimate. [06](06-telemetry.md) and [09](09-feasibility-experiments.md) | Record byte domain and denominator. Separate CPU, wall, RSS and heap observations. Existing telemetry supports triage. Exact attribution needs additional evidence. |
| VERIFIED_FROM_SOURCE · The upstream direct binary can run this fixture. The TPC-C orchestration has different workloads and sink coverage. PR 1329 has a clean parent/squash pair. [05](05-existing-benchmarks.md) and [04](04-destinations.md) | Wrap the direct binary. After A/A, check whether stock runs detect the historical effect and diagnostics locate the affected stage. Keep historical knowledge outside detection rules. |

## Evidence and limits

**VERIFIED_EXPERIMENTALLY.** Locked debug builds succeeded with installed stable Rust 1.100.1. Eight offline checks covered the scalar and all three array widths. Eleven local PostgreSQL 18.7 trials completed across stock, export and handoff variants. Each used a fresh cluster, 1,000 BIGINT keys and `INT4[]` payloads of width 8. Six Null trials passed count checks. A separate read-only process verified all keys and 8,000 ordered elements on each of five DuckLake runs. All slot checks returned zero. See [the record and exact commands](09-feasibility-experiments.md).

**UNKNOWN.** The project's pinned Rust 1.95.0 release build, 100,000-row grid, historical timing effect, probe overhead and host noise floor remain untested. Docker and Heaptrack were absent and hardware counters unusable on the inspected guest. These short debug runs support feasibility only. They cannot establish a typical cost, causal bottleneck or regression threshold.

**PROPOSED.** Support isolated native and Docker PostgreSQL 18, starting with native. Prove the same stock release binary can run both sinks with clean teardown and typed DuckLake readback of every reference shape. Check multi-batch correlation and separate encoding from write time before campaigns. Establish A/A noise, run balanced A/B trials and measure observer overhead independently. [08](08-benchmark-methodology.md) defines the protocol. Defer CDC workloads, recovery campaigns, other sinks, a web UI and permanent source instrumentation.

## Reading guide

| Document | Use it to answer |
|---|---|
| [00 · Executive summary](00-executive-summary.md) | What is ready and what remains uncertain? |
| [01 · Environment](01-environment.md) | Which repositories, toolchains and host constraints were inspected? |
| [02 · ETL architecture](02-etl-architecture.md) | Which components own workers, state and communication? |
| [03 · Initial COPY](03-initial-copy.md) | What exactly happens from configuration through handoff? |
| [04 · Destinations](04-destinations.md) | What does each sink confirm and how can PR 1329 be isolated? |
| [05 · Existing benchmarks](05-existing-benchmarks.md) | What can we reuse and how is it invoked? |
| [06 · Telemetry](06-telemetry.md) | What do the 126 described series, logs and spans actually measure? |
| [07 · Instrumentation](07-instrumentation.md) | How can missing events be observed without changing the original checkout? |
| [08 · Benchmark methodology](08-benchmark-methodology.md) | How do we run, validate, compare and report a controlled experiment? |
| [09 · Feasibility experiments](09-feasibility-experiments.md) | Which commands ran, what failed initially and what passed? |
| [10 · Proposed architecture](10-proposed-architecture.md) | What should the Lab own and what can wait? |
| [11 · Risk assessment](11-risk-assessment.md) | Which requirements are supported, constrained, blocked or still open? |
| [12 · Phase 1 backlog](12-phase-1-backlog.md) | What is the implementation order and how will each step be accepted? |

## Evidence convention and review

**VERIFIED_FROM_SOURCE** denotes inspected implementation, manifests or history. **VERIFIED_EXPERIMENTALLY** denotes observed behavior on this host. **INFERRED** marks an interpretation or risk judgment. **PROPOSED** marks a design or experimental choice. **UNKNOWN** means evidence was insufficient. A section's convention applies to its entries unless qualified. Source links target the audited commit, the locked client fork or explicitly identified historical revisions. Public issue reports provide context only.

Reviewed 641 pinned source references across 119 file/revision pairs, including metric anchors, against local Git objects and the locked dependency, checked the internal index and table structure, rendered the nine diagrams locally and compared experiment records with the retained reports before cleanup. [09](09-feasibility-experiments.md) records integrity checks. The original ETL checkout remained unchanged. The temporary experiment directory was removed. Only the 13 audit documents were added to the Lab. No Phase 1 code, commits, publication or upstream edits.
