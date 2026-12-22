//! Strict decoder for the audited table_copy report. Arbitrary child text
//! never enters a Lab artifact, including on malformed or partial writes.
use super::*;
use crate::{measurement::*, plan::Mode};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

pub(super) const PIPELINE: &str = "03dg2o5teb2eucxr9ggh3uie6";
const LIMIT: u64 = 64 * 1024;

pub(super) struct Reserved {
    path: PathBuf,
    file: fs::File,
}

impl Reserved {
    pub fn new(dir: &Path) -> io::Result<Self> {
        let path = dir.join("report.json");
        let file = fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        Ok(Self { path, file })
    }

    pub fn read(self, secret: &str) -> std::result::Result<Vec<u8>, Problem> {
        let m = self.file.metadata().map_err(|_| Problem::ReportIo)?;
        let p = self
            .path
            .symlink_metadata()
            .map_err(|_| Problem::MissingReport)?;
        if !p.is_file() || p.nlink() != 1 || (p.dev(), p.ino()) != (m.dev(), m.ino()) {
            return Err(Problem::Substitution);
        }
        if m.len() == 0 {
            return Err(Problem::EmptyReport);
        }
        if m.len() > LIMIT {
            return Err(Problem::ReportQuota);
        }
        let mut bytes = Vec::new();
        self.file
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Problem::ReportIo)?;
        if bytes.len() as u64 != m.len() || !bytes.ends_with(b"\n") {
            return Err(Problem::IncompleteReport);
        }
        if bytes.windows(secret.len()).any(|w| w == secret.as_bytes()) {
            return Err(Problem::SensitiveReport);
        }
        Ok(bytes)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stats {
    table_rows: u64,
    table_row_bytes: u64,
    table_row_batches: u64,
    cdc_data_events: u64,
    cdc_data_event_bytes: u64,
    inserts: u64,
    updates: u64,
    deletes: u64,
    truncates: u64,
    relations: u64,
    transaction_events: u64,
    total_events: u64,
    total_event_bytes: u64,
    event_batches: u64,
    max_event_batch_size: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Native {
    benchmark: String,
    destination: String,
    pipeline_id: String,
    publication_name: String,
    table_ids: Vec<u32>,
    expected_row_count: u64,
    copied_rows: u64,
    estimated_copied_bytes: u64,
    estimated_copied_mib: f64,
    table_count: u64,
    destination_init_ms: u64,
    destination_settle_ms: u64,
    pipeline_start_ms: u64,
    copy_wait_ms: u64,
    shutdown_ms: u64,
    total_ms: u64,
    rows_per_second: f64,
    estimated_mib_per_second: f64,
    #[serde(default, deserialize_with = "present")]
    copy_cpu_ms: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    copy_cpu_micros_per_row: Option<f64>,
    max_table_sync_workers: u16,
    max_copy_connections_per_table: u16,
    batch_max_fill_ms: u64,
    memory_budget_ratio: f64,
    memory_backpressure_enabled: bool,
    #[serde(rename = "ducklake_copy_buffer")]
    _buffer: (),
    #[serde(rename = "ducklake_snapshot_count")]
    _snapshots: (),
    #[serde(rename = "ducklake_compaction")]
    _compaction: (),
    #[serde(rename = "ducklake_files")]
    _files: (),
    destination_stats: Stats,
}

fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

// Only numeric observations from a rejected report may survive. In
// particular never echo a substituted string, path or unknown extension.
#[derive(Serialize)]
pub(super) struct Counts {
    expected_row_count: u64,
    copied_rows: u64,
    table_rows: u64,
    table_row_batches: u64,
}
impl Counts {
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let r: Native = serde_json::from_slice(bytes).ok()?;
        Some(Self {
            expected_row_count: r.expected_row_count,
            copied_rows: r.copied_rows,
            table_rows: r.destination_stats.table_rows,
            table_row_batches: r.destination_stats.table_row_batches,
        })
    }
}

#[derive(Serialize)]
pub(in crate::cluster) struct Metrics {
    pub measurements: Measurements,
    pub total_ns: u64,
    pub native_rows_per_second: f64,
    pub derived_operational_rows_per_second: Option<f64>,
    pub native_copy_cpu_micros_per_row: Option<f64>,
    pub retries: Measurement<u64>,
}

fn ns(ms: u64) -> std::result::Result<u64, Problem> {
    ms.checked_mul(1_000_000).ok_or(Problem::Overflow)
}
fn wall(ms: u64) -> std::result::Result<Measurement<WallNs>, Problem> {
    Ok(match WallNs::between(0, ns(ms)?) {
        Ok(value) => Measurement::Observed { value },
        Err(reason) => Measurement::Unavailable { reason },
    })
}
fn unobserved<T>() -> Measurement<T> {
    Measurement::Unavailable {
        reason: Missing::NotInstrumented,
    }
}

pub(super) fn decode(bytes: &[u8], table: u32, n: u64) -> std::result::Result<Metrics, Problem> {
    let r: Native = serde_json::from_slice(bytes).map_err(|_| Problem::Schema)?;
    if r.benchmark != "table_copy"
        || r.destination != "null"
        || r.pipeline_id != PIPELINE
        || r.publication_name != "bench_pub"
        || table == 0
        || r.table_ids != [table]
        || r.table_count != 1
        || r.max_table_sync_workers != 1
        || r.max_copy_connections_per_table != 1
        || r.batch_max_fill_ms != 1000
        || r.memory_budget_ratio != 0.2
        || !r.memory_backpressure_enabled
        || r.destination_settle_ms != 0
    {
        return Err(Problem::Treatment);
    }
    let s = &r.destination_stats;
    let rows = Rows(r.copied_rows);
    let batches = Batches(s.table_row_batches);
    if n == 0
        || r.expected_row_count != n
        || rows.0 != n
        || s.table_rows != n
        || rows.check_nonempty_batches(batches).is_err()
        || s.table_row_bytes != r.estimated_copied_bytes
        || s.table_row_bytes == 0
        || [
            s.inserts,
            s.updates,
            s.deletes,
            s.truncates,
            s.cdc_data_events,
            s.cdc_data_event_bytes,
        ]
        .iter()
        .any(|&v| v != 0)
        || s.relations
            .checked_add(s.transaction_events)
            .is_none_or(|v| v > s.total_events)
        || Rows(s.total_events)
            .check_nonempty_batches(Batches(s.event_batches))
            .is_err()
        || s.max_event_batch_size > s.total_events
        || (s.total_events == 0 && s.total_event_bytes != 0)
        || s.max_event_batch_size
            .checked_mul(s.event_batches)
            .is_none_or(|v| v < s.total_events)
    {
        return Err(Problem::Counts);
    }
    let sum = [
        r.destination_init_ms,
        r.pipeline_start_ms,
        r.copy_wait_ms,
        r.shutdown_ms,
    ]
    .into_iter()
    .try_fold(0u64, u64::checked_add)
    .ok_or(Problem::Overflow)?;
    let total_ns = ns(r.total_ms)?;
    let mib = r.estimated_copied_bytes as f64 / 1048576.;
    let close = |a: f64, b: f64| (a - b).abs() <= 1e-10 * b.abs().max(1.);
    let implied_ms = n as f64 * 1000. / r.rows_per_second;
    if sum > r.total_ms
        || r.rows_per_second < 0.
        || r.estimated_mib_per_second < 0.
        || !close(r.estimated_copied_mib, mib)
        || !close(
            r.estimated_mib_per_second,
            mib * r.rows_per_second / n as f64,
        )
        || (r.rows_per_second == 0. && r.copy_wait_ms != 0)
        || (r.rows_per_second > 0.
            && (implied_ms + 1e-8 < r.copy_wait_ms as f64
                || implied_ms >= r.copy_wait_ms as f64 + 1.))
    {
        return Err(Problem::Timing);
    }
    let cpu = match (r.copy_cpu_ms, r.copy_cpu_micros_per_row) {
        (None, None) => Measurement::Unavailable {
            reason: Missing::Unsupported,
        },
        (Some(ms), Some(us)) => {
            let actual = us * n as f64 / 1000.;
            if us < 0. || actual + 1e-8 < ms as f64 || actual >= ms as f64 + 1. {
                return Err(Problem::Timing);
            }
            Measurement::Observed {
                value: CpuNs(ns(ms)?),
            }
        }
        _ => return Err(Problem::Timing),
    };
    let timers = StockTimers {
        pipeline_start_ms: r.pipeline_start_ms,
        copy_wait_ms: r.copy_wait_ms,
    };
    let operational_copy_ns = timers.operational_copy();
    let rate = operational_copy_ns
        .value()
        .map(|t| n as f64 * 1e9 / t.0.get() as f64);
    let measurements = Measurements {
        windows: Windows {
            process_startup_ns: unobserved(),
            destination_init_ns: wall(r.destination_init_ms)?,
            pipeline_startup_ns: wall(r.pipeline_start_ms)?,
            copy_wait_ns: wall(r.copy_wait_ms)?,
            operational_copy_ns,
            sync: unobserved(),
            ready_observation_ns: unobserved(),
            shutdown_ns: wall(r.shutdown_ms)?,
        },
        native_timers: Measurement::Observed { value: timers },
        copy_process_cpu_ns: cpu,
        child_exit_peak_rss_bytes: Measurement::Unavailable {
            reason: Missing::Unsupported,
        },
        source_copy_payload_bytes: unobserved(),
        estimated_decoded_bytes: Measurement::Observed {
            value: EstimatedDecodedBytes(s.table_row_bytes),
        },
        persisted_file_bytes: Measurement::NotApplicable,
        dispatched_rows: Measurement::Observed { value: rows },
        nonempty_batches: Measurement::Observed { value: batches },
    };
    measurements
        .check_timers(Mode::Stock)
        .map_err(|_| Problem::Timing)?;
    Ok(Metrics {
        measurements,
        total_ns,
        native_rows_per_second: r.rows_per_second,
        derived_operational_rows_per_second: rate,
        native_copy_cpu_micros_per_row: r.copy_cpu_micros_per_row,
        retries: unobserved(),
    })
}
