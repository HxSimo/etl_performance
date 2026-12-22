//! One direct child, with an independent group and independent journal entry
//! while the checked control client is still alive.
mod report;
mod supervise;
#[cfg(test)]
pub(super) mod tests;

use super::*;
use crate::build::stock::Stock;
use process::Process;
use std::{io::Read, process::Command};

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Problem {
    BuildChanged,
    Launch,
    Monitor(Fault),
    Exit,
    Signal,
    Descendant,
    Capture,
    CaptureQuota,
    ReportIo,
    MissingReport,
    EmptyReport,
    Substitution,
    ReportQuota,
    IncompleteReport,
    SensitiveReport,
    Schema,
    Treatment,
    Counts,
    Timing,
    Overflow,
    Reap,
}

#[derive(Default, Serialize)]
pub(super) struct Observation {
    pub primary: Option<Problem>,
    pub cleanup: Vec<Problem>,
    pub process: supervise::Status,
    pub report_error: Option<Problem>,
    pub report_sha256: Option<Digest256>,
    rejected_counts: Option<report::Counts>,
    pub metrics: Option<report::Metrics>,
    #[serde(skip)]
    pub raw: Option<Vec<u8>>,
}

impl Observation {
    fn fail(&mut self, problem: Problem) {
        self.primary.get_or_insert(problem);
    }

    fn collect(&mut self, file: report::Reserved, secret: &str, table: u32, n: u64) {
        let result = file.read(secret).and_then(|bytes| {
            let metrics = report::decode(&bytes, table, n).inspect_err(|_| {
                self.rejected_counts = report::Counts::from_bytes(&bytes);
            })?;
            self.report_sha256 = Some(Digest256::of(&bytes));
            self.raw = Some(bytes);
            self.metrics = Some(metrics);
            Ok(())
        });
        if let Err(problem) = result {
            self.report_error = Some(problem);
            self.fail(problem);
        }
    }

    pub fn success(&self) -> bool {
        self.primary.is_none()
            && self.cleanup.is_empty()
            && self.raw.is_some()
            && self.process.success()
    }
}

pub(super) enum Launch<'a> {
    Stock(&'a Stock),
    #[cfg(test)]
    Double(&'a Path),
}

pub(super) struct Job<'a> {
    pub launch: Launch<'a>,
    pub table: u32,
    pub n: u64,
    pub out: &'a mut Observation,
}

fn command(
    exe: &Path,
    work: &Path,
    owner: &str,
    port: u16,
    secret: &str,
    table: u32,
    n: u64,
) -> Command {
    let mut cmd = process::command(exe, work, owner);
    cmd.args([
        "run",
        "--host",
        "127.0.0.1",
        "--port",
        &port.to_string(),
        "--database",
        "postgres",
        "--username",
        "postgres",
        "--password",
        secret,
        "--destination",
        "null",
        "--pipeline-id",
        report::PIPELINE,
        "--publication-name",
        "bench_pub",
        "--table-ids",
        &table.to_string(),
        "--expected-row-count",
        &n.to_string(),
        "--max-table-sync-workers",
        "1",
        "--max-copy-connections-per-table",
        "1",
        "--batch-max-fill-ms",
        "1000",
        "--memory-budget-ratio",
        "0.2",
        "--destination-settle-ms",
        "0",
        "--report-path",
        "report.json",
    ]);
    cmd
}

pub(super) use supervise::group_gone;

impl Lease<'_> {
    pub(super) fn drive(
        &mut self,
        job: &mut Job<'_>,
        mut pump: impl FnMut(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let pinned;
        let exe = match job.launch {
            Launch::Stock(stock) => {
                pinned = stock.pin().map_err(|_| {
                    job.out.fail(Problem::BuildChanged);
                    Fault::Driver
                })?;
                pinned.path()
            }
            #[cfg(test)]
            Launch::Double(path) => path.to_owned(),
        };
        let secret = self.journal.driver_password()?;
        let temp = tempfile::Builder::new()
            .prefix("driver-")
            .tempdir_in(&self.journal.work)?;
        let file = report::Reserved::new(temp.path())?;
        let mut cmd = command(
            &exe,
            temp.path(),
            &self.journal.state.token,
            self.journal.state.port,
            &secret,
            job.table,
            job.n,
        );
        pump(self)?;
        self.journal.state.driver_intent = true;
        self.journal.record(self.journal.state.phase)?;
        let setup_left = self.deadline.saturating_duration_since(Instant::now());
        let plan = self.input.plan().experiment();
        let limit = Duration::from_secs(plan.child_timeout_s.get().into());
        let grace = Duration::from_secs(plan.shutdown_grace_s.get().into());
        self.deadline = Instant::now() + limit;
        supervise::run(&mut cmd, job.out, limit, grace, |started| {
            if let Some(id) = started {
                self.journal.state.driver = Some(id);
                self.journal.record(self.journal.state.phase)?;
            }
            if let Some(server) = &self.server
                && process::finished(server)?
            {
                return Err(Fault::Startup);
            }
            pump(self)
        });
        self.deadline = Instant::now() + setup_left;
        if job.out.process.group_released || !job.out.process.spawned {
            if job.out.process.spawned {
                job.out.collect(file, &secret, job.table, job.n);
            }
            if temp.close().is_err() {
                job.out.cleanup.push(Problem::ReportIo)
            }
            self.journal.state.driver = None;
            self.journal.state.driver_intent = false;
            if let Err(e) = self.journal.record(self.journal.state.phase) {
                job.out.cleanup.push(Problem::Monitor(e));
            }
        } else {
            // Preserve the work tree for ownership-checked recovery.
            let _retained = temp.keep();
            self.report.failed(Resource::Child, Fault::Driver);
        }
        if job.out.success() {
            Ok(())
        } else {
            Err(match job.out.primary {
                Some(Problem::Monitor(e)) => e,
                _ => Fault::Driver,
            })
        }
    }
}
