# 10 · Proposed Lab architecture

[Audit index](00-executive-summary.md) · PROPOSED. This is a design for a local Linux CLI specialized for Supabase ETL. Phase 1A implements the contracts, plan inspection and read-only preflight. Phase 1B adds offline build preparation. Phase 1C implements the cluster lease and an isolated provisioning check. Real qualification is separate for each backend. Benchmark execution remains proposed. [Inputs and evidence](09-feasibility-experiments.md) establish which pieces can be reused.

## Main decision

Run the pinned upstream `table_copy` as the uninstrumented baseline subprocess. Keep the Lab independent of ETL's Cargo graph, runtime, global allocator and process recorder. Reuse its flags, report and sink logic. Use the same binary for Null and DuckLake. The Lab owns orchestration, resource accounting, independent validation, statistical comparison and reproducible reporting. It must also provide opt-in per-batch diagnostics, event correlation and performance attribution in v0.1. Use a separate diagnostic build for [coverage gaps](06-telemetry.md). With this boundary an incompatible upstream revision can fail preflight without breaking the Lab build. A process per trial resets global telemetry and captures exit status even when a benchmark fails before JSON emission.

```mermaid
flowchart TD
    CLI["Local CLI + TOML"] --> Plan["Resolved plan and schedule"]
    Repo["Local ETL clone · read only"] --> Build["Owned export and locked build"]
    Plan --> Build
    Plan --> Lease["Create owned PG18 cluster"]
    Lease --> Seed["Seed source and publication"]
    Lease --> Catalog["DuckLake only · catalog and local files"]
    Build --> Child["One table_copy process"]
    Seed --> Child
    Child -->|DuckLake| Catalog
    Child -->|Null| Count["Dispatch counters"]
    Child --> Collect["JSON, exit usage and optional native series"]
    Seed --> Verify["Independent expected values"]
    Catalog --> Reader["Fresh read-only reader"]
    Reader --> Verify
    Count --> Verify
    Verify --> Final["Validation and teardown record"]
    Collect --> Final
    Lease --> Final
    Final --> Results["Immutable run bundle"]
    Results --> Compare["Paired analysis and Markdown report"]
```

The arrows show dependencies. The cluster can be native or Docker-based. In diagnostic mode the collector also receives correlated events independently of optional native exports. Destruction waits for child exit, artifact capture and reader exit. Null has no persisted comparison. [03](03-initial-copy.md) defines the worker handoff, [04](04-destinations.md) explains the separate catalog and [05](05-existing-benchmarks.md) specifies the child command.

## Technology choices

| Choice | v0.1 decision | Reason and later option |
|---|---|---|
| Rust | Use for the CLI and typed result model | Convenient process control, explicit numeric units and local integration tests. Keep upstream types out of the result schema. |
| Cargo workspace | Start with one package, library modules and a CLI binary | A second reader package may justify a workspace if matching native builds need independent locks. Never add members to the user's ETL workspace. |
| Tokio | Use only where I/O warrants it | A blocking supervisor with dedicated pipe readers and a deadline loop suffices for serial trials. Async postgres clients or signal handling may justify Tokio. ETL already owns its runtime in the child. |
| Clap | Adopt for a small fixed command set | Validate overrides before acquiring any resource. Execute argv vectors directly. Avoid a shell command language. |
| Serde | Adopt with versioned structs | Reject typos in plans. Preserve unknown upstream output fields. Reject missing required semantics. |
| TOML | Adopt for human-authored plans | Record the resolved plan as canonical JSON for stable comparison. Explicitly record CLI overrides. |
| Docker Compose | Support Docker and native PG18 in v0.1 | Start with a local PG18 bindir. This guest lacks Docker and upstream defaults to PG19 [01](01-environment.md). Pin image digest, network, project ID, port, resource limits and owned volumes for Docker. Never use global prune. |
| Git worktrees | Prefer per-SHA archive | The build succeeded without .git. For build scripts requiring VCS use a detached worktree of a private clone [07](07-instrumentation.md). |
| JSON and JSONL | Adopt | One signed-off schema per completed trial, one append-only sequence for samples and lifecycle. Raw reports remain available after parser changes. Partial final lines must be detectable. |
| Parquet | Defer as a report format | Small sample counts need no columnar layer. Add derived exports for large event streams only. Parquet files in the lake remain part of the measured system. |
| DuckDB | Required for independent DuckLake verification, deferred for Lab analysis | Use a separate compatible reader process and a read-only catalog attachment after the timed child. Pin engine and extensions. Avoid linking the heavy C++ engine into the supervisor. |
| Axum | Defer | Local static Markdown and machine-readable artifacts need no server or listening port. Revisit for multi-run exploration. |
| React and TypeScript | Defer | Stabilize run semantics and missing-value handling first. Any later UI consumes versioned artifacts, never the active database. |

## Proposed layout and direction

```text
Cargo.toml
src/
  main.rs          CLI parsing, exit status, signals
  lib.rs           use cases
  model.rs         plans, units, identities, run outcomes, capability flags
  plan.rs          config, validation, schedule, manifest comparison
  revision.rs      local Git resolution, export, build and fingerprints
  etl.rs           supported CLI and report mappings, endpoint checks
  postgres.rs      cluster lease, identity, logical WAL and SQL fixture
  trial.rs         ordered lifecycle, deadlines and cleanup ledger
  observe.rs       child handling, process usage, optional telemetry
  verify.rs        independent generator, reader protocol and comparisons
  artifacts.rs     redaction, bounded logs, atomic finalization
  compare.rs       paired statistics and report rendering
plans/             example reference plans without credentials
tests/             captured sanitized contracts, local integration and failures
docs/              audit, runbook, schema and limits
```

`main` invokes use cases. `trial` coordinates concrete PostgreSQL, revision, ETL, observer and verifier modules through small value types. Infrastructure modules depend on `model`. In diagnostic mode `observe` links COPY reception, pending intervals, text decode, batch construction and dispatch to queue waits, DuckLake representation preparation, write calls, commits and finalization. `compare` reconstructs each batch timeline with observed waits, overlap, gaps and event loss using [07](07-instrumentation.md). It consumes stored records without requiring Git, PostgreSQL, native extensions or network. Keep the reader protocol minimal, e.g. typed ordered rows over a bounded pipe. Validate the final row and child status before accepting any digest. Avoid dynamic adapters or a plugin registry.

## Inputs and comparison identity

Run from the Lab root with Rust 1.95 or newer on Linux. The plan and doctor commands inspect one plan without creating its output directory.

```bash
cargo run --locked -- plan plans/smoke.toml
cargo run --locked -- plan plans/reference.toml --mode diagnostic --width 32 --json
cargo run --locked -- doctor plans/smoke.toml --json
```

[Smoke](../../plans/smoke.toml) and [reference](../../plans/reference.toml) use the audited ETL ref and expect a sibling checkout. Use a UTF-8 TOML file up to 1 MiB. Unknown keys fail. Explicit flags override file values, then the defaults below apply. `--rows`, `--mode`, `--backend` and `--pg-bindir` replace the corresponding values. `--width` and `--destination` each replace a whole set with one selection. Conflicting settings fail after merging.

| TOML inputs | Schema 1 rules |
|---|---|
| `schema_version`, `etl_path`, `revision`, `output_root`, `rows` | All required. Version 1, local checkout, simple local ref or object name, new private directory and row count. Never put secrets in plans. Use paths relative to the file or absolute paths. Keep output disjoint from inputs, without parent traversal or Git metadata. Existing resource path components must be real directories. Unset `PGSERVICE` and `PGSERVICEFILE`. |
| `platform`, `postgres_version`, `backend` | Fixed `"linux"` and `"18.7"`. Default `"native"` uses `pg_bindir` (default `/usr/lib/postgresql/18/bin`). Doctor probes custom directories only on PATH or explicitly selected by `--pg-bindir`. For `"docker"` omit `pg_bindir` and supply `image_digest` as `sha256:` plus 64 hex digits for the local postgres image. |
| `widths`, `exploratory` | Default `[0]` selects INT4. Use 8, 32 or 128 for INT4 arrays. Set `rows` to 1000 or 100000. Only explicit `exploratory = true` selects larger sizes, bounded by the largest generated INT4 value. |
| `destinations`, `extension_root` | Default `["null"]`. Include `"ducklake"` for local storage with an owned PostgreSQL catalog. Only then specify the vendored root (default `extensions`, containing `2.0.1/<platform>/`). |
| `mode`, deadlines | Default `"stock"` requests the unmodified driver. `"diagnostic"` explicitly requests separate per-batch instrumentation. Positive `setup_timeout_s`, `child_timeout_s`, `shutdown_grace_s` default to 120, 600, 60. See [08](08-benchmark-methodology.md) for fixed build and COPY settings, also expanded in JSON. |
| `warmups`, `candidate`, `pairs`, `order_seed` | Default zero warmups for smoke, otherwise at least one (default one). Optional candidate ref enables pairing inputs, default 12 pairs and seed 1329. Set 6 pairs explicitly for the proposed A/A pilot. Scheduling belongs to Task 8. |

`--json` emits one document with a `plan` or `environment` and the names of applied overrides, or an `error`. Exit 0 means successful inspection, 1 an I/O failure, 2 invalid arguments or configuration and 3 an unavailable, incompatible or unknown required local check. Doctor separates optional tools and deferred verification from required local checks. It queries installed tools with a two-second deadline per command, ignores user Docker contexts and uses only `/var/run/docker.sock`. File presence cannot establish extension compatibility. Host memory, available parallelism and disk bytes do not certify effective limits or sufficient capacity. No toolchain installs, image pulls, builds or servers.

The schema 1 plan digest is lowercase SHA-256 over compact UTF-8 JSON `[1, experiment]` in [struct field order](../../src/plan.rs), using integer numbers, sorted unique widths and destinations (Null first), and no maps. All resolved settings and input fingerprints are included. Local paths use SHA-256 of normalized absolute path bytes, refs use SHA-256 of the supplied name. Moving a plan to different resolved paths changes its identity. Retain the original TOML and overrides privately for replay. Override provenance, application version, runtime IDs, timestamps and host observations are outside the digest. A matching plan does not establish revision, build or execution equality. Unsupported schema versions fail. [Plan tests](../../tests/plans.rs) and [trial examples](../../tests/contract.rs) exercise these contracts.

The proposed `run PLAN` will resolve local commits to full SHAs, disallow arbitrary executables, display resource scope, choose ports, identifiers and ephemeral secrets internally, and save the order before trials. For `compare RUN_SET` preserve the following requirements.

- Record independent hashes for build identity (commit, tree, lock, features, patches, compiler, flags, allocator, binary), workload (generator, source schema and values, settings), treatment (stock, export or diagnostics, probe set, filters and sampling settings), backend and effective resources, execution host and analysis recipe. A/B allows the declared revision and resulting changes in binary identity. Surface dependency drift and forbid a causal single-change claim when builds differ beyond that change. A/A requires exact binary equality. Reject mixed backends or treatments in revision comparisons. Record nuisance IDs such as random ports separately.
- Compatibility evidence per revision includes metadata, actual build, CLI signature, report fixtures, recognized units, terminal predicate, supported metric set and smoke results. For example, CLI `ducklake` becomes JSON `duck_lake` in [09](09-feasibility-experiments.md). Keep this mapping explicit. Reject semantic uncertainty. Optional missing fields retain a reason. Missing required fields fail the trial. A patch must satisfy [07](07-instrumentation.md) before being enabled.

## Offline build preparation · implemented

Run from the Lab root with trusted local code. Cargo build scripts and the resulting binary's help parser execute as the invoking user. The private directory isolates build inputs and outputs. Use a separate security sandbox for untrusted code.

```bash
cargo run --locked -- build plans/smoke.toml
cargo run --locked -- build plans/reference.toml --json
cargo run --locked -- build plans/reference.toml --mode diagnostic --build-timeout-s 7200 --json
```

The same overrides and schema 1 plan digest apply. The command resolves both requested refs before preparing either build. A plan with a candidate produces two role records. JSON contains `build` and `overrides` or a sanitized `error`. Exit 3 indicates preparation failed, including unsupported revisions and interrupted builds. No PostgreSQL or Docker checks run. The two-hour default deadline covers the entire request, including lock contention. It is independent of trial deadlines.

- **Source.** Use a local SHA-1 checkout with a real `.git` directory. HEAD, local Git refs, tags and unambiguous object names must resolve to commits. Only pinned IDs drive subsequent exports. The Lab verifies a Git tar archive against the complete recursive blob and mode listing. Missing or transformed files, gitlinks, links beyond a regular sibling, and layouts requiring additional VCS metadata are unsupported. The archive limit is 512 MiB. Git optional locks, replacement objects and network transports are disabled.
- **Tools.** Provide installed Rust and Cargo 1.95.0 directly on PATH or under rustup, system Git, tar, cp, C and C++ compilers, ld, ar and make. No proxy installs. The supported workspace uses resolver 3, edition 2024, the expected driver, jemalloc, thin LTO, opt-level 3 and 16 codegen units. Unsupported committed Cargo configuration and ancestor Cargo config files fail closed. Only workspace aliases are permitted. Prepopulate the locked dependencies in a trusted local Cargo home. Each new compile copies registry indexes, packed crates and Git object databases to a private Cargo home. Allow space for both the copy and a fresh release target. Missing dependencies fail offline.
- **Recipe.** From the private workspace root, the Lab runs `cargo metadata --locked --offline --no-deps --format-version 1` and the command below with a cleared environment, explicit compiler, three jobs, native host target, private home, Cargo home, extension path, temporary and target directories. It remaps the private root to `/etl-lab` in Rust compilation. Native build scripts and linkers can still embed paths or other host details. Equal inputs alone cannot establish equal executable bytes.

```bash
cargo build --locked --release -p etl-benchmarks --features ducklake --bin table_copy --offline --message-format=json
```

The Lab checks Cargo's successful final message, package ID, target, profile, effective feature and dependency evidence and the emitted executable. On Linux the binary entry, benchmark library root and allocator macro must match the audited bytes at `2f8ea8a4`, including the global allocator and `malloc_conf`. Even formatting changes in these three files require review. The Lab checks both Cargo target paths, the non-MSVC dependency binding, locked crates.io checksums and compiled features of `tikv-jemallocator` and `tikv-jemalloc-sys`. Runtime allocator behavior remains unverified. Only `--help` and `help run` are invoked. The `--destination` option must list both `null` and `ducklake` in a single Clap value list. The stock executable serves both sinks. The DuckDB crate pin `=1.20001.0` corresponds to engine 2.0.1. The current report inspects configured extension files separately on every request. Audit digest comparisons for Linux amd64 are historical observations. Authenticity, loadability, report semantics, COPY, correctness and probe qualification remain unverified.

**Storage and verification.** The private `.etl-performance-builds` directory lives under the nearest existing parent of `output_root`. Reported paths are relative to that parent. Keep this location disjoint from inputs and leave the experiment output fresh. Local publishers lock the cache directory. Each build uses an exclusive staging directory. A verified directory is published by a non-replacing rename. Raw stdout and stderr go to separate bounded temporary files. Retained Cargo logs contain sizes, status, artifact counts and selected numeric diagnostics. Interrupts terminate the owned process group. Stale staging directories never qualify for reuse.

The version 1 `<input_sha256>/manifest.json` uses compact UTF-8 JSON, struct order, sorted maps and sets. The three SHA-256 domains are independent.

| Digest | Serialized input |
|---|---|
| `input_sha256` | `record.inputs` including verification policy 2, commit, tree, exported inventory digest, source blobs, configuration and lock digests, compiler and native identities, recipe, locked packages, patches and treatment. Role, requested ref, sink and runtime file availability are outside lookup. |
| `artifact_sha256` | `record.artifact` including input digest, relative binary name, length, executable digest and compiled units with features and indices into the locked packages. |
| `manifest_sha256` | `record` including the original build request, fixed measurement settings, extension snapshot, compatibility evidence and the two preceding domains. The enclosing digest field is excluded. |

Earlier build policies use different keys. Their entries remain untouched and require a fresh build. A hit requires fresh source and toolchain evidence, canonical manifest bytes, all three digest checks, compatible compilation and treatment evidence, the diagnostic patch when applicable and a matching executable. Corruption blocks reuse. These local integrity checks assume a trusted cache owner. A/A requires matching executable hashes. Keep each request's JSON to retain the current role, ref fingerprint, extension observations and plan linkage.

**Diagnostics.** Both modes first reject known patch postimages and possible Lab instrumentation in committed Rust files under `crates/`. The token scan reserves `LAB`, `LabBatch`, `LabPartition`, `LabWrite`, `lab_*`, the `"etl_lab"` literal and the benchmark's sync observer call, even in inactive code. Comments are ignored. Stock means no recognized Lab probes. Third-party or rewritten instrumentation can escape detection. The [temporary patch](../../src/build/diagnostic.patch) targets the [audited source boundaries](../../src/etl.rs). Exact Git blobs, `git apply --check` and an inventory of expected postimages protect a second disposable export. The v2 adapter emits `etl_lab` source windows per COPY attempt and partition. Each window aggregates active polls, text decoding, accumulation and local Pending-to-poll gaps. A gap crossing a flush belongs once to the flushed window. It can include the separately recorded consumer interval, backpressure and scheduling delay. Open durations are lower bounds at scope drop and imply no next poll. Write records distinguish admission, invocation, successful method return, failure, sender signal and receiver resumption. Only nonempty successful method returns count as dispatches. Accepted still requires an ID-less Durable barrier. New durations and offsets use monotonic nanoseconds, with write offsets relative to native dispatch start or barrier entry. DuckLake probes cover immediate preparation, representation, staging, insert and commit. A single-table sync observer pre-registers before start and waits up to 30 seconds after copy. This changes the diagnostic lifetime. Trace activation, loss checks, complete retry and queue correlation, overhead and runtime behavior require later trials. Unknown boundaries block the diagnostic build. The Lab built the patched audited export in release mode with Rust 1.95.0 and verified the executable’s help output and cache reuse.

## Lifecycle, ownership and errors

1. **Resolve and build** before timing. Only trust explicitly selected local code. A build executes its build scripts. Use a private working directory and environment allowlist. Cache immutable executables by complete build identity, keep build logs separate, prefetch extensions and verify digests.
2. **Acquire** a unique private root and ownership journal. Record run ID, canonical paths, file identities, child group, server data directory and start identity before advancing. For Docker verify the owned project, container, network and volume IDs as well. Reserve space for WAL and logs. Create a fresh cluster per trial, loopback and private socket only, verify process identity and `SHOW data_directory` before creating databases. Generate the source and verify it independently. Build catalog and lake only for DuckLake. [08](08-benchmark-methodology.md) defines the exact fixture.
3. **Run** one owned child. Drain both streams concurrently with limits and redaction, monitor its PID and exit status, capture time and OS resource scope. Keep credentials out of retained argv and logs. If upstream requires argv secrets, use an isolated host and disposable credentials. Disable diagnostics for baseline runs. No unrelated writers, profiler or compaction during baseline. Store original report timestamps and endpoints.
4. **Validate** the output, slot state and expected sink-specific invariants outside timing. Propagate child errors even with parseable JSON. Timeouts, missing required observations and failed or incomplete validation invalidate the trial. The timing window and validity checks have different ends.
5. **Release** readers and child, then server, then owned containers, networks, volumes and private files as applicable. On cancellation stop scheduling, request graceful exit where possible, enforce a bounded escalation for the owned group and reap. Verify process identity before signalling. Journal each release. After a crash allow recovery only with matching run token, owner, root and process start identity. Reject symlinks, ambiguity or shared resources. Report unresolved residue with its exact path. Preserve the primary error and every cleanup error. Block the next trial on uncertain isolation.
6. **Finalize** by syncing and renaming a staging result directory on the same filesystem. Include attempted, failed, censored, corrupted, invalid and complete states with stage and cause. An interrupted journal alone never qualifies as a valid sample. Comparing never mutates the originals.

**Provisioning check and recovery.** Run `cluster` explicitly to exercise one lease without a build, fixture, publication or ETL child. The check uses the plan and the same overrides as `plan`. It never creates the requested experiment output. Exit 0 requires verified acquisition and release, or successful explicit recovery. Exit 3 includes missing prerequisites, timeout, cancellation and uncertain cleanup. JSON always marks the provisioning report as ineligible for benchmark use. Keep the report alongside the private journal.

```bash
cargo run --locked -- cluster plans/smoke.toml --pg-bindir /usr/lib/postgresql/18/bin --json
LAB_PG_BINDIR=/usr/lib/postgresql/18/bin cargo test --locked --test cluster real_native -- --ignored --nocapture
LAB_PG_DIGEST="$LOCAL_POSTGRES_DIGEST" cargo test --locked --test cluster real_compose -- --ignored --nocapture
```

The two opt-in tests each run twice and print their private evidence parent. Supply the verified local postgres **repository** digest including `sha256:` in `LOCAL_POSTGRES_DIGEST`. To use the CLI with Docker, copy the smoke plan to a private directory, add `backend = "docker"` and `image_digest = "sha256:…"` with the full verified digest, omit `pg_bindir`, then run `cargo run --locked -- cluster /path/to/plan.toml --json`. Keep that plan and its location for recovery. No fallback or automatic pull is supported.

- Native Linux requires an unprivileged user, readable procfs, pidfds, loopback and one trusted 18.7 installation with executable regular files for `postgres`, `initdb` and `psql`. Select a custom directory explicitly or put it on PATH. Use a short local output parent without spaces or commas so the private socket directory fits in 90 bytes. The foreground server inherits host limits. CPU affinity, visible cgroup limits and filesystem type are observations. Missing limits remain unknown.
- Docker uses only the local Unix socket and Compose with an already present [PostgreSQL 18 image layout](https://github.com/docker-library/postgres/blob/master/18/bookworm/Dockerfile). It requires a measurable daemon storage root, the image entrypoint, shell, core utilities, procfs, `pg_controldata` and `psql` in the image. [Compose create](https://docs.docker.com/reference/cli/docker/compose/create/) uses an explicit project, file and empty environment file with builds, pulls and recreation disabled. Each run has one bridge, a local named volume at `/var/lib/postgresql`, PGDATA at `18/docker` under that mount and one ephemeral IPv4 loopback publication. Only the final PID 1 postmaster can pass inspection. The private in-container socket uses local trust. A separate read-only bind mount exposes only the supervisor’s private Unix socket directory to the image. Use a short local output parent so the full socket path fits in 107 bytes. For each host check, the image’s own `psql` connects through this socket and the supervisor relays bytes to the inspected `127.0.0.1` publication. No host PostgreSQL client, visible Docker proxy or preserved source port is required. TCP requires libpq SCRAM with server verification on both backends. Authentication failure or a missing transport blocks handoff. The two-CPU quota and 4 GiB memory cap follow the provisioning example in [08](08-benchmark-methodology.md). The 128 MiB shared memory segment matches the chosen buffer size. These are Docker limits, with no CPU placement or benchmark qualification implied.
- Both servers use 32 connections and eight senders and slots each. These allow the single Apply and table workers plus setup, control, catalog and inspection connections with spare capacity. Shared buffers are 128 MiB and WAL targets are 80–256 MiB. Require 512 MiB free before allocating and throughout setup on the evidence and data filesystems. This reserves one 256 MiB WAL target plus the same allowance for initialization, checkpoints and diagnostics. WAL targets are soft. Workload capacity requires separate sizing. Unknown capacity fails closed. Server logs are discarded and helper stdout is capped at 256 KiB. Only validated fields survive. Use a trusted local user and daemon, with no other writers to the private scope.
- Before the first SQL inspection, the supervisor records the control-file system identifier and postmaster start time. Every inspection repeats the independent backend checks and compares both values with the journal. Read-only SQL on the private socket checks identity, settings and slots. A separate authenticated host connection must return the same identity and settings. The Docker relay limits each direction to 512 KiB per inspection. These bounds cover only provisioning.
- `with_cluster` opens and checks the host route again at handoff. Its callback borrows the live, noninteractive `psql` session that returned the checked result. The provisioning callback only closes it. Task 5 must keep the session supervised and drive the relay during use. Every new connection needs its own ownership check, server authentication and read-only identity check before any fixture SQL. A reported port conveys no authority for a later connection. No database or publication has been prepared. The setup deadline covers all retries. SIGINT, SIGTERM and SIGHUP cancel setup. Release gets one independent shutdown grace period, reserving time after the last read-only slot check for stopping and verification. The ETL child deadline is unused.

**After interruption**, stop scheduling in the affected scope. The first acquisition uses the nearest existing parent of the resolved `output_root`. Later calls search its ancestors for the original private `.etl-pg` directory. They take nonblocking directory locks from root to leaf, check identities again and hold the relevant lock through finalization. Changing the plan filename or creating intermediate directories does not move the evidence. All pending runs sharing that scope block reuse. Unresolved old journals without an output fingerprint are treated conservatively.

Read `evidence_parent_levels` from the cluster report. Starting at the resolved output path, remove that many trailing components and append the displayed relative `evidence` path. For `results/benchmark-001` and `[2]`, remove both components, even if `results` now exists. For old reports without levels, look for `.etl-pg/<run-id>/journal.jsonl` in each real ancestor, starting at the output's parent. Never follow a symlink. Keep `owner`, the synced journal and any `release.json`. Only `work/` is disposable after verified release. Treat the whole directory as private.

While a run needs reconciliation the supervisor also keeps a mode-0600 witness at `/tmp/.etl-pg-<uid>-<sha256>`. The digest covers the absolute path bytes of the directory containing `.etl-pg`. Use the same host and sticky `/tmp` namespace. The supervisor syncs intent before creating this witness and syncs the witness before allocating external resources. The witness detects a missing or substituted scope. It never authorizes cleanup. After confirmed cleanup, the supervisor syncs the final journal record, syncs a private release receipt, publishes it without replacement, syncs the run directory and only then removes the witness and syncs its parent. Keep the original ancestors and evidence accessible. If both the tree and this temporary witness disappear, or a legacy tree was moved before a witness was created, discovery cannot reconstruct the old location. Stop scheduling and reconcile from the retained report and host records.

Discovery still enumerates every run under the same ancestor locks. For an inactive run it checks the versioned receipt checksum against the owner token and receipt inode, the run, user, plan and scope binding, the identities and permissions of the scope, index, directory, marker and journal, the journal size and nanosecond modification and change timestamps, and absence of `work/`. The receipt binds the final chain digest to that file generation. This shortcut assumes a trusted local filesystem with reliable change timestamps and no other writers. It cannot detect silent damage that preserves all observed metadata. A malformed, substituted or stale receipt blocks automatic reuse. Preserve the files for independent reconciliation.

Missing receipts, including legacy v1 histories, require full verification from the first record. Only a confirmed release without a pending witness or conflict can be migrated automatically. Migration adds a receipt without rewriting the journal. An unpublished temporary file after a crash carries no authority. A remaining witness requires explicit recovery even if the receipt is visible. Recovery always audits the requested chain, including intermediate checksums and conflicts, before acting. Repeating recovery of a released run also performs this audit.

The setup deadline and cancellation cover discovery, audit and migration before run allocation. Already synced receipts survive an interrupted migration. Retry with the original plan. Once cleanup owns the run it has its own shutdown grace. Checks are cooperative and cannot interrupt a single blocking filesystem call. A v1 journal is limited to 64 MiB. Setup stops before the last 4 MiB to leave room for shutdown checks and their helper snapshots. This allowance is finite. On `journal_full` inspect the cleanup result and retain all evidence. If recovery cannot record its checks within the remaining space, use the manual reconciliation procedure below. Never truncate the journal.

1. Locate the exact 16-digit hexadecimal run ID in the report or private directory. Use the same user, machine, PID namespace, original plan and overrides. Wait for any live supervisor or helper to finish. Run `cargo run --locked -- cluster plans/smoke.toml --pg-bindir /usr/lib/postgresql/18/bin --recover "$RUN_ID" --json` or use the original Docker plan without the bindir flag. Recovery does not start a server or grant a lease. Repeating recovery after release is safe. Recovery leaves an existing final directory or regular file untouched. A new acquisition still requires a fresh output.
2. Require `cleanup = "released"` and absence of `work/`. For a live native instance the supervisor checks boot, PID start ticks, executable, private token, working directory and control-file identity before signaling through a pidfd. For Docker it checks daemon, owner and project labels, exact IDs, mounted volume identity and creation metadata. It stops and removes only those individual objects. Never stop a listener by port, signal by PID alone, prune or run project-wide cleanup.
3. An `identity_conflict` permanently blocks automatic recovery and new acquisitions in this scope. Check the original `reference`, validated `server` if present, conflicting observation, previous failures and released resources in the private snapshots. A missing object, a later match or an empty port cannot clear the conflict. Keep all interdependent objects and evidence intact. The host owner must independently account for both identities, including control files, start times, data and socket paths, exact processes or Docker objects and their attachments. Resolve each disputed owner explicitly. Only after documenting the disposition of every resource and proving the whole scope inactive may the owner archive it privately under a different name and allow a fresh scope. There is no force option. Apply the same manual procedure to `unverified_history` when an older journal recorded cluster removal after an ambiguous identity failure during slot inspection, even if a later record says released. For unavailable proof without a recorded conflict, restore access to the original evidence and retry the same recovery command.
4. On `ambiguous_scope`, examine every reported ancestor level. If two locations or runs are plausible, keep both intact. Compare the original plan digest, private owner tokens, device and inode identities and live resource records with the host owner. Restore a uniquely proven original location or independently reconcile and archive the inactive scopes before continuing. Never merge or edit journals, discard a witness to bypass a block, or select the newest candidate by timestamp.
5. For an active owner, incomplete log, missing marker, changed identity, renamed path or leftover resources, preserve the evidence and keep the affected scope blocked. Compare the recorded devices and inodes, process start and open sockets with procfs, or inspect the exact Docker IDs, volume creation metadata, labels and attachments on the recorded daemon. Have the host owner independently reconcile ambiguous objects and any outstanding helpers before restoring a known intact journal or archiving a fully verified inactive scope. Never edit a journal to force a release or delete data beneath a possibly live server.

## Result contract and verification

| Artifact | Minimum content |
|---|---|
| `plan.json`, `environment.json` | Experiment manifest with version, `experiment_id` for the campaign, distinct `run_id` per independent workload execution, schedule, backend, effective limits, clocks, hashes, host constraints and provenance. |
| `trials/<id>/upstream.json` | Original machine report after secret screening, plus raw digest. Mark any redaction. Include bounded, sanitized diagnostics separately. |
| `events.jsonl`, optional `metrics.prom` | Per-trial producer sequences, monotonic offsets, scope, source, value and unit. Within a run, `copy_attempt_id` identifies one table COPY attempt and scopes `partition_id` and `batch_id` to observed partitions and batches. `write_attempt_id` distinguishes individual write submissions or execution attempts, `transaction_id` and `commit_id` identify observed transactions and commit operations, and `event_id` identifies one event. These are conceptual roles. Include only applicable IDs, composing or generating them in the Lab as needed. Preserve stage boundaries, representation, outcomes, loss counts, dependencies and [links to shared operations](07-instrumentation.md). Keep any final native snapshot separate. Never put runtime IDs into metric labels. |
| `result.json` | `run_id`, schema, treatment, endpoints, units, byte domains, direct measurements, formula IDs for derived values, CPU/RSS scope, expected and actual row/digest checks, reader version, validity, omissions, errors and cleanup. Schema 1 uses tagged measurements with an explicit reason for unavailable observations. Zero and inapplicable values remain distinct. |
| `comparison.json`, `report.md` | Inputs and hashes, denominators, raw pairs, confidence intervals, effect direction, noise budget, exclusions, correctness, diagnostic completeness, signed observer effects, thresholds and warnings, caveats and replay instructions. |

Test the model with unknown fields, overflow, mixed units, missing clocks and interrupted writes. Test ownership with fake children, port collisions, wrong data directory, symlinks, cancelled builds, blocked pipes and orphan cleanup. Run the finite [smoke matrix](09-feasibility-experiments.md) before release measurements. Inject missing rows, duplicates, reordered arrays and wrong types. Freeze report fixtures at supported SHAs and synthetic statistical examples. A/A, probe overhead and a historical paired experiment validate different properties.

## Decisions for later versions

Fix **now** the subprocess boundary, immutable provenance, explicit endpoint and unit semantics, owned cleanup, per-sink correctness, correlated batch timelines and failure exclusion. Keep transport, CLI wording, scheduling implementation, graphing and storage exports reversible. Leave room for multiple worker IDs, partitions, attempts, LSN ranges, transactions and sink acknowledgments in diagnostic records. For CDC add a controlled writer and verified durable watermark. For recovery add persistent state and replay validation. Extend existing causal edges to wider concurrency. Never sum overlapping intervals as elapsed time. Treat external sinks as separate correctness and resource contracts. These extensions follow [the existing state and destination boundaries](02-etl-architecture.md) and do not belong in the first runner.
