# Stock table COPY into Null

`run PLAN` performs **one qualification** on Linux. It accepts a single unpaired stock treatment with destination Null and a uniquely selected source. Select one width or one full variant ID when required. An explicit `--destination null` selects that treatment from a wider sink set. The result records overrides. No warmup schedule or campaign is run. Smoke, Reference and Exploratory qualifications all have `benchmark_sample=false`. A successful Smoke pair establishes functional evidence for its backend only.

The supported upstream contract is commit `2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f`. Other revisions fail closed until reviewed. The [1B build](audit/10-proposed-architecture.md#offline-build-preparation--implemented) resolves the primary ref once, uses a disposable export, verifies inputs, Cargo evidence and the release manifest, and keeps the common DuckLake-enabled stock build. The runner rechecks the digest and help including connection options, then revalidates the manifest and pins the executable inode again at launch. No ETL dependency, executable selector or diagnostic hook is linked into the Lab. Use a trusted local checkout, host, toolchain and private cache. Integrity checks assume no hostile same-user writer. Build and Lab source Git status are local observations. Rebuild the Lab before qualification.

## Reproduce

Use the repository root, an already populated offline Cargo cache, and the same local Rust 1.95.0 installation used for the build. Keep each output name fresh. Set `LAB_ETL_PATH` to the checkout, and `LAB_PG_BINDIR` to the trusted native PostgreSQL 18.7 bin directory. The plan selects a commit independently of the checkout's working tree.

```sh
export CARGO_NET_OFFLINE=true
cargo build --locked --bin etl-performance
LAB=target/debug/etl-performance
export LAB_ETL_PATH="$(realpath ../etl)"
export LAB_PG_BINDIR=/usr/lib/postgresql/18/bin
ROOT="$(mktemp -d)"
for name in a b matrix
do
  sed -e "s|../../etl|$LAB_ETL_PATH|" -e "s|smoke-output|$name|" plans/smoke.toml > "$ROOT/$name.toml"
done
"$LAB" run "$ROOT/a.toml" --pg-bindir "$LAB_PG_BINDIR" --workload workloads/historical/int4-array.toml --json
```

Check exit 0, the result, the raw count, group release, slot counts, cleanup and the journal receipt before starting B. A and B use identical source settings. Compare the full variant ID, SQL SHA-256, logical proof, resolved commit, manifest and executable hashes. Local IDs, physical observations and durations may vary.

```sh
"$LAB" run "$ROOT/b.toml" --pg-bindir "$LAB_PG_BINDIR" --workload workloads/historical/int4-array.toml --json
"$LAB" plan "$ROOT/matrix.toml" --workload matrices/bytea-smoke.toml --json
"$LAB" run "$ROOT/matrix.toml" --pg-bindir "$LAB_PG_BINDIR" --matrix matrices/bytea-smoke.toml \
  --variant 123ef6dbd4c2a1a82c07db4783520cc9ca2a08ea4e5bf24f3f4dd01c4e66d4cf --json
```

That ID selects the 0.1 NULL ratio at 1,000 rows. The plan-aware preview exposes it in `workload.variants`. An explicit matrix row coordinate takes precedence over the plan default in Exploratory. The CLI rejects conflicting row overrides. Smoke requires 1,000 rows and Reference requires 100,000. A named recipe replaces implicit widths. The embedded `--width 8` alias selects the historical array at the plan volume.

For Compose use a fresh short private parent, repeat the plan generation and append these options to each new plan before execution. Verify the repository digest and version of the already local image. Omit `--pg-bindir` on all commands. No pull is allowed.

```sh
export LAB_PG_DIGEST=sha256:6cac465fdb2d06f43c6ea5460c735aeab0040349dde4999a13b5f50ac48cf774
docker --host unix:///var/run/docker.sock image inspect "postgres@$LAB_PG_DIGEST" --format '{{.RepoDigests}}'
for name in a b matrix
do
  printf '\nbackend="docker"\nimage_digest="%s"\n' "$LAB_PG_DIGEST" >> "$ROOT/$name.toml"
done
"$LAB" run "$ROOT/a.toml" --width 8 --json
```

The opt-in pair uses the real Lab CLI with fresh roots and stops on the first failure. Choose one backend per invocation and set its prerequisite variable above.

```sh
cargo test --locked --test run -- --list
LAB_STOCK_BACKEND=native cargo test --locked --test run real_stock_smoke_pair -- --ignored --exact --nocapture
LAB_STOCK_BACKEND=docker cargo test --locked --test run real_stock_smoke_pair -- --ignored --exact --nocapture
```

## Source and driver contract

The load commits before VACUUM and publication. Publication is created in autocommit. The control client starts a separate read-only repeatable-read transaction and takes ACCESS SHARE on the table. The live handoff follows the locked recheck, complete ordered binary COPY, trailer, acknowledgement and proof binding. No data writer is scheduled. Independent ETL connections can see committed objects and acquire compatible read locks. The controller performs no writes in that snapshot. Slot creation and transaction interaction still require real pair qualification. Each driver opens its own SQL and replication connections. The certification stream is never replayed into ETL.

| Lab input | Upstream run option | Report and guarantee |
| --- | --- | --- |
| Current lease | `--host 127.0.0.1`, private `--port`, `--database postgres`, `--username postgres`, `--password` | No endpoint or credentials in the upstream report. The Lab verifies PG identity and SCRAM on the control connection. |
| One published table | `--publication-name bench_pub`, `--table-ids`, `--pipeline-id` | Exact publication, `table_ids`, `table_count=1` and audited default pipeline ID. Only the live table OID is used. |
| Effective variant N | `--expected-row-count` | `expected_row_count` is input. `copied_rows` and `destination_stats.table_rows` must both equal N. They share the same counter. |
| Stock Null | `--destination null`, `--max-table-sync-workers 1`, `--max-copy-connections-per-table 1` | `benchmark=table_copy`, `destination=null` and matching worker and connection limits. DuckLake-only fields must be null. |
| Fixed batching | `--batch-max-fill-ms 1000`, `--memory-budget-ratio 0.2`, `--destination-settle-ms 0` | Matching fields and `memory_backpressure_enabled=true`. 32 MiB preferred batch size comes from the pinned code. No byte-limit field is reported. |
| Private fresh file | `--report-path report.json` | Reserved inode, one link, maximum 64 KiB, final LF, exact schema and bounded numeric conversions. |

The upstream password option feeds both connection builders. There is no shared environment-only password channel at this revision. A disposable password is visible in the driver's live argv to sufficiently privileged local observers. Use an isolated host. No raw argv, inherited libpq settings, diagnostics or untrusted strings are retained. The child has a minimal environment, a private working directory and a separate process group.

Before startup the driver registers store notifications for FinishedCopy and Errored for the selected table. Its wait task selects the first ready notification. Simultaneous readiness has no promised order. The successful branch, shutdown, cleanup and row-count check precede a successful report and exit. The wrapper counts rows and nonempty batches after a successful destination call. Null acknowledges and discards data. The count proves dispatch within that contract. It cannot detect compensated losses and duplicates, verify output cells, prove persistence or establish a database commit. Persistent validation is inapplicable. Completion is inferred from this audited path and a verified exit. There is no direct finish marker, event timestamp, retry count, SyncDone or Ready observation. See the [synthetic native report](examples/stock-null.synthetic.json), used only for decoder tests.

## Windows and units

| Result field under `driver` | Scope and precision |
| --- | --- |
| `metrics.measurements.windows` | Destination initialization, startup, COPY wait and shutdown are independent integer milliseconds converted to ns. A zero wall interval has insufficient resolution. The operational window approximates immediately before Pipeline::start through observed FinishedCopy by checked addition of startup and wait. Both components are truncated and the gap between timers is unmeasured. |
| `metrics.native_rows_per_second`, `metrics.derived_operational_rows_per_second` | Raw upstream N divided by full precision wait seconds, then Lab N divided by the estimated operational seconds. At 20 ms plus 80 ms, 1,000 rows give 10,000 rows/s operationally and 12,500 rows/s for an exact 80 ms wait. A zero sum gives no derived rate. |
| `metrics.total_ns`, `process.elapsed_ns` | Upstream truncated total from before migrations through cleanup and validation, converted to ns. Separately, monotonic parent time from spawn request to observed child exit, including scheduling and polling delay. Top-level `source_setup_ns` ends at live handoff, excluding the build. |
| `metrics.measurements.copy_process_cpu_ns`, `metrics.native_copy_cpu_micros_per_row` | Upstream process user plus system CPU over startup and wait, all threads. The native ms field is truncated. The native µs/row uses finer CPU time. Both are optional together. |
| `process.lifetime_cpu_ns`, `lifetime_cpu_micros_per_row` | Linux direct child's own user and system ticks read before reaping, divided by recorded clock ticks/s. Excludes PostgreSQL, Lab, client and descendants. The per-row value uses validated N. Missing procfs observations remain null. |
| `process.sampled_peak_rss_lower_bound_bytes` | Linux direct child's sampled VmHWM in KiB times 1,024. Nominal 5 ms polling plus supervisor work, with sample and missed-read counts. This lower bound can miss a late peak or the whole lifetime. Exit ru_maxrss is unavailable through the safe process API used here. |
| `metrics.measurements.estimated_decoded_bytes` | Wrapper estimate of table-row bytes. Binary certification bytes belong to the separate handoff proof. No aligned process startup, persistence or later synchronization timer is available. |

## Publication and recovery

The v1 qualification envelope supports arbitrary TOML identities without inventing a historical width or a batch attempt. It reuses the Lab plan, measurements and validation records. The random trial digest, source ID, SQL hash, live catalog, logical proof, Lab Git state, 1B manifest reference, process identity and separate cluster run ID link the evidence. `fixture` stays independently usable and never launches the driver.

The CLI emits a single document under `--json`. Exit codes are 0 for success, 1 for I/O or publication failure, 2 for invalid input and 3 for failed preparation or execution. Inspect `status`, `stage`, `driver.primary`, `driver.report_error`, `driver.cleanup`, `fixture.stage`, `fixture.cluster.failures` and `finalization_error`. A timeout is censored. Cancellation preserves the primary fault. The driver has its own child deadline and shutdown grace. The control budget resumes after supervision. Both child pipes are drained without retaining content. Exceeding 8 MiB per stream fails the run. Both EOFs, exit status, group disappearance, validation COMMIT and confirmation, client EOF and exit, independent slot checks and final release are mandatory. The stock driver attempts its own drops. The Lab records active and inactive counts after the child and before cluster destruction. It never issues a slot drop.

Only consume the named final output directory. Its private sibling staging directory contains `started.json`, `plan.json`, a checked `upstream.json` when available and `result.json`. Files and directories are synced around an atomic no-replace rename. Sensitive, substituted or invalid reports are withheld. Check the reported error and the limited numeric projection when available. `started.json` alone is incomplete. Publication failure sets exit 1 and reports the recovery name relative to the output parent. Never promote a stranded directory manually or overwrite an earlier result.

Accept a qualification only with a successful CLI exit, `passed=true`, `metrics_valid=true`, `publication=published`, matching raw SHA-256, a complete source proof and an independently confirmed release receipt. Keep the parent, cache, original plan and sibling `.etl-pg` journal private. On any uncertain isolation stop the sequence and follow the [1C recovery runbook](audit/10-proposed-architecture.md#lifecycle-ownership-and-errors) with the original overrides. Never signal a reconstructed PID. A new attempt requires a fresh output and lease.
