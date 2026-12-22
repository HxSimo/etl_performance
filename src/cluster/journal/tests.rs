use super::*;
use crate::cluster::tests::input;
use std::{
    cell::{Cell, RefCell},
    os::unix::fs::PermissionsExt,
    sync::Arc,
};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Counts {
    pub logs: usize,
    pub log_bytes: usize,
    pub snapshots: usize,
    pub small_bytes: usize,
    pub proofs: usize,
}

thread_local! {
    static CANCEL_READ: RefCell<Option<(usize,Arc<AtomicBool>)>> = const { RefCell::new(None) };
    static CANCEL_STAGE: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
    static EXPIRE: Cell<bool> = const { Cell::new(false) };
    static STOP: RefCell<Option<String>> = const { RefCell::new(None) };
    static COUNTS: Cell<Counts> = Cell::default();
}

pub(super) fn count(f: impl FnOnce(&mut Counts)) {
    let mut c = COUNTS.get();
    f(&mut c);
    COUNTS.set(c);
    CANCEL_READ.with_borrow(|point| {
        if let Some((at, flag)) = point
            && c.snapshots + c.proofs == *at
        {
            flag.store(true, Ordering::Release);
        }
    });
}

struct History {
    dir: tempfile::TempDir,
    input: Resolved,
    report: Report,
    bytes: usize,
}

impl History {
    fn new(runs: usize, snapshots: usize) -> Self {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let root = dir.path();
        assert!(free(root).unwrap() > (1 << 29) + (runs * (32768 + snapshots * 4096)) as u64);
        let input = input(root);
        // Cancel before allocation to get an empty report. Create an empty
        // locked scope even for the zero-history control.
        let mut report = check(&input, &AtomicBool::new(true), None);
        let lock = Scope::locate(&input, root, None, &mut report, budget()).unwrap();
        let mut bytes = 0;
        for i in 0..runs {
            let run = format!("{i:016x}");
            let path = root.join(SCOPE).join(&run);
            let token = random().unwrap();
            let mut state = State {
                version: V1,
                run,
                plan: input.plan().digest().clone(),
                uid: uid(),
                owner: Process::current().unwrap(),
                scope: lock.id(),
                root: mkdir(&path).unwrap(),
                journal: create(&path.join(LOG), b"").unwrap(),
                marker: create(&path.join(MARKER), token.as_bytes()).unwrap(),
                token,
                phase: Phase::Intent,
                work: None,
                entries: BTreeMap::new(),
                pending_entry: None,
                released: Vec::new(),
                port: 0,
                native: None,
                compose: None,
                helper: None,
                helper_intent: false,
                driver: None,
                driver_intent: false,
                server: None,
                reference: None,
                conflict: None,
                route: None,
                binding: None, // original v1 history, before output bindings
                primary: None,
                failures: vec![],
            };
            // Batch fixture writes under the lock. Use the actual v1 State,
            // checksums, byte chaining, owner marker and on-disk identities.
            let mut data = Vec::new();
            let mut chain = Digest256::of(b"etl-pg-v1");
            assert!(snapshots >= 4);
            for k in 0..snapshots {
                state.phase = match snapshots - k {
                    1 => {
                        state.released = vec![Resource::Child, Resource::Directory];
                        Phase::Released
                    }
                    2 => Phase::Removing,
                    3 => Phase::Releasing,
                    _ if k == 0 => Phase::Intent,
                    _ => Phase::Prepare,
                };
                let start = data.len();
                serde_json::to_writer(&mut data, &(&chain, digest(&state).unwrap(), &state))
                    .unwrap();
                data.push(b'\n');
                chain = Digest256::of(&data[start..]);
            }
            bytes += data.len();
            let mut file = OpenOptions::new()
                .append(true)
                .open(path.join(LOG))
                .unwrap();
            file.write_all(&data).unwrap();
            file.sync_all().unwrap();
            File::open(path).unwrap().sync_all().unwrap();
        }
        lock.sync().unwrap();
        drop(lock);
        Self {
            dir,
            input,
            report,
            bytes,
        }
    }

    fn discover(&mut self) -> Result<(Duration, Counts)> {
        self.report.evidence_parent_levels.clear();
        COUNTS.take();
        let start = Instant::now();
        drop(Scope::locate(
            &self.input,
            self.dir.path(),
            None,
            &mut self.report,
            budget(),
        )?);
        Ok((start.elapsed(), COUNTS.take()))
    }
}

#[test]
fn released_v1_server_and_receipt_survive_repeated_full_audits() {
    let mut lab = History::new(0, 4);
    let mut j = Journal::open(&lab.input, lab.dir.path(), None, &mut lab.report, budget()).unwrap();
    let run = j.state.run.clone();
    let log = j.root.join(LOG);
    let receipt = j.root.join("release.json");
    j.state.reference = Some(sql::Stamp {
        system_identifier: 333,
        started: 1234,
    });
    let old = r#"{"system_identifier":"333","start_epoch_s":1234,"slots":0,"settings":{}}"#;
    j.state.server = Some(serde_json::from_str(old).unwrap());
    j.record(Phase::Inspect).unwrap();
    j.state.released = vec![
        Resource::Child,
        Resource::Slots,
        Resource::Cluster,
        Resource::Directory,
    ];
    j.record(Phase::Removing).unwrap();
    j.release(budget().deadline).unwrap();
    j.close().unwrap();
    let bytes = fs::read_to_string(&log).unwrap();
    assert!(bytes.contains(old) && !bytes.contains(r#""proof""#));
    let seal = fs::read(&receipt).unwrap();
    for _ in 0..2 {
        let report = check(&lab.input, &AtomicBool::new(false), Some(&run));
        assert_eq!(report.cleanup, Cleanup::Released);
        assert_eq!(serde_json::to_string(&report.server).unwrap(), old);
        assert_eq!(fs::read_to_string(&log).unwrap(), bytes);
        assert_eq!(fs::read(&receipt).unwrap(), seal);
    }
}

#[test]
fn released_history_does_not_decode_snapshots() {
    let mut lab = History::new(3, 12);
    let (_, first) = lab.discover().unwrap();
    assert_eq!(
        (first.logs, first.snapshots, first.log_bytes),
        (3, 36, lab.bytes)
    );
    let (_, next) = lab.discover().unwrap();
    assert_eq!((next.logs, next.snapshots, next.log_bytes), (0, 0, 0));
    assert_eq!(next.proofs, 3);
}

#[test]
#[ignore = "on-disk discovery cost, run alone with --nocapture"]
fn journal_history_cost() {
    for (runs, snapshots) in [
        (0, 10),
        (1, 10),
        (10, 10),
        (100, 10),
        (300, 10),
        (10, 100),
        (10, 400),
        (1, 1000),
    ] {
        let start = Instant::now();
        let mut lab = History::new(runs, snapshots);
        let prep = start.elapsed();
        let (cold, first) = lab.discover().unwrap();
        assert_eq!(
            (first.logs, first.snapshots, first.log_bytes),
            (runs, runs * snapshots, lab.bytes)
        );
        let mut samples = Vec::new();
        let mut counts = None;
        for _ in 0..20 {
            let (elapsed, work) = lab.discover().unwrap();
            assert_eq!(counts.get_or_insert(work), &work);
            samples.push(elapsed);
        }
        samples.sort_unstable();
        eprintln!(
            "{runs}x{snapshots} bytes={} prep={prep:?} first={cold:?} {first:?} n=20 p50={:?} p95={:?} {:?}",
            lab.bytes,
            samples[9],
            samples[18],
            counts.unwrap()
        );
    }
}

#[test]
fn cancel_during_chain_audit_prevents_allocation() {
    let mut lab = History::new(1, 200);
    let cancel = Arc::new(AtomicBool::new(false));
    COUNTS.take();
    CANCEL_READ.set(Some((73, cancel.clone())));
    let report = check(&lab.input, &cancel, None);
    CANCEL_READ.set(None);
    assert_eq!(report.error, Some(Fault::Cancelled));
    assert_eq!(fs::read_dir(lab.dir.path().join(SCOPE)).unwrap().count(), 2);
    assert_eq!(COUNTS.get().snapshots, 73);
    lab.discover().unwrap();
}

#[test]
fn writer_cannot_exceed_reader_limit() {
    let mut lab = History::new(0, 10);
    let mut j = Journal::open(&lab.input, lab.dir.path(), None, &mut lab.report, budget()).unwrap();
    // A sparse file exercises the actual append boundary without filling a disk.
    let limit = 64 * 1024 * 1024;
    j.file.set_len(limit - SHUTDOWN_RESERVE).unwrap();
    j.stamp = Stamp::from(&j.file.metadata().unwrap());
    assert_eq!(j.record(Phase::Prepare), Err(Fault::JournalFull));
    assert_eq!(j.file.metadata().unwrap().len(), limit - SHUTDOWN_RESERVE);
    j.record(Phase::Releasing).unwrap();
    j.file.set_len(limit - 1).unwrap();
    j.stamp = Stamp::from(&j.file.metadata().unwrap());
    let result = j.record(Phase::Releasing);
    j.scope_lock.unpin(&j.state.run).unwrap();
    assert_eq!(result, Err(Fault::JournalFull));
    assert_eq!(j.file.metadata().unwrap().len(), limit - 1);
}

fn budget() -> Budget<'static> {
    Budget {
        deadline: Instant::now() + Duration::from_secs(60),
        cancel: None,
    }
}

pub(super) fn before_allocation(mut budget: Budget<'_>) -> Budget<'_> {
    if EXPIRE.take() {
        budget.deadline = Instant::now();
    }
    budget
}

pub(super) fn interrupt(at: &str) {
    if at == "after-stage"
        && let Some(flag) = CANCEL_STAGE.take()
    {
        flag.store(true, Ordering::Release);
    }
    if STOP.with_borrow(|point| point.as_deref() == Some(at)) {
        std::process::exit(86);
    }
}

impl Journal {
    // Reproduce pre-receipt writers for the old slot-conflict regression.
    pub(in crate::cluster) fn append_legacy(&mut self, phase: Phase) {
        let _ = fs::remove_file(self.root.join(receipt::NAME));
        self.state.phase = phase;
        let mut line =
            serde_json::to_vec(&(&self.chain, digest(&self.state).unwrap(), &self.state)).unwrap();
        line.push(b'\n');
        self.file.write_all(&line).unwrap();
        self.file.sync_data().unwrap();
        self.chain = Digest256::of(&line);
    }
}

#[test]
fn deadline_before_mkdir_never_allocates_or_starts_setup() {
    let mut lab = History::new(1, 4);
    EXPIRE.set(true);
    let r = check(&lab.input, &AtomicBool::new(false), None);
    assert_eq!(r.execution, Execution::TimedOut);
    assert_eq!(r.error, Some(Fault::Deadline));
    assert_eq!(r.cleanup, Cleanup::NotAcquired);
    assert!(r.run_id.is_none() && r.native.is_none() && r.compose.is_none());
    assert_eq!(fs::read_dir(lab.dir.path().join(SCOPE)).unwrap().count(), 2);
    lab.discover().unwrap();
}

#[test]
fn hundreds_of_receipts_cannot_hide_a_pending_run_or_cancellation() {
    let mut lab = History::new(200, 4);
    lab.discover().unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    CANCEL_READ.set(Some((73, cancel.clone())));
    let r = check(&lab.input, &cancel, None);
    CANCEL_READ.set(None);
    assert_eq!(r.error, Some(Fault::Cancelled));
    assert_eq!(COUNTS.get().proofs, 73);
    assert_eq!(
        fs::read_dir(lab.dir.path().join(SCOPE)).unwrap().count(),
        201
    );
    let mut j = Journal::open(&lab.input, lab.dir.path(), None, &mut lab.report, budget()).unwrap();
    let run = j.state.run.clone();
    j.state.conflict = Some(Conflict::Ownership);
    j.record(Phase::Unresolved).unwrap();
    // Simulate the original v1 layout with no temporary witness.
    j.scope_lock.unpin(&run).unwrap();
    drop(j);
    assert_eq!(lab.discover(), Err(Fault::PendingRecovery));
    assert_eq!(lab.report.run_id.as_ref(), Some(&run));
    assert_eq!((COUNTS.get().logs, COUNTS.get().proofs), (1, 200));
    let r = check(&lab.input, &AtomicBool::new(false), Some(&run));
    assert_eq!(r.error, Some(Fault::ActiveOwner));
    let root = lab.dir.path().join(SCOPE).join(run);
    assert!(!root.join(receipt::NAME).exists());
    let mut f = OpenOptions::new()
        .append(true)
        .open(root.join(LOG))
        .unwrap();
    f.write_all(b"[").unwrap();
    assert_eq!(lab.discover(), Err(Fault::InterruptedJournal));
    assert!(!root.join(receipt::NAME).exists());
}

#[test]
fn missing_receipt_requires_a_full_migration_and_recovery_always_audits() {
    let mut lab = History::new(2, 12);
    lab.discover().unwrap();
    let run = "0000000000000000";
    let root = lab.dir.path().join(SCOPE).join(run);
    let log = root.join(LOG);
    let receipt = root.join(receipt::NAME);
    let token = fs::read_to_string(root.join(MARKER)).unwrap();
    assert!(!fs::read_to_string(&receipt).unwrap().contains(&token));
    let original = fs::read(&log).unwrap();
    fs::remove_file(&receipt).unwrap();
    let other = check(
        &lab.input,
        &AtomicBool::new(false),
        Some("0000000000000001"),
    );
    assert!(other.passed, "{:?} {:?}", other.error, other.failures);
    assert!(!receipt.exists());
    let (_, counts) = lab.discover().unwrap();
    assert_eq!((counts.logs, counts.snapshots, counts.proofs), (1, 12, 1));
    assert_eq!(fs::read(&log).unwrap(), original);
    assert_eq!(lab.discover().unwrap().1.logs, 0);
    for _ in 0..2 {
        COUNTS.take();
        let recovered = check(&lab.input, &AtomicBool::new(false), Some(run));
        assert!(recovered.passed);
        assert_eq!(
            (
                COUNTS.get().logs,
                COUNTS.get().snapshots,
                COUNTS.get().proofs
            ),
            (1, 12, 1)
        );
    }
    // Same size, intact first and last records. Only the middle checksum fails.
    let mut changed = original;
    let pos = changed
        .iter()
        .enumerate()
        .filter(|(_, b)| **b == b'\n')
        .nth(4)
        .unwrap()
        .0;
    changed[pos + 3] = if changed[pos + 3] == b'0' { b'1' } else { b'0' };
    fs::write(log, &changed).unwrap();
    assert_eq!(lab.discover(), Err(Fault::InterruptedJournal));
    COUNTS.take();
    let r = check(&lab.input, &AtomicBool::new(false), Some(run));
    assert_eq!(r.error, Some(Fault::InterruptedJournal));
    assert_eq!(COUNTS.get().snapshots, 6);
    fs::remove_file(receipt).unwrap();
    assert_eq!(lab.discover(), Err(Fault::InterruptedJournal));
}

#[test]
fn incomplete_or_substituted_evidence_and_returned_work_fail_closed() {
    use std::os::unix::fs::symlink;
    for case in [
        "work",
        "index",
        "copy",
        "partial",
        "symlink",
        LOG,
        MARKER,
        receipt::NAME,
    ] {
        let mut lab = History::new(2, 4);
        lab.discover().unwrap();
        let base = lab.dir.path().join(SCOPE);
        let root = base.join("0000000000000000");
        let proof = root.join(receipt::NAME);
        match case {
            "work" => {
                mkdir(&root.join("work")).unwrap();
            }
            "index" => fs::write(base.join("scope"), b"[").unwrap(),
            "copy" => {
                fs::copy(base.join("0000000000000001").join(receipt::NAME), &proof).unwrap();
            }
            "partial" => fs::write(&proof, b"[").unwrap(),
            "symlink" => {
                fs::remove_file(&proof).unwrap();
                symlink(root.join(LOG), &proof).unwrap();
            }
            name => {
                let path = root.join(name);
                fs::rename(&path, root.join("previous")).unwrap();
                create(&path, &fs::read(root.join("previous")).unwrap()).unwrap();
            }
        }
        assert!(lab.discover().is_err(), "{case}");
        let r = check(
            &lab.input,
            &AtomicBool::new(false),
            Some("0000000000000000"),
        );
        assert!(!r.passed, "{case}");
        assert_eq!(root.join("work").exists(), case == "work");
        assert_eq!(fs::read_dir(&base).unwrap().count(), 3);
    }
}

// Exit only from a new copy of the unit-test executable. No unwinding, Drop,
// artificial unlock or fault switch in the production executable.
fn worker(root: &Path, point: &str) {
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .current_dir(root)
        .env("JOURNAL_TEST_POINT", point)
        .args(["--exact", "cluster::journal::tests::interruptions_leave_a_block_or_a_recoverable_release_under_lock"])
        .output()
        .unwrap();
    assert_eq!(
        child.status.code(),
        Some(86),
        "{point}: {}",
        String::from_utf8_lossy(&child.stdout)
    );
}

fn interruption_worker(point: String) -> ! {
    let root = std::env::current_dir().unwrap();
    assert!(root.starts_with(std::env::temp_dir()));
    FileId::private(&root, true).unwrap();
    let input = input(&root);
    STOP.set(Some(point.clone()));
    let r = check(&input, &AtomicBool::new(false), None);
    if point == "locked" && r.error == Some(Fault::ActiveOwner) {
        std::process::exit(86);
    }
    panic!("did not interrupt at {point}: {:?}", r.error);
}

#[test]
fn interruptions_leave_a_block_or_a_recoverable_release_under_lock() {
    if let Ok(point) = std::env::var("JOURNAL_TEST_POINT") {
        interruption_worker(point);
    }
    for point in [
        "before-intent",
        "after-intent",
        "after-pin-file",
        "after-pin",
        "before-remove",
        "after-remove",
        "after-remove-sync",
        "before-released",
        "after-released",
        "before-stage",
        "after-stage",
        "after-publish",
        "after-sync",
        "before-unpin",
        "after-unlink",
        "after-unpin",
    ] {
        let mut lab = History::new(0, 4);
        let parent = lab.dir.path();
        if point == "before-intent" {
            let lock = Scope::locate(&lab.input, parent, None, &mut lab.report, budget()).unwrap();
            worker(parent, "locked");
            drop(lock);
        }
        worker(parent, point);
        let root = fs::read_dir(parent.join(SCOPE))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.is_dir())
            .unwrap();
        let id = root.file_name().unwrap().to_str().unwrap();
        if point == "before-intent" {
            assert_eq!(lab.discover(), Err(Fault::InterruptedJournal));
            assert_eq!(
                check(&lab.input, &AtomicBool::new(false), Some(id)).error,
                Some(Fault::InterruptedJournal)
            );
            assert!(!root.join(receipt::NAME).exists());
            continue;
        }
        if matches!(point, "after-unlink" | "after-unpin") {
            assert_eq!(lab.discover().unwrap().1.logs, 0);
        } else {
            assert_eq!(lab.discover(), Err(Fault::PendingRecovery), "{point}");
        }
        for _ in 0..2 {
            let r = check(&lab.input, &AtomicBool::new(false), Some(id));
            assert!(r.passed, "{point} {:?} {:?}", r.error, r.failures);
            assert_eq!(r.cleanup, Cleanup::Released);
            assert!(root.join(receipt::NAME).is_file() && !root.join("work").exists());
            assert_eq!(lab.discover().unwrap().1.logs, 0);
        }
    }
}

#[test]
fn cancelled_or_interrupted_migration_preserves_the_original_chain() {
    for point in ["cancel", "after-stage", "after-publish", "after-sync"] {
        let mut lab = History::new(1, 10);
        let parent = lab.dir.path();
        let root = parent.join(SCOPE).join("0000000000000000");
        let log = root.join(LOG);
        let original = fs::read(&log).unwrap();
        if point == "cancel" {
            let flag = Arc::new(AtomicBool::new(false));
            CANCEL_STAGE.set(Some(flag.clone()));
            let report = check(&lab.input, &flag, None);
            assert_eq!(report.error, Some(Fault::Cancelled));
            assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        } else {
            worker(parent, point);
        }
        assert_eq!(fs::read_dir(parent.join(SCOPE)).unwrap().count(), 2);
        let (_, counts) = lab.discover().unwrap();
        assert_eq!(
            counts.logs,
            usize::from(matches!(point, "cancel" | "after-stage"))
        );
        assert_eq!(lab.discover().unwrap().1.logs, 0);
        assert_eq!(fs::read(log).unwrap(), original);
    }
}

#[test]
fn an_ambiguous_release_cannot_be_promoted_by_a_later_snapshot() {
    for conflict in [true, false] {
        let mut lab = History::new(0, 4);
        let mut j =
            Journal::open(&lab.input, lab.dir.path(), None, &mut lab.report, budget()).unwrap();
        j.scope_lock.unpin(&j.state.run).unwrap();
        let root = j.root.clone();
        if conflict {
            j.state.conflict = Some(Conflict::Ownership);
            j.record(Phase::Unresolved).unwrap();
            j.state.conflict = None;
            j.state.released = vec![Resource::Child, Resource::Directory];
        }
        j.record(Phase::Removing).unwrap();
        j.append_legacy(Phase::Released);
        drop(j);
        assert_eq!(lab.discover(), Err(Fault::UnverifiedHistory));
        assert_eq!(lab.discover(), Err(Fault::UnverifiedHistory));
        assert!(!root.join(receipt::NAME).exists());
    }
}
