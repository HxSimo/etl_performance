//! One local PostgreSQL lease. Provisioning has no TrialResult or timing sample.
mod compose;
mod driver;
pub mod fixture;
mod journal;
mod native;
mod process;
mod route;
mod sql;

use crate::{
    Digest256, V1,
    config::Resolved,
    outcome::{Cleanup, Execution, Resource},
    plan::Postgres,
};
use journal::{Journal, Phase};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Child,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Fault>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Fault {
    ActiveOwner,
    AmbiguousScope,
    Cancelled,
    Deadline,
    Directory,
    Driver,
    DiskLow,
    DiskUnknown,
    Helper,
    Identity,
    IdentityConflict,
    Transport,
    Fixture,
    Catalog,
    InterruptedJournal,
    JournalFull,
    Io,
    MissingTool,
    MissingImage,
    Docker,
    Mount,
    PendingRecovery,
    Port,
    Privilege,
    Readiness,
    Settings,
    Slots,
    Startup,
    Untrusted,
    UnverifiedHistory,
    WrongVersion,
}
impl From<io::Error> for Fault {
    fn from(_: io::Error) -> Self {
        Self::Io
    }
}
impl Fault {
    fn execution(self) -> Execution {
        match self {
            Self::Deadline => Execution::TimedOut,
            Self::Cancelled => Execution::Cancelled,
            Self::MissingTool
            | Self::MissingImage
            | Self::Privilege
            | Self::Untrusted
            | Self::DiskUnknown
            | Self::DiskLow => Execution::MissingCapability,
            _ => Execution::Failed,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Failure {
    resource: Resource,
    cause: Fault,
}

#[derive(Serialize)]
pub struct Report {
    schema_version: V1,
    plan_sha256: Digest256,
    backend: &'static str,
    benchmark_sample: bool,
    recovery: bool,
    pub passed: bool,
    run_id: Option<String>,
    evidence: Option<PathBuf>,
    evidence_parent_levels: Vec<usize>,
    execution: Execution,
    error: Option<Fault>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sqlstate: Option<String>,
    cleanup: Cleanup,
    failures: Vec<Failure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    finalization_error: Option<Fault>,
    server: Option<sql::Server>,
    #[serde(skip_serializing_if = "Option::is_none")]
    slots_at_release: Option<sql::Slots>,
    native: Option<native::Evidence>,
    compose: Option<compose::Evidence>,
    docker_storage: Space,
    storage: Space,
    released: Vec<Resource>,
    loopback_port: Option<u16>,
    original_error: Option<Fault>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    previous_failures: Vec<Failure>,
}

impl Report {
    pub fn exit_code(&self) -> u8 {
        if self.passed { 0 } else { 3 }
    }

    pub fn summary(&self) -> String {
        let location = match self.evidence_parent_levels.as_slice() {
            [] => String::new(),
            [level] => format!(" (ancestor {level} of output_root)"),
            levels => format!(" (candidate ancestors of output_root {levels:?})"),
        };
        let finalization = self.finalization_error.map_or_else(String::new, |e| {
            format!("\nSupervisor finalization failed (scope unlock) · {e:?}")
        });
        format!(
            "PostgreSQL {} provisioning · {:?} · {:?}\nCleanup {:?} · {:?}{finalization}\nEvidence {}{location}\nNo benchmark sample.",
            self.backend,
            self.execution,
            self.error,
            self.cleanup,
            self.failures,
            self.evidence
                .as_deref()
                .unwrap_or(Path::new("unavailable"))
                .display()
        )
    }
    fn released(&mut self, resource: Resource) {
        if !self.released.contains(&resource) {
            self.released.push(resource);
        }
    }
    fn failed(&mut self, resource: Resource, cause: Fault) {
        self.failures.push(Failure { resource, cause });
    }
    fn finish(&mut self) {
        if let Some((first, rest)) = self.failures.split_first() {
            self.cleanup = Cleanup::Failed {
                first: first.resource,
                additional: rest.iter().map(|f| f.resource).collect(),
            };
        }
        self.passed = self.error.is_none()
            && self.cleanup == Cleanup::Released
            && self.finalization_error.is_none();
    }
    fn primary(&mut self, cause: Fault) {
        self.execution = cause.execution();
        self.error = Some(cause);
    }
}

#[derive(Default, Serialize)]
struct Space {
    initial_bytes: Option<u64>,
    minimum_bytes: Option<u64>,
    samples: u64,
}

const DISK_FLOOR: u64 = 512 * 1024 * 1024;

fn require_capacity(available: Option<u64>, load_bytes: u64) -> Result<()> {
    let required = DISK_FLOOR.checked_add(load_bytes).ok_or(Fault::DiskLow)?;
    if available.ok_or(Fault::DiskUnknown)? < required {
        return Err(Fault::DiskLow);
    }
    Ok(())
}

impl Space {
    fn observe(&mut self, bytes: Option<u64>) -> Result<()> {
        let bytes = bytes.ok_or(Fault::DiskUnknown)?;
        self.initial_bytes.get_or_insert(bytes);
        self.minimum_bytes = Some(self.minimum_bytes.unwrap_or(bytes).min(bytes));
        self.samples += 1;
        if bytes < DISK_FLOOR {
            return Err(Fault::DiskLow);
        }
        Ok(())
    }
}

fn free(path: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Some((n, bytes)) = tests::SPACE.get() {
        if n == 0 {
            return Some(bytes);
        }
        tests::SPACE.set(Some((n - 1, bytes)));
    }
    let v = rustix::fs::statvfs(path).ok()?;
    v.f_bavail.checked_mul(v.f_frsize)
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Conflict {
    Ownership,
    Independent(sql::Stamp),
    Sql(Option<sql::SqlStamp>),
}

#[derive(Clone, Copy)]
struct Budget<'a> {
    deadline: Instant,
    cancel: Option<&'a AtomicBool>,
}

impl Budget<'_> {
    fn check(self) -> Result<()> {
        if Instant::now() >= self.deadline {
            return Err(Fault::Deadline);
        }
        if self.cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(Fault::Cancelled);
        }
        Ok(())
    }
}

struct Lease<'a> {
    input: &'a Resolved,
    cancel: &'a AtomicBool,
    deadline: Instant,
    releasing: bool,
    journal: Journal,
    server: Option<Child>,
    route: Option<std::os::unix::net::UnixListener>,
    docker_root: Option<PathBuf>,
    load_bytes: u64,
    report: &'a mut Report,
}

// A verified lease never exports credentials or a port for a later reconnect.
struct Verified<'a, 'b>(&'a mut Lease<'b>);

impl Verified<'_, '_> {
    fn endpoint(self, use_session: impl FnOnce(route::Session<'_>) -> Result<()>) -> Result<()> {
        self.0.loopback(use_session)
    }
}

impl<'b> Lease<'b> {
    fn guard(&mut self) -> Result<()> {
        Budget {
            deadline: self.deadline,
            cancel: (!self.releasing).then_some(self.cancel),
        }
        .check()?;
        if !self.releasing {
            self.report.storage.observe(free(&self.journal.root))?;
            if let Some(root) = &self.docker_root {
                self.report.docker_storage.observe(free(root))?;
            }
        }
        self.journal.validate()
    }

    fn pause(&mut self) -> Result<()> {
        self.guard()?;
        thread::sleep(
            Duration::from_millis(20).min(self.deadline.saturating_duration_since(Instant::now())),
        );
        Ok(())
    }

    fn step(&mut self, phase: Phase) -> Result<()> {
        self.guard()?;
        self.journal.record(phase)?;
        #[cfg(test)]
        if !self.releasing && tests::CANCEL_AT.get() == Some(phase) {
            self.cancel.store(true, Ordering::Release);
        }
        self.guard()
    }

    fn acquire(&mut self) -> Result<Verified<'_, 'b>> {
        self.step(Phase::Prepare)?;
        self.journal.create_work()?;
        self.step(Phase::Private)?;
        if self.input.bindir.is_some() {
            self.start_native()?
        } else {
            self.start_compose()?
        }
        self.step(Phase::Inspect)?;
        let server = self.inspect()?;
        self.journal.state.server = Some(server.clone());
        self.report.server = Some(server);
        self.journal.record(Phase::Inspect)?;
        self.loopback(|_| Ok(()))?;
        self.step(Phase::Verified)?;
        Ok(Verified(self))
    }

    fn pinned(&self) -> bool {
        self.journal.state.reference.is_some() || self.journal.state.server.is_some()
    }

    // A positive contradiction outlives the resource. No subsequent absence,
    // successful retry or new observation can retire this run automatically.
    fn conflict(&mut self, evidence: Conflict) -> Fault {
        if self.journal.state.conflict.is_none() {
            self.journal.state.conflict = Some(evidence);
            if let Err(e) = self.journal.record(Phase::Unresolved) {
                self.report.failed(Resource::Directory, e);
            }
        }
        Fault::IdentityConflict
    }

    fn gate(&mut self) -> Result<sql::Identity> {
        if self.journal.state.conflict.is_some() {
            return Err(Fault::IdentityConflict);
        }
        let proof = if self.input.bindir.is_some() {
            self.native_gate(native::Purpose::Sql)
        } else {
            self.compose_gate()
        };
        let id = match proof {
            Err(Fault::IdentityConflict) => return Err(self.conflict(Conflict::Ownership)),
            other => other?,
        };
        self.check_reference(&id)?;
        if self.journal.state.reference.is_none() {
            self.journal.state.reference = Some(id.stamp());
            self.journal.record(self.journal.state.phase)?;
        }
        Ok(id)
    }

    fn check_reference(&mut self, id: &sql::Identity) -> Result<()> {
        let state = &self.journal.state;
        if state.reference.is_some_and(|old| old != id.stamp())
            || state.server.as_ref().is_some_and(|old| !old.matches(id))
        {
            return Err(self.conflict(Conflict::Independent(id.stamp())));
        }
        if id.started == 0 || id.system_identifier == 0 {
            return Err(Fault::Identity);
        }
        Ok(())
    }

    fn inspect(&mut self) -> Result<sql::Server> {
        let id = self.gate()?;
        let mut cmd = self.client(&id, false)?;
        // Preserve a contradiction even if the helper subsequently exits
        // unsuccessfully. A successful inspection still needs a clean exit.
        let mut result = None;
        let output = self.observe_helper(&mut cmd, |lease, _, bytes| {
            if result.is_none() && bytes.contains(&b'\n') {
                result = Some(lease.verify(bytes, &id)?);
            }
            Ok(())
        })?;
        match result {
            Some(server) if output.lines().count() == 1 => Ok(server),
            _ => Err(Fault::Identity),
        }
    }

    fn verify(&mut self, bytes: &[u8], id: &sql::Identity) -> Result<sql::Server> {
        let server: sql::Server = serde_json::from_slice(bytes).map_err(|_| Fault::Identity)?;
        let observed = server.stamp();
        let slots = server.slot_counts();
        let checked = sql::verify(server, id, self.journal.state.server.as_ref());
        if self.releasing && matches!(checked, Ok(_) | Err(Fault::Slots)) {
            self.report.slots_at_release = slots;
        }
        match checked {
            Err(Fault::IdentityConflict) => Err(self.conflict(Conflict::Sql(observed))),
            Ok(server) => {
                let db = server.database.as_ref().ok_or(Fault::Catalog)?;
                let expect_empty =
                    !self.releasing || (!self.report.recovery && self.load_bytes == 0);
                if db.name != "postgres"
                    || db.oid == 0
                    || !db.block_size.is_power_of_two()
                    || !(1024..=32768).contains(&db.block_size)
                    || (expect_empty && !db.fixture_absent)
                {
                    return Err(Fault::Catalog);
                }
                Ok(server)
            }
            Err(e) => Err(e),
        }
    }

    fn client(&self, id: &sql::Identity, tcp: bool) -> Result<std::process::Command> {
        if self.input.bindir.is_some() {
            self.native_client(id, tcp)
        } else {
            self.compose_client(tcp)
        }
    }

    fn release(&mut self) {
        self.route.take();
        if self.journal.state.conflict.is_some() && self.report.recovery {
            let e = Fault::IdentityConflict;
            self.report.primary(e);
            self.report
                .failures
                .clone_from(&self.journal.state.failures);
            if self.report.failures.is_empty() {
                self.report.failed(Resource::Cluster, e);
            }
            return;
        }
        self.releasing = true;
        self.deadline = Instant::now()
            + Duration::from_secs(self.input.plan().experiment().shutdown_grace_s.get().into());
        if self.journal.state.phase == Phase::Released {
            // Discovery fully audited the requested run. Finish a possible
            // interrupted publication with the independent cleanup budget.
            match self.journal.release(self.deadline) {
                Ok(()) => self.report.cleanup = Cleanup::Released,
                Err(e) => self.report.failed(Resource::Directory, e),
            }
            return;
        }
        if self.report.recovery
            && self.journal.state.phase == Phase::Removing
            && journal::absent(&self.journal.work) == Ok(true)
        {
            if let Err(e) = self.journal.remove_work(self.deadline).and_then(|()| {
                self.report.released(Resource::Directory);
                self.journal
                    .state
                    .released
                    .clone_from(&self.report.released);
                self.journal.release(self.deadline)
            }) {
                self.report.failed(Resource::Directory, e);
            } else {
                self.report.cleanup = Cleanup::Released;
            }
            return;
        }
        if let Err(e) = self.step(Phase::Releasing) {
            self.report.failed(Resource::Directory, e);
            return;
        }
        if let Err(e) = self.helpers_gone() {
            self.report.failed(Resource::Child, e);
            self.report.failed(Resource::Directory, Fault::Identity);
            return;
        } else {
            self.report.released(Resource::Child);
        }
        if self.journal.state.conflict.is_none() && self.journal.state.server.is_some() {
            // Reserve most of shutdown for stopping and independent checks.
            let stop_deadline = self.deadline;
            self.deadline =
                Instant::now() + stop_deadline.saturating_duration_since(Instant::now()) / 3;
            let check = self.inspect();
            self.deadline = stop_deadline;
            match check {
                Ok(_) => self.report.released(Resource::Slots),
                Err(Fault::Startup) if self.report.recovery => (),
                Err(e) => self.report.failed(Resource::Slots, e),
            }
        }
        let stopped = if self.journal.state.conflict.is_some() {
            Err(Fault::IdentityConflict)
        } else if self.input.bindir.is_some() {
            self.stop_native()
        } else {
            self.stop_compose()
        };
        if stopped == Err(Fault::IdentityConflict) {
            let conflict = self.conflict(Conflict::Ownership);
            if self.report.recovery {
                self.report.primary(conflict);
            }
        }
        match stopped {
            Ok(())
                if self
                    .journal
                    .state
                    .native
                    .as_ref()
                    .is_some_and(|n| n.launched)
                    || self.journal.state.compose.is_some() =>
            {
                self.report.released(Resource::Cluster)
            }
            Ok(()) => (),
            Err(e) => self.report.failed(Resource::Cluster, e),
        }
        if stopped.is_ok() && self.report.failures.is_empty() {
            // Removing is the recovery point if the directory disappears
            // before the final record. Persist the completed checks first.
            self.journal
                .state
                .released
                .clone_from(&self.report.released);
            self.journal.state.failures.clear();
            self.journal.state.helper = None;
            self.journal.state.helper_intent = false;
            let removed = self
                .step(Phase::Removing)
                .and_then(|()| self.journal.remove_work(self.deadline));
            match removed {
                Ok(()) => self.report.released(Resource::Directory),
                Err(e) => self.report.failed(Resource::Directory, e),
            }
        } else {
            self.report.failed(Resource::Directory, Fault::Identity);
        }
        self.journal
            .state
            .released
            .clone_from(&self.report.released);
        self.journal
            .state
            .failures
            .clone_from(&self.report.failures);
        if self.report.failures.is_empty() {
            match self.journal.release(self.deadline) {
                Ok(()) => self.report.cleanup = Cleanup::Released,
                Err(e) => self.report.failed(Resource::Directory, e),
            }
        } else if let Err(e) = self.journal.record(Phase::Unresolved) {
            self.report.failed(Resource::Directory, e);
        }
    }
}

/// Exercise the same acquisition and release used by fixture preparation, or
/// reconcile one interrupted run. Recovery never grants a verified connection.
pub fn check(input: &Resolved, cancel: &AtomicBool, recover: Option<&str>) -> Report {
    with_cluster(input, cancel, recover, 0, |session| session.close())
}

pub(crate) fn with_cluster(
    input: &Resolved,
    cancel: &AtomicBool,
    recover: Option<&str>,
    load_bytes: u64,
    use_verified: impl FnOnce(route::Session<'_>) -> Result<()>,
) -> Report {
    let exp = input.plan().experiment();
    let deadline = Instant::now() + Duration::from_secs(exp.setup_timeout_s.get().into());
    let mut report = Report {
        schema_version: V1,
        plan_sha256: input.plan().digest().clone(),
        backend: match exp.postgres {
            Postgres::Native { .. } => "native",
            Postgres::Docker { .. } => "docker",
        },
        benchmark_sample: false,
        recovery: recover.is_some(),
        passed: false,
        run_id: None,
        evidence: None,
        evidence_parent_levels: Vec::new(),
        execution: Execution::Succeeded,
        error: None,
        sqlstate: None,
        cleanup: if recover.is_some() {
            Cleanup::Unverified
        } else {
            Cleanup::NotAcquired
        },
        failures: Vec::new(),
        finalization_error: None,
        server: None,
        slots_at_release: None,
        native: None,
        compose: None,
        docker_storage: Space::default(),
        storage: Space::default(),
        released: Vec::new(),
        loopback_port: None,
        original_error: None,
        previous_failures: vec![],
    };
    let result = (|| {
        let parent = if recover.is_some() {
            crate::local::recovery_parent(input)
        } else {
            crate::local::check_paths(input)
        }
        .map_err(|_| Fault::Directory)?;
        let budget = Budget {
            deadline,
            cancel: Some(cancel),
        };
        budget.check()?;
        if recover.is_none() {
            let available = free(&parent);
            report.storage.observe(available)?;
            if input.bindir.is_some() {
                require_capacity(available, load_bytes)?;
            }
        }
        let journal = Journal::open(input, &parent, recover, &mut report, budget)?;
        report.cleanup = Cleanup::Unverified;
        report.original_error = journal.state.primary;
        report.previous_failures.clone_from(&journal.state.failures);
        report.released.clone_from(&journal.state.released);
        report.server.clone_from(&journal.state.server);
        report.native.clone_from(&journal.state.native);
        let mut lease = Lease {
            input,
            cancel,
            deadline,
            releasing: false,
            journal,
            server: None,
            route: None,
            docker_root: None,
            load_bytes,
            report: &mut report,
        };
        if recover.is_none() {
            if let Err(e) = lease
                .acquire()
                .and_then(|verified| verified.endpoint(use_verified))
            {
                if e == Fault::IdentityConflict {
                    lease.conflict(Conflict::Ownership);
                }
                lease.report.primary(e);
                lease.journal.state.primary = Some(e);
            }
            if lease.report.error.is_none() && lease.cancel.load(Ordering::Acquire) {
                lease.report.primary(Fault::Cancelled);
                lease.journal.state.primary = Some(Fault::Cancelled);
            }
        }
        lease.report.loopback_port = Some(lease.journal.state.port).filter(|p| *p > 0);
        lease.release();
        lease.report.native.clone_from(&lease.journal.state.native);
        lease
            .report
            .compose
            .clone_from(&lease.journal.state.compose);
        // Only Journal::release success confirms publication and witness
        // removal. The last snapshot alone cannot establish either fact.
        if let Err(e) = lease.journal.close() {
            lease.report.finalization_error = Some(e);
            if lease.report.cleanup != Cleanup::Released {
                lease.report.failed(Resource::Directory, e);
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        report.primary(e)
    }
    report.finish();
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Overrides};
    use std::{cell::Cell, os::unix::fs::PermissionsExt};

    thread_local! {
        pub(super) static SPACE:Cell<Option<(usize,u64)>>=const{Cell::new(None)};
        pub(super) static CANCEL_AT:Cell<Option<Phase>>=const{Cell::new(None)};
    }

    pub(super) fn input(root: &Path) -> Resolved {
        Config::parse("schema_version=1\netl_path='missing'\nrevision='HEAD'\noutput_root='unused'\nrows=1000\n")
            .unwrap().resolve(root,Overrides{pg_bindir:Some("bin".into()),..Overrides::default()}).unwrap()
    }

    #[test]
    fn disk_guard_before_and_during_provisioning() {
        let mut space = Space::default();
        assert_eq!(space.observe(None), Err(Fault::DiskUnknown));
        for count in [0, 2] {
            let d = tempfile::tempdir().unwrap();
            SPACE.set(Some((count, 1)));
            let r = check(&input(d.path()), &AtomicBool::new(false), None);
            SPACE.set(None);
            assert_eq!(r.error, Some(Fault::DiskLow));
            if count == 0 {
                assert_eq!(r.cleanup, Cleanup::NotAcquired);
                assert!(!d.path().join(".etl-pg").exists())
            } else {
                assert_eq!(r.cleanup, Cleanup::Released);
                assert!(!d.path().join(r.evidence.unwrap()).join("work").exists())
            }
        }
    }

    #[test]
    fn cancellation_cannot_cancel_cleanup() {
        for phase in [Phase::Prepare, Phase::Private, Phase::Init] {
            let d = tempfile::tempdir().unwrap();
            let bin = d.path().join("bin");
            fs::create_dir(&bin).unwrap();
            for name in ["postgres", "initdb", "psql"] {
                let path = bin.join(name);
                fs::write(
                    &path,
                    format!("#!/bin/sh\necho '{name} (PostgreSQL) 18.7'\n"),
                )
                .unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap()
            }
            CANCEL_AT.set(Some(phase));
            let report = check(&input(d.path()), &AtomicBool::new(false), None);
            CANCEL_AT.set(None);
            assert_eq!(report.execution, Execution::Cancelled);
            assert_eq!(report.cleanup, Cleanup::Released);
        }
    }

    #[test]
    fn legacy_release_after_identity_failure_needs_manual_reconciliation() {
        let dir = tempfile::tempdir().unwrap();
        let input = input(dir.path());
        let cancel = AtomicBool::new(false);
        let mut report = check(&input, &cancel, None);
        let run = report.run_id.clone().unwrap();
        assert_eq!(report.cleanup, Cleanup::Released);
        let mut old = Journal::open(
            &input,
            dir.path(),
            Some(&run),
            &mut report,
            Budget {
                deadline: Instant::now() + Duration::from_secs(10),
                cancel: Some(&cancel),
            },
        )
        .unwrap();
        old.state.server = Some(
            serde_json::from_value(serde_json::json!({
                "system_identifier":"333","start_epoch_s":1234,"slots":0,"settings":{}
            }))
            .unwrap(),
        );
        old.state.released.push(Resource::Cluster);
        old.state.failures.push(Failure {
            resource: Resource::Slots,
            cause: Fault::Identity,
        });
        old.append_legacy(Phase::Unresolved);
        old.state.failures.clear();
        old.append_legacy(Phase::Released);
        drop(old);
        for id in [Some(run.as_str()), None] {
            let refused = check(&input, &cancel, id);
            assert_eq!(refused.error, Some(Fault::UnverifiedHistory));
            assert_eq!(refused.cleanup, Cleanup::Unverified);
        }
    }

    #[test]
    fn stale_process_identity_is_not_an_authorization() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("20")
            .spawn()
            .unwrap();
        let mut identity = process::Process::read(child.id()).unwrap().unwrap();
        assert!(identity.alive().unwrap());
        identity.start_ticks += 1;
        assert_eq!(identity.alive(), Err(Fault::Identity));
        assert!(child.try_wait().unwrap().is_none());
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
