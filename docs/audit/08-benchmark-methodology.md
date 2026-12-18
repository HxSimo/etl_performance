# 08 · Reference experiment and analysis plan

[Audit index](00-executive-summary.md) · PROPOSED. These settings are decisions to test. No 100,000-row campaign was executed. The 1,000-row runs in [09](09-feasibility-experiments.md) establish mechanics only.

## Estimand and controls

For one ordinary, logged table, a quiescent source and a fresh destination, compare revisions **within each sink and payload** on process time from just before `Pipeline::start` until FinishedCopy is observed. Report startup, wait, source setup, sink initialization and handoff separately. This isolates an operational user-visible interval while retaining startup costs. The native table timer omits both source parent commit and the DuckLake barrier. See [03](03-initial-copy.md). Treat the Null contrast as a secondary system comparison.

- PG18 is suitable for the targeted storage path. Pin 18.7 and the exact binary hash or container digest, UTF-8, C locale, UTC, logical WAL, durable settings (fsync, full_page_writes and synchronous_commit on), jit off for the reference, explicit connection/sender/slot limits. Record effective values and machine placement. Check the actual version. [Upstream defaults to PG19](01-environment.md).
- Start with one table worker and one copy child. Set both flags to 1, pool size 1, buffer off, no compaction, settle 0, batch fill 1000 ms, memory ratio 0.2, emergency backpressure enabled, release binary built with DuckLake for both. Log defaults including 32 MiB cap [`crates/etl-config/src/shared/pipeline.rs:65-85`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-config/src/shared/pipeline.rs#L65-L85) [`crates/etl-benchmarks/src/common.rs:145-166`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-benchmarks/src/common.rs#L145-L166). One worker does not force a single TCP connection, batch, thread or commit. Wider arrays can change TOAST behavior, compression, target crossings and file counts. Measure them.
- Full grid is 2 sinks × 4 shapes × revisions. Treat 100,000 rows as a starting scale. If startup dominates, keep the reference and add a separately labeled larger exploratory cell. Do not silently drop slow legacy SQL cases. Compare revisions using the same fixture content, schema and physical preparation for each pair.

## Reconstructible input

Illustrative psql script on an owned source, one shape per fresh database. Use `-X -v ON_ERROR_STOP=1 -v n=100000 -v width=8`. Allowed widths are 0, 8, 32, 128. Zero selects a scalar. Validate the numeric allowlist before invocation.

```sql
select (:width = 0) as scalar \gset
begin;
\if :scalar
  create table public.fixture(id bigint primary key, payload int4 not null);
  insert into public.fixture
    select i::bigint, i::int4 from generate_series(1,:n) i order by i;
\else
  create table public.fixture(id bigint primary key, payload int4[] not null);
  insert into public.fixture
    select i::bigint, array(select (i+j)::int4
                            from generate_series(0,:width-1) j order by j)
    from generate_series(1,:n) i order by i;
\endif
commit;
vacuum (analyze) public.fixture;
create publication bench_pub for table public.fixture;
select 'public.fixture'::regclass::oid, count(*), min(id), max(id), sum(id)
from public.fixture;
```

No RNG for values. Define generator version, SQL hash, N and width, seed = null. For order use a recorded seed (proposal 1329) and save the complete precomputed schedule, independent of generator randomness. Predictable adjacent integers favor compression. Add high-entropy values, negative bounds, null and empty lists and nullable elements as separate correctness or sensitivity fixtures with their own versioned generators. Never mix controls into the main series.

## Sequence per trial

1. **Preflight.** Verify SHA, clean archive, lockfile, release profile, allocator, features, extension hashes, free space and minimum privileges. Save OS, CPU frequency policy if visible, VM status, timing source, environment allowlist and tool versions. Build both binaries first. Do not build, profile or run another trial during timing.
2. **Own isolation.** One new nonshared cluster per repetition or fully isolated restored base image verified equivalent. Unique random port bound only to loopback, private socket, fresh database, fresh catalog even for warmups, empty local directory, matching publication and inspected OID. Prove cluster identity before any SQL mutation. Ensure no previous replication slots or writers. Refuse external URLs and existing paths. Keep IDs consistent in separate clusters.
3. **Condition.** Generate, analyze and independently read source once in key order. Record count, digest, table/index/TOAST bytes and block estimates. Hold load, checkpoint policy and idle delay constant. Use a warm host page-cache policy and fresh logical state. Do not globally drop caches. Pre-vendor extensions. Exclude first full warmup per revision, sink and shape, repeat warmups if a prespecified pilot shows instability. Record warmups. Every measured trial launches a new process.
4. **Control resources.** On this six-vCPU guest try CPU sets 0–1 for PostgreSQL, 2–4 for child and native threads, 5 for observer, with fixed Tokio worker count (e.g. 2), if allowed. Verify effective affinity and inherited limits. Set identical explicit memory caps in owned containers/cgroups when available, for example 6 GiB ETL and 4 GiB server after a pilot. Record actual capacity detected by ETL, swap, throttling, host steal and concurrent load. Without enforcement mark environment uncontrolled. Do not change global settings. Prefer dedicated bare metal for regression decisions.
5. **Observe.** Start child timer and OS accounting at spawn. Use the direct flags in [05](05-existing-benchmarks.md). Capture detailed windows below. Require process exit, parseable complete JSON, correct schema/IDs/count, no unexpected errors/retries, and no remaining active slots. Detect early exit racing a wait. Stock binary offers no internal guarantee of bounded notification time [`crates/etl-benchmarks/src/table_copy.rs:427-449`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-benchmarks/src/table_copy.rs#L427-L449). Set a pilot-based fixed timeout for the whole matched cell before measurement (provisional 600 s child, separate 120 s setup and 60 s shutdown grace). On timeout classify censored, request controlled cancellation if supported, then terminate only owned process group, reap, preserve evidence and mark pair incomplete. Never treat a deadline as a successful duration.
6. **Validate outside timing.** Use a new process and new read-only DuckLake attachment at the settled catalog. Stream `SELECT id,payload FROM verify.public.fixture ORDER BY id`. Compare both source and destination against an independently evaluated generator for every key 1…N and every value including null tags, array lengths and element order. Verify expected logical column mappings and final EOF. Store counts and SHA-256 over an agreed binary encoding (signed big-endian i64 key, scalar/list tag, presence byte, u32 length for lists and presence + signed i32 per present value). Stop comparison on mismatch but retain first sanitized difference. Raw Parquet globbing can read stale or superseded data. For Null assert source truth, dispatched counts, successful completion and input metric agreement. Mark persisted validation inapplicable. Equal counts cannot detect compensating drops and duplicates.
7. **Reset.** Record slots, errors, server statistics, snapshot and file inventory before deleting owned state. Close readers, join child and helpers, stop owned server, verify stopped and remove only registered owned directories and volumes. Retain sanitized result files separately. Any residue blocks reuse. Cleanup failure is recorded alongside the primary error.

## Time contract

Use process-local monotonic timestamps. In a continuing driver register both notifications before producer launch, take `t0` immediately before start, `t1` on successful return, `t2` on observed FinishedCopy, `t3` on first observed SyncDone or Ready, `t4` after shutdown. Record early notification receipt and state producer timestamps separately if available. A timestamp sampled after waiting includes scheduling delay. See [`crates/etl-benchmarks/src/table_copy.rs:207-242`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-benchmarks/src/table_copy.rs#L207-L242) [`crates/etl/src/test_utils/store/test_store.rs:132-168`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/test_utils/store/test_store.rs#L132-L168).

| Quantity | Direct or derived | Exact interpretation |
|---|---|---|
| Startup | Direct driver duration | t1−t0. Excludes sink construction. Includes configured migration check. |
| COPY wait | Direct driver duration | t2−t1. Includes worker bootstrap and confirmation, potentially misses concurrent startup work. |
| Primary operational COPY | Direct with added clock, derived from JSON otherwise | t2−t0. Adding integer startup and wait approximates it with truncation and a small inter-timer gap. Preserve raw fields. |
| Internal table | Native histogram singleton | [Planning through join and monitor stop](03-initial-copy.md), zero on empty plan. Require count = 1 for interpretation as an individual duration. |
| Post-copy tail | Derived from new direct marks | t3−t2 includes SyncWait, catch-up and observation delay. Pure catch-up needs assignment and safe-completion instants. Missing t3 is unavailable. |
| Synchronization and shutdown | Continuing driver only | t3−t0 and t4−t3. Ready separately optional. Stock shutdown follows t2 and its total_ms is a different window. |
| Process CPU | Direct resource delta | Unix user + system CPU for all child threads over start through copy wait [`crates/etl-benchmarks/src/common.rs:1321-1368`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-benchmarks/src/common.rs#L1321-L1368). Separate exit and server CPU. CPU/wall = average cores, can exceed one. |
| Waiting | Timing probes or proxy | Time specific blocked futures and classify by resource. Wall minus process CPU is invalid with concurrent threads. Runnable delay and storage wait may overlap. |
| Throughput | Derived | Validated N divided by declared window in seconds. Upstream rows_per_second uses copy wait. Also report N/(t2−t0) and CPU µs/row. Separate estimated decoded, COPY body, WAL and file bytes. |
| Memory | Direct high-water or sampled lower bound | Exit ru_maxrss on Linux in KiB for the measured process. Record observer interval (initially 20 ms), missed samples and current RSS. Distinguish VM pressure, heap live bytes, allocation volume and peak RSS. |
| Allocations | Instrumented | Offline allocator call/byte deltas or audited profiling builds. Account separately for native code and allocator coverage. |

## Inference and reporting

- Predeclare primary metric, direction, practical effect threshold and family. Run A/A first with identical artifacts under different labels. A proposed pilot of 6 pairs per representative cell estimates drift and noise. Reserve significance claims for confirmation. Check order interaction and thermal trends. Resolve material A/A bias before A/B. Pilot separate from confirmatory data.
- Start with 12 complete pairs per cell for exploratory A/B. For confirmation fix the number before collection using pilot dispersion and a chosen minimum effect. Balance AB/BA within adjacent blocks, randomly choose the first order by seed and interleave shapes in a saved schedule. Use independent resets. Keep build, runtime options, logging and profiling treatment matched. Do not count batches as independent repetitions.
- For positive times compute `d_i = log(B_i/A_i)`. Report raw pairs, medians, IQR, MAD, paired effect `100 × (exp(median(d)) − 1)` and a seeded 95% percentile bootstrap interval resampling complete pairs (10,000 draws, stratify by order). For throughput reverse loss direction. If time rounds to zero obtain finer clocks. Do not use ratios of unrelated medians as paired evidence. Flag small samples, dependence and poor precision as inconclusive.
- Flag observations beyond 3 scaled MAD from the median paired log ratio when MAD is nonzero. Retain them and show sensitivity separately. Report failed, censored, incorrect, retried and excluded observations with reasons and both denominators. Predefine any replacements by full pair. An asymmetric failure rate is an outcome.
- For one primary time metric, issue an advisory only when the lower confidence bound exceeds the larger of 5% and the predeclared A/A noise budget, with correct outputs and matched manifests. Require confirmation in a new block. Treat other metrics as exploratory or adjust family coverage (e.g. Bonferroni across eight primary cells). Publish an uncertain result when variance or confounding overwhelms evidence.
- Pair stock vs instrumented builds at identical SHA and alternate order. Separate linking, dormant probes, enabled recording and export. Proposed routine budget +2% wall and CPU/row upper confidence bounds with unchanged correctness and no missing events. A noisy host can leave this unproven. Flag any altered batch distributions, RSS spikes or dropped records. Keep heavy diagnostics outside regression samples.
