# 02 · ETL architecture at 2f8ea8a4

[Audit index](00-executive-summary.md) · VERIFIED_FROM_SOURCE unless marked. Numbered links target the immutable tree. Diagrams show successful control flow and selected failure branches. [03](03-initial-copy.md) follows the COPY implementation and [06](06-telemetry.md) maps measurement sites.

## 1. System boundary

```mermaid
flowchart LR
  CLI["table_copy + TestStore"] --> P["Pipeline"]
  Service["replicator + PostgresStore"] --> P
  P --> A["Apply worker"]
  A --> T["Table sync worker per active table"]
  PG["PostgreSQL"] -->|pgoutput| A
  PG -->|snapshot and catch-up WAL| T
  T --> C["Child COPY tasks"]
  PG -->|text COPY| C
  C -->|rows| D["Shared destination"]
  A -->|events| D
  T -->|catch-up events| D
  D --> N["Null in benchmark"]
  D --> DB["DuckDB in process"]
  DB --> Cat["Postgres catalog"]
  DB --> F["Local Parquet"]
  A <--> S["Store"]
  T <--> S
  D <--> S
```

The drivers instantiate different generic pipelines. Data and destination handles stay inside the process. The source, durable metadata database and catalog can incur independent server work. Benchmark options and branches are in [`crates/etl-benchmarks/src/common.rs:559-568`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-benchmarks/src/common.rs#L559-L568) [`crates/etl-benchmarks/src/common.rs:649-683`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-benchmarks/src/common.rs#L649-L683). See [04](04-destinations.md) for DuckDB ownership.

## 2. Workspace edges

```mermaid
flowchart TD
  R[etl-replicator] --> E[etl]
  R --> D[etl-destinations]
  R --> M[etl-maintenance]
  R --> T[etl-telemetry]
  R --> C[etl-config]
  B[etl-benchmarks] --> E
  B --> C
  B --> T
  B -. features .-> D
  X[etl-examples] --> D
  X --> E
  D --> E
  D --> C
  D -. ducklake .-> M
  M --> E
  M --> C
  E --> G[etl-postgres]
  E --> C
  G --> C
  T --> C
  U[xtask] --> C
```

Normal in-workspace dependencies from `cargo metadata --locked --no-deps --format-version 1`. Dotted edges are optional. No dev edges or spawned commands. Member list [`Cargo.toml:1-21`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/Cargo.toml#L1-L21).

Direct dependency declarations for the drivers are [`crates/etl-replicator/Cargo.toml:33-37`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-replicator/Cargo.toml#L33-L37) [`crates/etl-benchmarks/Cargo.toml:58-61`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-benchmarks/Cargo.toml#L58-L61) [`crates/etl-examples/Cargo.toml:44-45`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-examples/Cargo.toml#L44-L45). The remaining edges come from [`crates/etl-destinations/Cargo.toml:110-112`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-destinations/Cargo.toml#L110-L112) [`crates/etl-maintenance/Cargo.toml:36-37`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-maintenance/Cargo.toml#L36-L37) [`crates/etl/Cargo.toml:27-28`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/Cargo.toml#L27-L28) [`crates/etl-postgres/Cargo.toml:30-32`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-postgres/Cargo.toml#L30-L32) [`crates/etl-telemetry/Cargo.toml:16-18`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-telemetry/Cargo.toml#L16-L18) [`crates/xtask/Cargo.toml:10-12`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/xtask/Cargo.toml#L10-L12). `etl-config` has no internal normal dependency.

| Owner and interfaces | Execution, instrumentation and useful observation point |
|---|---|
| `etl-config` · `Config`, `load_config<T>`, `PipelineConfig`, `BatchConfig` | Synchronous typed settings, validation and defaults. Files then environment overrides in service. Record effective values before start. [`crates/etl-config/src/load.rs:163-214`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-config/src/load.rs#L163-L214) [`crates/etl-config/src/shared/pipeline.rs:530-595`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-config/src/shared/pipeline.rs#L530-L595) |
| `etl-postgres` · schema, slots, source, SQLx store primitives | Stateless helpers and caller-owned connections. Observe SQL operations at the caller. Engine-specific replication orchestration lives in ETL. [`crates/etl-postgres/src/lib.rs:1-37`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-postgres/src/lib.rs#L1-L37) [`crates/etl-postgres/src/store/checkpoint.rs:45-80`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-postgres/src/store/checkpoint.rs#L45-L80) |
| `etl` · `Pipeline<S,D>`, data, events, store and destination contracts | Owns task lifetime, streams, private codecs, governor and handoff. `benchmarking` exposes narrow functions such as `parse_copy_rows`. Observe transitions and dispatch. [`crates/etl/src/lib.rs:88-129`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/lib.rs#L88-L129) [`crates/etl/src/benchmarking.rs:25-66`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/benchmarking.rs#L25-L66) [`crates/etl/src/pipeline.rs:125-152`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/pipeline.rs#L125-L152) |
| `etl-destinations` · feature-selected adapters implementing `Destination` | Clones share sink-specific state. Copy and CDC have separate methods and confirmation channels. Time each sink's completion and native phases. [`crates/etl/src/destination/base.rs:42-111`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/destination/base.rs#L42-L111) [`crates/etl-destinations/Cargo.toml:15-99`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-destinations/Cargo.toml#L15-L99) |
| `etl-maintenance` · `run_maintenance_once` and DuckLake coordination | Separate maintenance lifecycle including blocking native work. Record pauses and maintenance counters separately. [`crates/etl-maintenance/src/ducklake/runner.rs:1380-1448`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-maintenance/src/ducklake/runner.rs#L1380-L1448) [`crates/etl-maintenance/src/ducklake/runner.rs:1612-1650`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-maintenance/src/ducklake/runner.rs#L1612-L1650) |
| `etl-replicator` · `try_main`, `async_main`, `start_replicator_with_config` | Multi-thread Tokio host, service signals, health, metrics, error-reporting PostgresStore and destination dispatch. Its bootstrap and runtime cost differ from the benchmark. [`crates/etl-replicator/src/main.rs:75-165`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-replicator/src/main.rs#L75-L165) [`crates/etl-replicator/src/core.rs:90-166`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-replicator/src/core.rs#L90-L166) [`crates/etl-replicator/src/core/destinations.rs:16-104`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-replicator/src/core/destinations.rs#L16-L104) |
| `etl-telemetry` · tracing and `init_metrics[_handle]` | Process recorder, Tokio upkeep, optional HTTP render on blocking thread. Observe export cadence separately from events. [`crates/etl-telemetry/src/metrics.rs:68-160`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-telemetry/src/metrics.rs#L68-L160) [`crates/etl-telemetry/src/tracing.rs:1-70`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-telemetry/src/tracing.rs#L1-L70) |
| `etl-benchmarks` · `table_copy::run`, streaming, hot paths and profiles | Tokio binary, allocator macro, cloned counters and in-memory test store. Wrap JSON and resource use. [`crates/etl-benchmarks/src/bin/table_copy.rs:1-6`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-benchmarks/src/bin/table_copy.rs#L1-L6) [`crates/etl-benchmarks/src/lib.rs:1-9`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-benchmarks/src/lib.rs#L1-L9) [`crates/etl-benchmarks/src/table_copy.rs:166-254`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-benchmarks/src/table_copy.rs#L166-L254) |
| `etl-examples` · DuckLake `main` | Runnable builder and pipeline wiring on Tokio. Useful configuration reference. No timed report at this entry. [`crates/etl-examples/src/bin/ducklake.rs:105-138`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-examples/src/bin/ducklake.rs#L105-L138) |
| `xtask` · `Command` and `main` | Tokio command orchestration for setup, tests, builds and comparisons. Measure generated reports separately from setup. [`crates/xtask/src/main.rs:23-110`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/xtask/src/main.rs#L23-L110) [`.cargo/config.toml:1-6`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/.cargo/config.toml#L1-L6) |

## 3. Initialization

```mermaid
sequenceDiagram
  participant B as Benchmark
  participant P as Pipeline
  participant G as Source
  participant S as Store
  participant D as Destination
  participant A as Apply
  B->>G: Run source migrations
  B->>D: Construct and optionally settle
  B->>S: Register notifications
  B->>P: new then start
  P->>G: Validate, run configured migrations, connect
  P->>S: Load cache
  P->>G: Publication and table IDs
  P->>S: Reconcile membership
  P->>D: startup hook
  P->>P: Create pool, permits and monitors
  P->>A: Spawn
  par Return to driver
    P-->>B: start returns
  and Independent worker
    A->>G: Connect for Apply and resolve slot
    A->>A: Start ApplyLoop
  end
```

[`crates/etl/src/pipeline.rs:171-279`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/pipeline.rs#L171-L279) [`crates/etl/src/pipeline.rs:454-511`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/pipeline.rs#L454-L511) [`crates/etl/src/runtime/apply/worker.rs:298-360`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/runtime/apply/worker.rs#L298-L360). `BenchDestination` has no startup override so the default trait hook applies. Do not equate builder time with all lazy setup. [`crates/etl-benchmarks/src/common.rs:788-920`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-benchmarks/src/common.rs#L788-L920) [`crates/etl/src/destination/base.rs:65-82`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/destination/base.rs#L65-L82)

## 4. Initial COPY

```mermaid
sequenceDiagram
  participant A as Apply
  participant T as Table sync
  participant G as PostgreSQL
  participant C as Child
  participant D as Sink
  A->>T: Spawn through worker pool
  T->>T: Acquire sync permit
  T->>G: Lock and create slot using snapshot
  T->>G: Resolve schema and publication masks
  opt Nonempty copy plan
    T->>G: Export snapshot
    T->>C: Fork child and pass queue
    C->>G: Import snapshot
    loop CTID ranges
      G-->>C: Text COPY stream
      loop Batches
        C->>D: Owned rows and ID
        D-->>C: Accepted or Durable
      end
    end
    C->>G: Commit child
    C-->>T: Join with progress
  end
  T->>G: Commit parent
  opt Zero rows or any Accepted
    T->>D: Empty batch without ID
    D-->>T: Durable required
  end
  T->>T: FinishedCopy then SyncWait
  A->>T: Assign Catchup target
  T->>G: Stream from consistent point
  T-->>A: SyncDone with decoder
```

[`crates/etl/src/replication/table_sync/mod.rs:197-296`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/table_sync/mod.rs#L197-L296) [`crates/etl/src/replication/table_sync/mod.rs:322-427`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/table_sync/mod.rs#L322-L427) [`crates/etl/src/replication/table_sync/copy.rs:281-398`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/table_sync/copy.rs#L281-L398). The driver can shut down at FinishedCopy. The final handoff requires a continuing pipeline.

## 5. CDC and catch-up

```mermaid
flowchart LR
  W["CopyBoth pgoutput"] --> M["Decode messages"]
  M --> K["Keepalive"]
  M --> R["Row change"]
  M --> V["Relation and transaction handling"]
  V --> B
  R --> O{"Worker owns change?"}
  O -->|yes| E["Resolve decoder and build events"]
  O -->|no| Skip["Skip row"]
  E --> B["EventBatch"]
  B --> Q["Dispatch with commit frontier"]
  Q --> D["write_events"]
  D --> H{"Completion"}
  H -->|Accepted| U["Carry unresolved commits"]
  U -->|later write or barrier| D
  H -->|Durable| P["Advance safe progress and coordinate"]
  K --> F["Separate feedback task"]
  P --> F
  F --> W
```

`start_logical_replication` and `ReplicationMessageStream` split intake from feedback. [`crates/etl/src/postgres/client/raw.rs:837-879`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/postgres/client/raw.rs#L837-L879) [`crates/etl/src/postgres/stream/replication_message.rs:22-94`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/postgres/stream/replication_message.rs#L22-L94) [`crates/etl/src/postgres/stream/feedback.rs:137-224`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/postgres/stream/feedback.rs#L137-L224). `run_active_iteration` selects connection, shutdown, memory, deadlines, flush completion and WAL. `handle_commit_message` coordinates tables. `handle_row_change_message` checks ownership before decoding. [`crates/etl/src/replication/apply/mod.rs:1463-1549`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/apply/mod.rs#L1463-L1549) [`crates/etl/src/replication/apply/mod.rs:2625-2698`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/apply/mod.rs#L2625-L2698) [`crates/etl/src/replication/apply/mod.rs:3168-3200`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/apply/mod.rs#L3168-L3200). One outstanding result can overlap filling its successor. An already queued batch inhibits intake. A transaction may span batches. Observe complete commit boundaries and status, never acknowledge every received LSN as durable. [`crates/etl/src/replication/apply/mod.rs:865-905`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/apply/mod.rs#L865-L905) [`crates/etl/src/replication/apply/mod.rs:1003-1052`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/apply/mod.rs#L1003-L1052) [`crates/etl/src/replication/apply/mod.rs:1904-2056`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/apply/mod.rs#L1904-L2056) [`crates/etl/src/replication/apply/mod.rs:2156-2315`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/apply/mod.rs#L2156-L2315) [`crates/etl/src/replication/apply/mod.rs:3327-3383`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/apply/mod.rs#L3327-L3383)

## 6. Destination interaction

```mermaid
flowchart TD
  I["Rows or events + completion sender"] --> Dispatch["Destination method"]
  Dispatch -->|immediate error| Fail["Fail or retry per policy"]
  Dispatch -->|dispatch OK| Await["Observe separate result"]
  Await -->|error or sender lost| Fail
  Await -->|Accepted| Pending["Durability confirmation outstanding"]
  Await -->|Durable| Confirm["Covered work confirmed"]
  Pending -->|COPY finish or CDC durability request| Dispatch
```

Result may already be available when dispatch returns. `AsyncResult::send` timestamps it. [`crates/etl/src/destination/async_result.rs:181-253`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/destination/async_result.rs#L181-L253) [`crates/etl/src/destination/base.rs:119-181`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/destination/base.rs#L119-L181). ClickHouse fences table activity, BigQuery dispatches CDC to tasks, Snowflake has a durability policy for admitted events. Their queue and acknowledgment boundaries require per-sink interpretation. [`crates/etl-destinations/src/clickhouse/core.rs:2733-2804`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-destinations/src/clickhouse/core.rs#L2733-L2804) [`crates/etl-destinations/src/bigquery/core.rs:1698-1748`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-destinations/src/bigquery/core.rs#L1698-L1748) [`crates/etl-destinations/src/snowflake/core.rs:892-992`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-destinations/src/snowflake/core.rs#L892-L992) [`crates/etl-destinations/src/snowflake/core.rs:406-465`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-destinations/src/snowflake/core.rs#L406-L465)

## 7. State and recovery

```mermaid
stateDiagram-v2
  [*] --> Init
  Init --> DataSync
  DataSync --> FinishedCopy
  FinishedCopy --> SyncWait
  SyncWait --> Catchup
  Catchup --> SyncDone
  SyncDone --> Ready
  FinishedCopy --> DataSync: restart repeats copy
  DataSync --> DataSync: fresh attempt
  DataSync --> Errored: failure policy
  Errored --> Init: retry
```

`set_and_store` saves required transitions before publication. SyncWait and Catchup stay local. `has_completed_table_sync` accepts SyncDone and Ready. `is_syncing` still includes SyncDone. [`crates/etl/src/runtime/table_sync/worker.rs:148-168`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/runtime/table_sync/worker.rs#L148-L168) [`crates/etl/src/replication/state/lifecycle.rs:348-378`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/state/lifecycle.rs#L348-L378) [`crates/etl/src/runtime/table_sync/worker.rs:438-542`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/runtime/table_sync/worker.rs#L438-L542). The store separates schemas, destination metadata, table state and per-worker checkpoints. PostgresStore serializes cache access and transaction updates, whereas TestStore keeps history and notifications in memory. [`crates/etl/src/store/state/base.rs:19-108`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/store/state/base.rs#L19-L108) [`crates/etl/src/store/both/postgres.rs:235-351`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/store/both/postgres.rs#L235-L351) [`crates/etl/src/store/both/postgres.rs:441-554`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/store/both/postgres.rs#L441-L554) [`crates/etl/src/store/both/postgres.rs:584-620`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/store/both/postgres.rs#L584-L620) [`crates/etl/src/store/both/postgres.rs:666-726`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/store/both/postgres.rs#L666-L726) [`crates/etl/src/test_utils/store/test_store.rs:76-168`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/test_utils/store/test_store.rs#L76-L168). New and invalidated slots have explicit recovery checks, and temporary slots force resynchronization in the startup path. [`crates/etl/src/runtime/apply/worker.rs:407-480`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/runtime/apply/worker.rs#L407-L480) [`crates/etl/src/runtime/apply/worker.rs:562-635`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/runtime/apply/worker.rs#L562-L635). PROPOSED recovery tests need durable stores and restart-specific fixtures.

## 8. Worker communication and shutdown

```mermaid
flowchart TB
  P["Pipeline tasks"] -->|owns| A["Apply"]
  A <-->|pool lookup and state guard| T["Table sync"]
  T -->|Notify| A
  S["Semaphore"] -->|owned permit through catch-up| T
  T -->|TaskGroup| C["Copy workers"]
  C <-->|pop| Q["Shared mutex VecDeque"]
  M["Memory monitor and governor"] -->|pressure and byte targets| C
  M --> A
  Conn["Connection driver"] -->|watch| C
  D["Destination"] -->|one-shot results| C
  D -->|one-shot results| A
  P -->|cancellation and join| T
```

[`crates/etl/src/runtime/table_sync/pool.rs:68-188`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/runtime/table_sync/pool.rs#L68-L188) [`crates/etl/src/runtime/table_sync/worker.rs:168-271`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/runtime/table_sync/worker.rs#L168-L271) [`crates/etl/src/runtime/table_sync/worker.rs:606-712`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/runtime/table_sync/worker.rs#L606-L712) [`crates/etl/src/replication/table_sync/copy.rs:619-744`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/table_sync/copy.rs#L619-L744) [`crates/etl/src/runtime/memory_monitor.rs:290-356`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/runtime/memory_monitor.rs#L290-L356) [`crates/etl/src/runtime/batch_memory_governor.rs:143-225`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/runtime/batch_memory_governor.rs#L143-L225). These are migratable futures. A worker ID does not imply a dedicated OS thread. `wait` coordinates worker teardown before sink shutdown and monitor termination. Keep completion alive while cancelling and report shutdown latency separately. Worker errors can skip destination shutdown, so retain drop-based or explicit cleanup. [`crates/etl/src/destination/base.rs:56-68`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/destination/base.rs#L56-L68) [`crates/etl/src/pipeline.rs:301-438`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/pipeline.rs#L301-L438)
