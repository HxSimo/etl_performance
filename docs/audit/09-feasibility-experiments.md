# 09 · Feasibility experiments

[Audit index](00-executive-summary.md) · VERIFIED_EXPERIMENTALLY on [this guest and revision](01-environment.md). The tables preserve the observations. The command appendix contains the complete throwaway probes.

## What passed

| Test | Input and expected result | Observed outcome | Status and limits |
|---|---|---|---|
| A · Build and entry | Locked default and DuckLake-enabled debug builds, inspect CLI, reject missing OIDs | Default 188.31 s, 1,139,948 KiB peak. DuckLake 919.63 s, 3,852,300 KiB peak including build lock wait. Help exited 0 and listed DuckLake even without its feature. No table IDs exited 1 before connection. | PASS with installed stable 1.100.1. CLI visibility alone cannot validate a feature. No test of 1.95.0 or optimized LTO. |
| B · Decode | Two passes of 1,000 COPY text bodies per scalar, 8, 32, 128. Assert every decoded cell and rendered row-size count and sum. | Eight processes exited 0. Counts 1,000, sums 7,786 / 37,121 / 131,704 / 521,154 bytes in order on both passes. | PASS. Synthetic input through [`crates/etl/src/benchmarking.rs:30-58`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/benchmarking.rs#L30-L58). The probe calls the metric helper explicitly. No socket or persistence. |
| C · Isolation and SQL | New PG 18.7 server per invocation, logical WAL, BIGINT key 1…1,000 and eight INT4 values from id to id+7. Check directory, version, WAL, source count, key sum, element count and publication. | Loopback + private socket, 1,000 rows, 500,500 key sum, 8,000 elements, relation 16385 on fresh clusters. No writes to fixture after publication. | PASS. Port released before launch. A race must fail startup and identity checks. Source and catalog share CPU/storage. |
| D · Real COPY | Null twice on default build. DuckLake, Null, Null, DuckLake on one identical DuckLake-enabled executable. Fresh PG, catalog and directory every time. Expect 1,000 copied, zero residual slots and successful stop. | All six exited 0. Each had one nonempty table batch, 1,000 rows, 176,000 estimated bytes, workers and copy limit 1. All DuckLake reports had seven catalog snapshots, one file, 457 file bytes. | PASS. Null observes dispatch only. The first default trials overlapped compilation. |
| E · Independent validation | After each DuckLake child exits, attach read-only in a fresh process, select by key and compare to recomputed values. | All five DuckLake runs including diagnostics passed 1,000 keys and 8,000 ordered elements with no trailing row. | PASS for this content. Same engine build, different connection and process, no ETL decoding or statistics used. String comparison of a list cannot certify the physical type. |
| F · Native capture | One extra run per sink with a thin executable around the upstream entry. Expect a final in-process recorder snapshot. | Two successes, copy counters, dispatch statuses and singleton timings below. | PASS. Includes another link step and final rendering. No continuous sampling or matched overhead estimate. |
| G · Synchronization | Three runs with a one-table observer in the disposable source export. Register before pipeline startup, allow up to 30 s after COPY for completion, inspect store. | Three notifications with `Some(SyncDone)`. One trace resolves a long delay before catch-up. | PASS. Different lifetime and binary. Neither Ready nor crash recovery was tested. |
| H · Accounting and cleanup | Time child, read slots after exit and stop owned server every time. | Eleven successful real runs, zero remaining slots at each check, eleven stopped servers. | PASS. Process accounting excludes server and independent reader. No PMU or heap attribution. |

## Direct observations

Each row identifies its private directory. “Both” means the unmodified DuckLake-enabled binary, SHA-256 `19fed8d1dcd183942ccffbcc960ed07565a4926ed34b6b23002e046d25d900d4`. Export rows used separately linked wrappers. Handoff rows used a patched debug binary. The first six numbers are JSON `destination_init_ms`, `pipeline_start_ms`, `copy_wait_ms`, `copy_cpu_ms`, `shutdown_ms` and `total_ms`. The last four are GNU time around `timeout` including child launch, logging, export where enabled and teardown. Peak is the reported maximum across the timed command and descendants. See [field boundaries](08-benchmark-methodology.md).

| Run | Build | Init ms | Start ms | Wait ms | CPU ms | Stop ms | Total ms | User s | Sys s | Wall s | Max KiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| null.1r2g3e9D | default | 0 | 241 | 489 | 560 | 2 | 1069 | 0.50 | 0.26 | 01.10 | 26492 |
| null.gquwjRD6 | default | 0 | 286 | 484 | 554 | 3 | 1086 | 0.52 | 0.25 | 01.15 | 26436 |
| null.FnoUVSvx | default + export | 0 | 259 | 355 | 547 | 9 | 913 | 0.63 | 0.13 | 00.94 | 27004 |
| ducklake.PXX94bxt | both | 1337 | 211 | 923 | 1089 | 3 | 2788 | 2.79 | 0.87 | 02.85 | 186040 |
| null.3TXTSlxt | both | 0 | 170 | 312 | 463 | 4 | 689 | 0.62 | 0.00 | 00.70 | 45324 |
| null.c0XIHrdB | both | 0 | 200 | 388 | 511 | 2 | 847 | 0.65 | 0.07 | 00.87 | 45248 |
| ducklake.jKcfwqUp | both | 1319 | 188 | 963 | 1085 | 2 | 2786 | 2.71 | 0.80 | 02.84 | 187452 |
| ducklake.jOMJ9RFy | both + export | 1299 | 207 | 950 | 1079 | 4 | 2790 | 2.75 | 0.82 | 02.85 | 187592 |
| null.NHgaPP0O | handoff | 0 | 196 | 411 | 551 | 11 | 1057 | 0.60 | 0.13 | 01.08 | 46492 |
| ducklake.pWpKvlQE | handoff | 1330 | 216 | 936 | 1084 | 9 | 18130 | 2.94 | 0.78 | 18.18 | 187364 |
| ducklake.Pj6PNqGu | handoff + trace | 1284 | 197 | 952 | 1022 | 13 | 14888 | 2.81 | 0.87 | 14.94 | 185092 |

**F · Final Prometheus render.** The two exports used different feature sets. Use the values to check boundary semantics only. For each duration below, `_count` was 1 and the number is `_sum` in seconds. See [definitions and emitters](06-telemetry.md).

| Series | null.FnoUVSvx | ducklake.jOMJ9RFy |
|---|---:|---:|
| `etl_table_copy_duration_seconds` | 0.113323529 | 0.592025205 |
| `etl_table_copy_partition_duration_seconds` | 0.012122797 | 0.504688703 |
| `etl_destination_batch_write_duration_seconds` (table_sync, copy) | 0.000021061 durable | 0.493536553 accepted |
| `etl_ducklake_batch_commit_duration_seconds` (copy, insert) | N/A | 0.061118475 |
| Same series (copy_complete, mutation) | N/A | 0.029017013 |

Both recorded `etl_table_copy_rows_total` = 1,000, one effective partition, 12 partition blocks and `etl_row_size_bytes_count` = 1,000. Row-size sum, `etl_bytes_received_total` and `etl_bytes_processed_total` for copy each equaled 37,121. The JSON estimate was 176,000. DuckLake showed `etl_ducklake_upsert_rows_sum` = 1,000 for copy/arrow_record_batch. Its 11 blocking operations summed to 0.931741549 s, exceeding the native table timer. Their scopes differ. The copy WAL lag gauge ended at −1, an unavailable reading. Final render loses ordering and transients.

**G · Time past the stock endpoint.** The additional waits after copy CPU sampling were 207.571338 ms (Null), 15.340896689 s (DuckLake), and 12.153975637 s (DuckLake with trace). In the traced run on December 18, UTC, the two commit logs appeared at 00:43:09.988238 and 00:43:10.052878, table completion at 00:43:10.078457, SyncWait → Catchup at 00:43:22.225429, and target reached at 00:43:22.232297. The target was `0/20F37F8`. The first gap after table completion was about 12.147 s, the second about 6.9 ms. These are differences between log timestamps. See [`crates/etl/src/replication/apply/handoff.rs:285-325`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/apply/handoff.rs#L285-L325) and [`crates/etl/src/replication/apply/mod.rs:3640-3684`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/replication/apply/mod.rs#L3640-L3684). INFERRED — a quiet Apply iteration may be waiting for another signal as described in [03](03-initial-copy.md). Log select-branch wakeups and target assignment in separate diagnostics. The reason remains UNKNOWN. No speedup, typical latency, bandwidth or regression follows from these runs.

## Reproduction appendix

Use Bash in an isolated Linux environment with permission for downloads, loopback and temporary server. Start in the Lab. Keep one shell, save the named snippets under `$root`, run in order and wait for each build. Sequential reproduction avoids the original overlapping builds. The debug output layout and hashes below are the ones used here. If they differ, resolve the exact matching artifacts from Cargo build messages for that feature set and compiler, including proc-macro paths. Never mix Tokio instances or guess by version. Directory changes are consolidated below.

### A · Source and default build

```bash
set -eo pipefail
sha=2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f
root=$(mktemp -d /tmp/etl-phase0.XXXXXXXX)
mkdir "$root/src"
git -C ../etl archive "$sha" | tar -xf - -C "$root/src"
cd "$root"
export CARGO_HOME=$PWD/cargo CARGO_TARGET_DIR=$PWD/out RUSTUP_TOOLCHAIN=stable
cd src
cargo metadata --locked --no-deps --format-version 1 > ../metadata
/usr/bin/time -v cargo build --locked -j 3 -p etl-benchmarks --bin table_copy > ../retry.log 2>&1
../out/debug/table_copy run --help
../out/debug/table_copy run --destination null --max-table-sync-workers 1 --max-copy-connections-per-table 1 || test "$?" -eq 1
cd "$root"
```

### B · Offline probe, save as `probe.rs`

```rust
use etl::{benchmarking::{parse_copy_rows, record_copy_rows_received},
    data::{Cell, ArrayCell}, schema::{ColumnSchema, Type}};
fn main() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let _guard = rt.enter();
    let h = etl_telemetry::metrics::init_metrics_handle().unwrap();
    let n: i32 = std::env::args().nth(1).unwrap().parse().unwrap();
    let schema = [
        ColumnSchema::new("id".into(), Type::INT8, -1, 1, false).with_primary_key(1),
        ColumnSchema::new("payload".into(),
            if n == 0 { Type::INT4 } else { Type::INT4_ARRAY }, -1, 2, false)];
    let rows: Vec<_> = (1..=1000).map(|i: i32| {
        let v = if n == 0 { i.to_string() } else {
            let a = (0..n).map(|j| (i+j).to_string()).collect::<Vec<_>>();
            format!("{{{}}}", a.join(","))
        };
        format!("{i}\t{v}\n")
    }).collect();
    let mut out = vec![];
    parse_copy_rows(rows.iter().map(|r| r.as_bytes()), &schema, &mut out).unwrap();
    assert_eq!(out.len(), 1000);
    for (k, r) in out.iter().enumerate() {
        let i = k as i32 + 1;
        let v = if n == 0 { Cell::I32(i) } else {
            Cell::Array(ArrayCell::I32((i..i+n).map(Some).collect()))
        };
        assert_eq!(r.values(), &[Cell::I64(i.into()), v]);
    }
    let sizes: Vec<_> = rows.iter().map(|r| r.len() as u64).collect();
    record_copy_rows_received(&sizes);
    let s = h.render();
    for (stat, val) in [("count", 1000), ("sum", sizes.iter().sum())] {
        let line = format!("etl_row_size_bytes_{stat}{{event_type=\"copy\"}} {val}");
        assert!(s.lines().any(|l| l == line), "{s}");
        println!("{line}");
    }
}
```

```bash
rustc --edition 2024 probe.rs $(find out/debug/build -name 'lib*.*' -printf '-Ldependency=%h\n' | sort -u) --extern etl=$(find out/debug/build -name 'libetl-*.rlib' | head -1) --extern etl_telemetry=$(find out/debug/build -name 'libetl_telemetry-*.rlib' | head -1) --extern tokio=$(find out/debug/build -name 'libtokio-1b6bc6232c7ee0c5.rlib' | head -1) -o probe
for pass in 1 2; do
  for n in 0 8 32 128; do
    echo "$pass $n"
    /usr/bin/time -f 'wall=%e user=%U sys=%S rss_KiB=%M exit=%x' ./probe "$n"
  done
done
```

The default link resolved `libetl-8375adc05d8113c0.rlib` and `libetl_telemetry-126865fff1c9a4ac.rlib`. An earlier link search omitted dynamic libraries. Selecting an unrelated Tokio artifact then caused a runtime context panic. The corrected probe above linked the runtime used by telemetry and ran both passes.

### C · Isolated binaries

Temporary PostgreSQL under `/tmp` was explicitly authorized. Extract only in this private directory. No package manager installation. The signed Noble PGDG index from 15 December 2026 verified with fingerprint `B97B0AFCAA1A47F044F244A07FCC7D46ACCC4CF8`. The index is mutable. Check the current signature and hashes before extraction or use an authenticated snapshot with the recorded digests. Original `Packages.gz` SHA-256 was `a06059579e667b37d84f32e08a1185655c3a345aa967032dd0225f55e171bdab`. liburing2 was required by the server, checked against local Ubuntu package metadata.

```bash
base=https://apt.postgresql.org/pub/repos/apt/dists/noble-pgdg
curl -fsSLo InRelease "$base/InRelease"
curl -fsSLo key.asc https://www.postgresql.org/media/keys/ACCC4CF8.asc
curl -fsSLo Packages.gz "$base/main/binary-amd64/Packages.gz"
gpg --batch --dearmor -o key.gpg key.asc
gpgv --keyring "$PWD/key.gpg" InRelease
sha256sum Packages.gz
grep 'main/binary-amd64/Packages.gz$' InRelease
for pkg in postgresql-18 postgresql-client-18 libpq5; do
  file=${pkg}_18.7-1.pgdg24.04+2_amd64.deb
  curl -fsSLo "$file" "https://apt.postgresql.org/pub/repos/apt/pool/main/p/postgresql-18/$file" || exit 1
done
gzip -dc Packages.gz | awk '/^Package: / {p=$2} /^Version: / {v=$2} /^SHA256: /&&v=="18.7-1.pgdg24.04+2"&&p~/^(postgresql-18|libpq5|postgresql-client-18)$/ {print p,v,$2}'
apt-cache show liburing2
curl -fsSLo uring.deb https://archive.ubuntu.com/ubuntu/pool/main/libu/liburing/liburing2_2.5-1build1_amd64.deb
sha256sum *.deb
```

After comparing the authenticated hashes, reproduce the checks with the following expected values.

```bash
sha256sum -c <<'HASHES'
c982d16d81c3dacba5b85797af37c5e6b34a73e20ddbbf41a61098276db53a3d  libpq5_18.7-1.pgdg24.04+2_amd64.deb
902e12bad8a7527199712b9f502b5ce14054289a8e138d1df9e85e86cecdaf1e  postgresql-18_18.7-1.pgdg24.04+2_amd64.deb
2c102e1d6ab4ae0abf5bb1e55240feb2a2b7d81a2d0f78b29614611d88ed746e  postgresql-client-18_18.7-1.pgdg24.04+2_amd64.deb
c2aef62accee92a06263c3ad4ef46132c13e409b54296c44792a20491830a7b0  uring.deb
HASHES
for f in *.deb; do dpkg-deb -x "$f" pg; done
```

### C–H · Save as `smoke.sh`

Local SCRAM secret per cluster. The private socket allows local trust inside the owned directory. Temporary argv, time output and logs may contain credentials. Use only a private test host and discard sensitive files. This is a feasibility script for two literal sink names. The SQL, flags and timing boundary are shared by all real trials.

```bash
#!/usr/bin/env bash
set -euo pipefail
umask 077
root=$PWD
export PATH="$root/pg/usr/lib/postgresql/18/bin:$PATH"
export LD_LIBRARY_PATH="$root/pg/usr/lib/x86_64-linux-gnu"
export ETL_DUCKDB_EXTENSION_ROOT="$root/extensions"
export HOME="$root" PGHOST=127.0.0.1 PGUSER=postgres PGDATABASE=postgres
export PGPASSWORD=$(openssl rand -hex 16)
PGPORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
export PGPORT
run=$(mktemp -d "$root/$1.XXXXXXXX")
echo "$run $PGPORT"
cd "$run"
printf '%s\n' "$PGPASSWORD" > pw
initdb -D db -U postgres --pwfile=pw --auth-host=scram-sha-256 --auth-local=trust --no-locale -E UTF8 > init.log
trap 'if pg_ctl -D db status >/dev/null; then pg_ctl -D db -m fast -w stop; fi' EXIT
pg_ctl -D db -l pg.log -o "-h 127.0.0.1 -p $PGPORT -k $run -c wal_level=logical -c jit=off" -w start
sql=(psql -XAt -v ON_ERROR_STOP=1)
test "$("${sql[@]}" -c 'show data_directory')" = "$run/db"
"${sql[@]}" -c 'show server_version' -c 'show wal_level'
createdb bench
export PGDATABASE=bench
"${sql[@]}" <<'SQL'
create table public.fixture(id bigint primary key, payload int4[] not null);
insert into fixture select i, array(select i+j from generate_series(0,7) j order by j)
from generate_series(1,1000) i;
analyze fixture;
create publication bench_pub for table fixture;
select count(*),sum(id),sum(cardinality(payload)) from fixture;
SQL
oid=$("${sql[@]}" -c "select 'public.fixture'::regclass::oid")
extra=()
if [[ "$1" == ducklake ]]; then
  createdb catalog
  mkdir lake
  url="postgresql://postgres:$PGPASSWORD@127.0.0.1:$PGPORT/catalog?sslmode=disable"
  extra=(--ducklake-catalog-url "$url" --ducklake-data-path "file://$run/lake/" --ducklake-pool-size 1)
fi
/usr/bin/time -v -o timing timeout -k 10 120 "$root/out/debug/table_copy" run \
 --host 127.0.0.1 --port "$PGPORT" --database bench --username postgres --password "$PGPASSWORD" \
 --publication-name bench_pub --table-ids "$oid" --expected-row-count 1000 \
 --max-table-sync-workers 1 --max-copy-connections-per-table 1 --destination "$1" \
 --report-path report.json "${extra[@]}" > copy.log 2>&1
cat report.json
grep -E 'User time|System time|Elapsed|Maximum resident|Exit status' timing
"${sql[@]}" -c 'select count(*) from pg_replication_slots'
if [[ "$1" == ducklake ]]; then
  "$root/readback"
fi
```

### D and F · Default runs and metrics

Save `wrapper.rs`. The entry and metrics handle are public [`crates/etl-benchmarks/src/table_copy.rs:165-184`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-benchmarks/src/table_copy.rs#L165-L184) [`crates/etl-telemetry/src/metrics.rs:69-96`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-telemetry/src/metrics.rs#L69-L96). Rendering at the end uses the process recorder already initialized in the benchmark.

```rust
etl_benchmarks::replicator_allocator!();
#[tokio::main]
async fn main() {
    etl_benchmarks::table_copy::main().await.unwrap();
    let h = etl_telemetry::metrics::init_metrics_handle().unwrap();
    std::fs::write("metrics.txt", h.render()).unwrap();
}
```

```bash
bash smoke.sh null && bash smoke.sh null
rustc --edition 2024 wrapper.rs $(find out/debug/build -name 'lib*.*' -printf '-Ldependency=%h\n' | sort -u) --extern tokio=$(find out/debug/build -name 'libtokio-1b6bc6232c7ee0c5.rlib') --extern tikv_jemallocator=$(find out/debug/build -name 'libtikv_jemallocator-*.rlib' | head -1) --extern etl_telemetry=$(find out/debug/build -name 'libetl_telemetry-126865fff1c9a4ac.rlib') --extern etl_benchmarks=$(find out/debug/build -name 'libetl_benchmarks-9752618d7d1f9f24.rlib') -o wrapper
sed 's@out/debug/table_copy@wrapper@' smoke.sh > native.sh
bash native.sh null
```

### A and E · DuckLake build and independent reader

```bash
cd src
/usr/bin/time -v timeout 1200 cargo build --locked -j 3 -p etl-benchmarks --features ducklake --bin table_copy > ../duck-retry.log 2>&1
cd "$root"
mkdir -p tmp
TMPDIR="$PWD/tmp" bash src/scripts/bin/vendor-duckdb-extensions.sh --platform linux_amd64 --output-root "$PWD/extensions"
cat extensions/2.0.1/manifest.txt
```

The manifest recorded these linux_amd64 SHA-256 values for the uncompressed extensions.

| Extension | Digest |
|---|---|
| ducklake | `7a406c72e7783a1b862f7536b5553df978453bd5e2215274e0044ffcc2ca988d` |
| httpfs | `b66f800b84197768a9cc4d65c293d824c94f37f04b3d640c970d2e79aad8f7b0` |
| postgres_scanner | `fc02378900c0a1bafcc6c4d4cf4ab59f0b7dcbe4c87022792dc8cde97a5256bf` |
| icu | `8cbc52e96677837aa91d014e4a5dd8de216ca374a3ac41c88c044b800ee6adf3` |

Save `readback.rs` in the temporary root. The child has exited before this process runs. Querying the catalog verifies the visible snapshot, including the absence of duplicate or missing keys.

```rust
use std::env;
fn main() {
    let c = duckdb::Connection::open_in_memory().unwrap();
    let ext = env::var("ETL_DUCKDB_EXTENSION_ROOT").unwrap();
    for x in ["ducklake", "icu", "postgres_scanner"] {
        c.execute_batch(&format!("LOAD '{ext}/2.0.1/linux_amd64/{x}.duckdb_extension'")).unwrap();
    }
    let port = env::var("PGPORT").unwrap();
    let password = env::var("PGPASSWORD").unwrap();
    let dir = env::current_dir().unwrap();
    let sql = format!("ATTACH 'ducklake:postgres:host=127.0.0.1 port={port} dbname=catalog user=postgres password={password} sslmode=disable' AS verify (DATA_PATH 'file://{}/lake/', READ_ONLY, AUTOMATIC_MIGRATION false)",dir.display());
    assert!(c.execute_batch(&sql).is_ok(), "catalog attach failed");
    let mut statement = c.prepare("select id, payload::varchar from verify.public.fixture order by id").unwrap();
    let mut rows = statement.query([]).unwrap();
    for i in 1..=1000i64 {
        let row = rows.next().unwrap().unwrap();
        assert_eq!(row.get::<_,i64>(0).unwrap(), i);
        assert_eq!(row.get::<_,String>(1).unwrap(), format!("{:?}", (i..i+8).collect::<Vec<_>>()));
    }
    assert!(rows.next().unwrap().is_none());
    println!("1000 keys and 8000 ordered elements verified");
}
```

### D–F · Same binary comparison of mechanics, then metrics

```bash
rustc --edition 2024 readback.rs $(find out/debug/build -name 'lib*.*' -printf '-Ldependency=%h\n' | sort -u) --extern duckdb=$(find out/debug/build -name 'libduckdb-*.rlib' | head -1) -o readback
for sink in ducklake null null ducklake; do bash smoke.sh "$sink" || exit 1; done
rustc --edition 2024 wrapper.rs $(find out/debug/build -name 'lib*.*' -printf '-Ldependency=%h\n' | sort -u) --extern tokio=$(find out/debug/build -name 'libtokio-1b6bc6232c7ee0c5.rlib') --extern tikv_jemallocator=$(find out/debug/build -name 'libtikv_jemallocator-*.rlib' | head -1) --extern etl_telemetry=$(find out/debug/build -name 'libetl_telemetry-c9ee6d3e8e7fdada.rlib') --extern etl_benchmarks=$(find out/debug/build -name 'libetl_benchmarks-39f5be4ead64dbe4.rlib') -o duckwrapper
sed 's@out/debug/table_copy@duckwrapper@' smoke.sh > ducknative.sh
bash ducknative.sh ducklake
```

### G · Extended observation in the private export only

The stock runner starts shutdown after the copy wait [`crates/etl-benchmarks/src/table_copy.rs:207-242`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl-benchmarks/src/table_copy.rs#L207-L242). Use the store's separate completion condition [`crates/etl/src/test_utils/store/test_store.rs:140-169`](https://github.com/supabase/etl/blob/2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f/crates/etl/src/test_utils/store/test_store.rs#L140-L169). This single-table diagnostic prints the observed result. A timeout is a failed observation even if the driver exits successfully. Check the actual message. Modified source SHA-256 `3a51bb720db05b3f0922b707f8f63dea20e82b182141b6ec1c025486454a336e`, executable `aab764a996d51e7d95357e64143024d295e79010c2d38b4b46d9f4ca602ebe1f`.

```bash
cd "$root/src"
cp ../out/debug/table_copy ../stock
python3 - <<'PY'
from pathlib import Path
p=Path("crates/etl-benchmarks/src/table_copy.rs")
s=p.read_text()
a="        let mut pipeline = Pipeline::new"
b="        let shutdown_started = Instant::now();"
assert s.count(a)==s.count(b)==1
p.write_text(s.replace(a,'''        let id = TableId::new(args.table_ids[0]);
        let complete = store.notify_on_table_sync_complete(id).await;
        let observed = store.clone();
''' + a).replace(b,'''        if copy_result.is_ok() {
            let since = Instant::now();
            let done = tokio::time::timeout(Duration::from_secs(30),
                complete.inner().notified()).await.is_ok();
            let elapsed = since.elapsed();
            let states = observed.table_states().await;
            eprintln!("HANDOFF done={done} wait={elapsed:?} state={:?}",
                states.get(&id).map(|s| s.as_type()));
        }
''' + b))
PY
cargo build --offline --locked -j 3 -p etl-benchmarks --features ducklake --bin table_copy
cd "$root"
for sink in null ducklake; do bash smoke.sh "$sink" || exit 1; done
RUST_LOG='warn,etl::replication=info,etl_destinations::ducklake::batches=trace' bash smoke.sh ducklake
grep -H 'HANDOFF' {ducklake,null}.*/copy.log
```

### H · Failure log and cleanup

- Sandbox DNS blocked the initial SQLx and registry (adler2) fetches, PGDG and extension downloads. Network-enabled retries passed. The index `Packages.xz` returned 404, `Packages.gz` worked. Initial restricted socket allocation failed before a usable PG server existed. Set port discovery to fail fast, then ran with loopback access. The failed init attempt left no live cluster. No external database was used.
- Docker/Compose and heaptrack were absent. The hardware counter probe failed as recorded in [01](01-environment.md). No 100,000-row runs, historical A/B, load generator, failover or CI suite in this phase.
- Each invocation used a stop trap. Checked SQL slot counts while the server was live, terminal server shutdown messages and absence of postmaster PID files. Before removing the private root check ownership, stop remaining owned servers if necessary, verify no users of its paths and retain only sanitized numeric observations. Reproduction cleanup guard for a fresh root created as above follows.

```bash
cd /tmp
python3 - "$root" <<'PY'
from pathlib import Path
import os, re, shutil, sys
p = Path(sys.argv[1])
if (p.resolve() != p or p.parent != Path('/tmp') or
    not re.fullmatch(r'etl-phase0\.[A-Za-z0-9]{8}', p.name) or
    p.stat().st_uid != os.getuid() or any(p.rglob('postmaster.pid'))):
    raise SystemExit('unexpected root or server still present')
shutil.rmtree(p)
assert not p.exists()
PY
```

The original ETL snapshot can be checked with these commands, from the Lab. The pre-run SHA was `2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f`. Status digest `ee0ef3d9a80c2fe1b8e0a299a844c0994bca71d0966130f20f6236c29ef8fbdf`. Prior artifact content digest `069d46a8f8ac6d794efa60b29781ba6c0353e7f87ca014d1d6993e30b9e6ba9f`.

```bash
cd ../etl
export GIT_OPTIONAL_LOCKS=0
git rev-parse HEAD
git diff --exit-code
git diff --cached --exit-code
git status --porcelain=v1 -uall | sha256sum
find ETL_PERFORMANCE_ARTIFACTS ETL_PERFORMANCE_REPORT.md -type f -print0 | sort -z | xargs -0 sha256sum | sha256sum
```

**Final check · VERIFIED_EXPERIMENTALLY.** The ETL branch, commit and both digests matched their pre-run values. Staged and unstaged tracked diffs were empty. All eleven PG logs ended in a clean shutdown. No owned postmaster PID files, sockets or running executables using the private root remained. Checked the recorded run fields, rendered metric values, artifact hashes and embedded probes against their temporary originals. Checked that no throwaway password appeared in the audit. Deleted the owned `/tmp/etl-phase0.PcCsAxSs` directory and verified its absence, including the temporary PostgreSQL distribution, clusters, lake, extension set, build outputs, scripts, credentials and logs. Only the sanitized observations and reproduction material in this audit remain.
