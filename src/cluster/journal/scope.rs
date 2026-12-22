//! Locate original scopes by walking the resolved output, never the TOML path.
//! Only private, locked .etl-pg directories can authorize journal access.
use super::*;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    ancestors: Digest256,
    output: Digest256,
    branch: Digest256,
    // The existing prefix can extend past a previously selected scope.
    prefix: Option<(usize, Digest256)>,
}

fn hash(path: &Path) -> Digest256 {
    Digest256::of(path.as_os_str().as_encoded_bytes())
}

// Include the absolute location and every existing ancestor's device/inode.
// A renamed tree can retain all the same inodes.
fn ancestry(parent: &Path) -> Result<Digest256> {
    let mut path = PathBuf::new();
    let mut ids = Vec::new();
    for component in parent.components() {
        path.push(component);
        let m = path.symlink_metadata().map_err(|_| Fault::Directory)?;
        if !m.is_dir() {
            return Err(Fault::Directory);
        }
        ids.push(FileId::from(&m));
    }
    Ok(Digest256::of(
        &serde_json::to_vec(&(hash(parent), ids)).map_err(|_| Fault::Io)?,
    ))
}

impl Binding {
    fn new(parent: &Path, output: &Path) -> Result<Self> {
        let branch = output
            .strip_prefix(parent)
            .map_err(|_| Fault::Directory)?
            .components()
            .next()
            .ok_or(Fault::Directory)?;
        Ok(Self {
            ancestors: ancestry(parent)?,
            output: hash(output),
            branch: hash(&parent.join(branch)),
            prefix: None,
        })
    }
}

// A moved evidence directory cannot witness its own disappearance. This
// private, create-only witness can block a run. It cannot authorize cleanup.
// Its location is independent of HOME, TMPDIR, plan location and overrides.
fn witness_path(parent: &Path) -> PathBuf {
    Path::new("/tmp").join(format!(".etl-pg-{}-{}", uid(), hash(parent).hex()))
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Witness {
    version: V1,
    scope: FileId,
    ancestors: Digest256,
    run: String,
    owner: Digest256,
    file: FileId,
}

// Linux flock follows the open file description. Closing our descriptor
// alone can leave a concurrent child's pre-exec copy holding the lock.
struct DirectoryLock {
    file: File,
    held: bool,
}

impl DirectoryLock {
    fn acquire(file: File) -> Result<Self> {
        #[cfg(test)]
        if lock_tests::FAIL_LOCK.take() {
            return Err(Self::failure(fs::TryLockError::Error(
                io::ErrorKind::PermissionDenied.into(),
            )));
        }
        file.try_lock().map_err(Self::failure)?;
        let lock = Self { file, held: true };
        #[cfg(test)]
        lock_tests::capture(&lock.file);
        Ok(lock)
    }

    fn failure(error: fs::TryLockError) -> Fault {
        match error {
            fs::TryLockError::WouldBlock => Fault::ActiveOwner,
            fs::TryLockError::Error(e) => e.into(),
        }
    }

    fn unlock(&mut self) -> Result<()> {
        // Consume the authority even on error. Never retry a stale unlock.
        if std::mem::take(&mut self.held) {
            self.file.unlock()?;
            #[cfg(test)]
            if lock_tests::FAIL_UNLOCK.take() {
                return Err(Fault::Io);
            }
        }
        Ok(())
    }
}

impl Drop for DirectoryLock {
    fn drop(&mut self) {
        // Also covers validation failures before Scope exists and every
        // early return during discovery. File still closes on unlock error.
        let _ = self.unlock();
    }
}

pub(super) struct Scope {
    base: PathBuf,
    lock: DirectoryLock,
    id: FileId,
    pub(super) marker: FileId,
    pub(super) recovery: Option<Audit>,
    binding: Binding,
    levels: usize,
    prefix: Option<PathBuf>,
    witness: Option<Witness>,
}

fn read_witness(path: &Path) -> Result<Witness> {
    let id = FileId::private(path, false)?;
    let pin: Witness =
        serde_json::from_slice(&small_file(path, id)?).map_err(|_| Fault::AmbiguousScope)?;
    if pin.file != id {
        return Err(Fault::AmbiguousScope);
    }
    Ok(pin)
}

fn open_dir(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW).bits() as i32)
        .open(path)
        .map_err(|_| Fault::Directory)
}

fn allowed(input: &Resolved, parent: &Path) -> Result<()> {
    let base = parent.join(SCOPE);
    let pin = witness_path(parent);
    if input.bindir.as_ref().is_some_and(|p| {
        p.ends_with("postgresql/18/bin")
            && p.parent().is_some_and(|install| base.starts_with(install))
    }) || pin.starts_with(input.output())
        || input.output().starts_with(&pin)
        || base.starts_with(input.output())
        || input.output().starts_with(&base)
        || input
            .output()
            .components()
            .any(|c| c.as_os_str() == ".etl-performance-builds" || c.as_os_str() == SCOPE)
        || [
            Some(&input.checkout),
            input.bindir.as_ref(),
            input.extensions.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(|p| {
            base.starts_with(p) || p.starts_with(&base) || pin.starts_with(p) || p.starts_with(&pin)
        })
    {
        return Err(Fault::Directory);
    }
    Ok(())
}

struct History {
    plan: Digest256,
    binding: Option<Binding>,
    unresolved: bool,
}

impl Scope {
    fn open(input: &Resolved, parent: &Path, levels: usize, new: bool) -> Result<Self> {
        allowed(input, parent)?;
        let base = parent.join(SCOPE);
        let binding = Binding::new(parent, input.output())?;
        let id = if new {
            mkdir(&base)?
        } else {
            FileId::private(&base, true)?
        };
        let lock = DirectoryLock::acquire(open_dir(&base)?)?;
        if FileId::from(&lock.file.metadata()?) != id
            || ancestry(parent)? != binding.ancestors
            || FileId::private(&base, true)? != id
        {
            return Err(Fault::Directory);
        }
        let index = base.join("scope");
        let key = serde_json::to_vec(&(V1, id, uid())).map_err(|_| Fault::Io)?;
        if new {
            create(&index, &key)?;
            lock.file.sync_all()?;
            open_dir(parent)?.sync_all()?;
        }
        let marker = FileId::private(&index, false)?;
        if small_file(&index, marker)? != key {
            return Err(Fault::Directory);
        }
        let path = witness_path(parent);
        let witness = if absent(&path)? {
            None
        } else {
            let pin = read_witness(&path)?;
            if pin.scope != id
                || pin.ancestors != binding.ancestors
                || !valid_id(&pin.run)
                || absent(&base.join(&pin.run))?
            {
                return Err(Fault::AmbiguousScope);
            }
            Some(pin)
        };
        Ok(Self {
            base,
            lock,
            id,
            marker,
            recovery: None,
            binding,
            levels,
            prefix: None,
            witness,
        })
    }

    pub fn parent(&self) -> &Path {
        self.base.parent().expect("scope has a parent")
    }

    pub fn validate(&self) -> Result<()> {
        if ancestry(self.parent())? != self.binding.ancestors
            || FileId::private(&self.base, true)? != self.id
            || FileId::from(&self.lock.file.metadata()?) != self.id
            || FileId::private(&self.base.join("scope"), false)? != self.marker
        {
            return Err(Fault::Directory);
        }
        if let (Some(path), Some((_, expected))) = (&self.prefix, &self.binding.prefix)
            && ancestry(path)? != *expected
        {
            return Err(Fault::Directory);
        }
        let path = witness_path(self.parent());
        match &self.witness {
            Some(pin) if *pin == read_witness(&path)? => Ok(()),
            None if absent(&path)? => Ok(()),
            _ => Err(Fault::AmbiguousScope),
        }
    }

    pub fn id(&self) -> FileId {
        self.id
    }
    pub fn binding(&self) -> Binding {
        self.binding.clone()
    }
    pub fn sync(&self) -> Result<()> {
        self.lock.file.sync_all()?;
        Ok(())
    }

    pub(super) fn unlock(mut self) -> Result<()> {
        self.lock.unlock()
    }

    pub fn pin(&mut self, state: &State) -> Result<()> {
        self.validate()?;
        let owner = Digest256::of(state.token.as_bytes());
        if let Some(prior) = &self.witness {
            if prior.run != state.run || prior.owner != owner {
                return Err(Fault::AmbiguousScope);
            }
            return Ok(());
        }
        let path = witness_path(self.parent());
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        let pin = Witness {
            version: V1,
            scope: self.id,
            ancestors: self.binding.ancestors.clone(),
            run: state.run.clone(),
            owner,
            file: FileId::from(&file.metadata()?),
        };
        serde_json::to_writer(&mut file, &pin).map_err(|_| Fault::Io)?;
        file.sync_all()?;
        #[cfg(test)]
        tests::interrupt("after-pin-file");
        open_dir(Path::new("/tmp"))?.sync_all()?;
        self.witness = Some(pin);
        self.validate()
    }

    pub fn unpin(&mut self, run: &str) -> Result<()> {
        if self.witness.as_ref().is_some_and(|pin| pin.run == run) {
            self.validate()?;
            #[cfg(test)]
            tests::interrupt("before-unpin");
            #[cfg(test)]
            if lock_tests::FAIL_UNPIN.take() {
                return Err(Fault::Directory);
            }
            fs::remove_file(witness_path(self.parent()))?;
            #[cfg(test)]
            tests::interrupt("after-unlink");
            self.witness = None;
            open_dir(Path::new("/tmp"))?.sync_all()?;
        }
        Ok(())
    }

    fn inspect(
        &mut self,
        root: &Path,
        run: &str,
        recover: Option<&str>,
        budget: Budget<'_>,
    ) -> Result<History> {
        budget.check()?;
        let target = recover == Some(run);
        FileId::private(root, true)?;
        let pin = self.witness.as_ref().filter(|pin| pin.run == run);
        let cached = !absent(&root.join(receipt::NAME))?;
        if cached && pin.is_none() && !target {
            let proof = Receipt::load(root, self)?;
            return Ok(History {
                plan: proof.plan,
                binding: proof.binding,
                unresolved: false,
            });
        }
        let audit = read(root, self.id, budget)?;
        let state = &audit.state;
        if pin.is_some_and(|p| p.owner != Digest256::of(state.token.as_bytes()))
            || state
                .binding
                .as_ref()
                .is_some_and(|b| b.ancestors != self.binding.ancestors)
        {
            return Err(Fault::AmbiguousScope);
        }
        let released = state.phase == Phase::Released;
        if released {
            state.confirm_release()?;
            if !absent(&root.join("work"))? {
                return Err(Fault::Directory);
            }
            // Only migrate a fully audited, already inactive journal. A pin
            // can only be retired by explicit recovery under the chosen lock.
            if pin.is_none() && recover.is_none() {
                self.validate()?;
                Receipt::new(state, &audit.chain, audit.stamp, self)?.publish(
                    root,
                    &state.token,
                    budget,
                )?;
            }
        } else if cached {
            return Err(Fault::UnverifiedHistory);
        }
        let history = History {
            plan: state.plan.clone(),
            binding: state.binding.clone(),
            unresolved: pin.is_some() || !released,
        };
        if target {
            self.recovery = Some(audit);
        }
        Ok(history)
    }

    fn history(
        &mut self,
        input: &Resolved,
        levels: usize,
        recover: Option<&str>,
        report: &mut Report,
        budget: Budget<'_>,
    ) -> Result<Option<Vec<String>>> {
        let mut matched = false;
        let mut overlaps = self.levels == levels;
        let mut outstanding = Vec::new();
        for entry in fs::read_dir(&self.base)? {
            budget.check()?;
            let path = entry?.path();
            if path.ends_with("scope") {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| valid_id(n))
                .ok_or(Fault::Directory)?;
            let state = self
                .inspect(&path, name, recover, budget)
                .inspect_err(|_| {
                    report.cleanup = Cleanup::Unverified;
                    report.evidence_parent_levels = vec![self.levels];
                    report.run_id = Some(name.into());
                    report.evidence = Some(Path::new(SCOPE).join(name));
                })?;
            budget.check()?;
            let unresolved = state.unresolved;
            if let Some(b) = &state.binding
                && b.ancestors != self.binding.ancestors
            {
                return Err(Fault::AmbiguousScope);
            }
            let same = state.plan == *input.plan().digest()
                || state
                    .binding
                    .as_ref()
                    .is_some_and(|b| b.output == self.binding.output);
            if same
                && unresolved
                && let Some((level, expected)) =
                    state.binding.as_ref().and_then(|b| b.prefix.as_ref())
            {
                let prefix = input
                    .output()
                    .ancestors()
                    .nth(*level)
                    .ok_or(Fault::AmbiguousScope)?;
                if ancestry(prefix)? != *expected {
                    return Err(Fault::AmbiguousScope);
                }
            }
            // Old records had no output key. An unresolved legacy run in
            // an ancestor cannot safely be excluded by plan hash alone.
            if unresolved {
                overlaps |= state
                    .binding
                    .as_ref()
                    .is_none_or(|b| b.branch == self.binding.branch);
                outstanding.push(name.to_owned());
            }
            matched |= same || recover == Some(name);
        }
        // Once the requested output belongs to this scope every pending
        // run in it must block reuse, even if its own output is different.
        if matched || (overlaps && !outstanding.is_empty()) {
            Ok(Some(outstanding))
        } else {
            Ok(None)
        }
    }

    pub fn locate(
        input: &Resolved,
        nearest: &Path,
        recover: Option<&str>,
        report: &mut Report,
        budget: Budget<'_>,
    ) -> Result<Self> {
        budget.check()?;
        allowed(input, nearest)?;
        let temp = Path::new("/tmp").symlink_metadata()?;
        if !temp.is_dir() || temp.mode() & 0o1000 == 0 {
            return Err(Fault::Directory);
        }
        let parents: Vec<_> = input.output().ancestors().enumerate().skip(1).collect();
        let levels = parents
            .iter()
            .find(|(_, p)| *p == nearest)
            .ok_or(Fault::Directory)?
            .0;
        let before = ancestry(nearest)?;
        let mut held = Vec::new();
        // Nonblocking locks, always from the filesystem root toward the leaf.
        // Look for displaced scopes even along the still missing suffix.
        for &(level, parent) in parents.iter().rev() {
            budget.check()?;
            if level >= levels && !absent(&parent.join(SCOPE))? {
                report.evidence_parent_levels.push(level);
                held.push(Scope::open(input, parent, level, false)?);
            } else if !absent(&witness_path(parent))? {
                report.evidence_parent_levels.push(level);
                report.cleanup = Cleanup::Unverified;
                return Err(Fault::AmbiguousScope);
            }
        }

        let mut candidates = Vec::new();
        let mut pending = Vec::new();
        for (i, h) in held.iter_mut().enumerate() {
            budget.check()?;
            if let Some(outstanding) = h.history(input, levels, recover, report, budget)? {
                candidates.push(i);
                pending.extend(outstanding);
            }
        }
        if candidates.len() > 1 || pending.len() > 1 {
            report.cleanup = Cleanup::Unverified;
            return Err(Fault::AmbiguousScope);
        }
        let selected = if let Some(&i) = candidates.first() {
            i
        } else if recover.is_some() {
            return Err(Fault::Directory);
        } else if let Some(i) = held.iter().position(|h| h.levels == levels) {
            i
        } else {
            // Publish the directory before the last discovery pass. Concurrent
            // creators must either see this lock or fail the prefix recheck.
            if ancestry(nearest)? != before
                || crate::local::check_paths(input).map_err(|_| Fault::Directory)? != nearest
            {
                return Err(Fault::Directory);
            }
            budget.check()?;
            report.evidence_parent_levels.push(levels);
            held.push(Scope::open(input, nearest, levels, true)?);
            held.len() - 1
        };
        for scope in &held {
            budget.check()?;
            scope.validate()?;
        }
        let now = if recover.is_some() {
            crate::local::recovery_parent(input)
        } else {
            crate::local::check_paths(input)
        };
        if ancestry(nearest)? != before || now.map_err(|_| Fault::Directory)? != nearest {
            return Err(Fault::Directory);
        }
        for &(level, path) in &parents {
            budget.check()?;
            if level >= levels
                && !absent(&path.join(SCOPE))?
                && !held.iter().any(|h| h.levels == level)
            {
                return Err(Fault::AmbiguousScope);
            }
        }
        report.evidence_parent_levels = vec![held[selected].levels];
        if let Some(run) = pending.first()
            && Some(run.as_str()) != recover
        {
            report.evidence = Some(Path::new(SCOPE).join(run));
            report.run_id = Some(run.clone());
            report.cleanup = Cleanup::Unverified;
            return Err(Fault::PendingRecovery);
        }
        // Retain the exclusive lock on the unique relevant scope through the
        // final synced record. Unrelated ancestors no longer need to be held.
        let mut scope = held.swap_remove(selected);
        for other in held {
            other.unlock()?;
        }
        if scope.parent() != nearest {
            scope.binding.prefix = Some((levels, before));
            scope.prefix = Some(nearest.to_owned());
        }
        budget.check()?;
        Ok(scope)
    }
}

#[cfg(test)]
mod lock_tests {
    use super::*;
    use crate::cluster::tests::{CANCEL_AT, input};
    use std::cell::Cell;

    thread_local! {
        static KEEP_COPY: Cell<bool> = const { Cell::new(false) };
        static COPY: Cell<Option<File>> = const { Cell::new(None) };
        pub(super) static FAIL_LOCK: Cell<bool> = const { Cell::new(false) };
        pub(super) static FAIL_UNPIN: Cell<bool> = const { Cell::new(false) };
        pub(super) static FAIL_UNLOCK: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) fn capture(file: &File) {
        if KEEP_COPY.take() {
            COPY.set(Some(file.try_clone().unwrap()));
        }
    }

    #[test]
    fn a_duplicate_cannot_extend_the_scope_or_unlock_its_successor() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let input = input(root);
        let acquire = || Scope::open(&input, root, 1, false);
        let first = Scope::open(&input, root, 1, true).unwrap();
        // Same open file description, as with a child between fork and exec.
        let inherited = first.lock.file.try_clone().unwrap();
        assert!(matches!(acquire(), Err(Fault::ActiveOwner)));
        drop(first);
        let second = acquire().unwrap();
        drop(inherited);
        assert!(matches!(acquire(), Err(Fault::ActiveOwner)));
        drop(second);
        assert!(acquire().is_ok());
    }

    #[test]
    fn invalid_index_releases_the_lock_before_scope_construction() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let input = input(root);
        Scope::open(&input, root, 1, true)
            .unwrap()
            .unlock()
            .unwrap();
        let index = root.join(SCOPE).join("scope");
        let original = fs::read(&index).unwrap();
        fs::write(&index, b"invalid").unwrap();
        KEEP_COPY.set(true);
        assert!(matches!(
            Scope::open(&input, root, 1, false),
            Err(Fault::Directory)
        ));
        let copy = COPY.take().unwrap();
        fs::write(&index, original).unwrap();
        let second = Scope::open(&input, root, 1, false).unwrap();
        drop(copy);
        assert!(matches!(
            Scope::open(&input, root, 1, false),
            Err(Fault::ActiveOwner)
        ));
        second.unlock().unwrap();
    }

    #[test]
    fn only_the_selected_lock_survives_discovery_and_covers_publication() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let child = root.join("child");
        fs::create_dir(&child).unwrap();
        let input = input(&child);
        let mut report = check(&input, &AtomicBool::new(true), None);
        let budget = Budget {
            deadline: Instant::now() + Duration::from_secs(10),
            cancel: None,
        };
        Scope::open(&input, root, 2, true)
            .unwrap()
            .unlock()
            .unwrap();
        KEEP_COPY.set(true);
        let mut journal = Journal::open(&input, &child, None, &mut report, budget).unwrap();
        let ancestor = COPY.take().unwrap();
        assert_eq!(
            FileId::from(&ancestor.metadata().unwrap()),
            FileId::private(&root.join(SCOPE), true).unwrap()
        );
        Scope::open(&input, root, 2, false)
            .unwrap()
            .unlock()
            .unwrap();
        let selected = journal.scope_lock.lock.file.try_clone().unwrap();
        let contend = || Scope::open(&input, &child, 1, false);
        assert!(matches!(contend(), Err(Fault::ActiveOwner)));
        journal.state.released = vec![Resource::Child, Resource::Directory];
        journal.record(Phase::Removing).unwrap();
        journal.release(budget.deadline).unwrap();
        assert!(journal.root.join(receipt::NAME).is_file());
        assert!(!witness_path(&child).exists());
        assert!(matches!(contend(), Err(Fault::ActiveOwner)));
        journal.close().unwrap();
        let next = contend().unwrap();
        drop((ancestor, selected));
        assert!(matches!(contend(), Err(Fault::ActiveOwner)));
        next.unlock().unwrap();
    }

    #[test]
    fn system_errors_are_distinct_from_contention() {
        assert_eq!(
            DirectoryLock::failure(fs::TryLockError::WouldBlock),
            Fault::ActiveOwner
        );
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let input = input(root);
        let refused = |expected| {
            let denied = check(&input, &AtomicBool::new(false), None);
            assert_eq!(denied.error, Some(expected));
            assert_eq!(denied.cleanup, Cleanup::Unverified);
            assert!(denied.run_id.is_none() && denied.native.is_none());
            assert_eq!(denied.exit_code(), 3);
            assert!(denied.finalization_error.is_none());
            assert_eq!(journals(root), 0);
            assert!(!witness_path(root).exists());
        };
        let owner = Scope::open(&input, root, 1, true).unwrap();
        refused(Fault::ActiveOwner);
        assert!(matches!(
            Scope::open(&input, root, 1, false),
            Err(Fault::ActiveOwner)
        ));
        owner.unlock().unwrap();
        FAIL_LOCK.set(true);
        refused(Fault::Io);
        Scope::open(&input, root, 1, false)
            .unwrap()
            .unlock()
            .unwrap();
    }

    fn journals(root: &Path) -> usize {
        fs::read_dir(root.join(SCOPE))
            .unwrap()
            .filter(|entry| entry.as_ref().unwrap().path().join(LOG).is_file())
            .count()
    }

    fn evidence(run: &Path) -> [(FileId, Stamp, Digest256); 2] {
        [LOG, receipt::NAME].map(|name| {
            let path = run.join(name);
            let m = path.symlink_metadata().unwrap();
            (
                FileId::from(&m),
                Stamp::from(&m),
                Digest256::of(&fs::read(path).unwrap()),
            )
        })
    }

    fn late_error(report: &Report) -> serde_json::Value {
        assert_eq!(report.exit_code(), 3);
        assert_eq!(report.cleanup, Cleanup::Released);
        assert!(report.failures.is_empty());
        assert!(report.summary().contains("Cleanup Released"));
        assert!(
            report
                .summary()
                .contains("Supervisor finalization failed (scope unlock) · Io")
        );
        let json = serde_json::to_value(report).unwrap();
        assert_eq!(json["cleanup"], "released");
        assert_eq!(json["finalization_error"], "io");
        assert_eq!(json["passed"], false);
        assert_eq!(json["benchmark_sample"], false);
        json
    }

    #[test]
    fn unlock_failure_preserves_cancellation_and_durable_release() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let input = input(root);
        CANCEL_AT.set(Some(Phase::Private));
        FAIL_UNLOCK.set(true);
        let report = check(&input, &AtomicBool::new(false), None);
        CANCEL_AT.set(None);
        assert_eq!(report.error, Some(Fault::Cancelled));
        assert!(!report.passed && !report.benchmark_sample);
        let run = root.join(report.evidence.as_ref().unwrap());
        let original = evidence(&run);
        assert!(report.native.is_none() && !run.join("work").exists());
        assert_eq!(journals(root), 1);
        assert!(!witness_path(root).exists());
        // FAIL_UNLOCK fires after the kernel released the lock. Check the
        // actual lock and attempt normal acquisition before any recovery.
        Scope::open(&input, root, 1, false)
            .unwrap()
            .unlock()
            .unwrap();
        let next = check(&input, &AtomicBool::new(false), None);
        assert!(next.run_id.is_some() && next.run_id != report.run_id);
        assert_eq!(next.error, Some(Fault::MissingTool));
        assert!(next.native.is_some());
        assert_eq!(next.cleanup, Cleanup::Released);
        assert_eq!(journals(root), 2);
        assert!(!witness_path(root).exists());
        assert!(original == evidence(&run));
        let json = late_error(&report);
        assert_eq!(json["execution"], "cancelled");
        assert_eq!(json["error"], "cancelled");
        assert!(report.summary().contains("Cancelled"));
        for _ in 0..2 {
            let retry = check(&input, &AtomicBool::new(false), report.run_id.as_deref());
            assert!(retry.passed);
            assert_eq!(retry.exit_code(), 0);
            assert_eq!(retry.original_error, Some(Fault::Cancelled));
            assert!(!retry.summary().contains("finalization"));
            assert!(
                serde_json::to_value(&retry)
                    .unwrap()
                    .get("finalization_error")
                    .is_none()
            );
            assert_eq!(journals(root), 2);
            assert!(original == evidence(&run));
        }
    }

    #[test]
    fn finalization_alone_fails_an_otherwise_successful_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let input = input(root);
        let cancel = AtomicBool::new(false);
        let first = check(&input, &cancel, None);
        assert_eq!(first.error, Some(Fault::MissingTool));
        let run = root.join(first.evidence.unwrap());
        let original = evidence(&run);
        FAIL_UNLOCK.set(true);
        let recovery = check(&input, &cancel, first.run_id.as_deref());
        let json = late_error(&recovery);
        assert_eq!(json["execution"], "succeeded");
        assert!(json["error"].is_null());
        assert_eq!(json["original_error"], "missing_tool");
        assert!(recovery.summary().contains("Succeeded"));
        let next = check(&input, &cancel, None);
        assert_eq!(next.error, Some(Fault::MissingTool));
        assert_ne!(next.run_id, first.run_id);
        assert_eq!(journals(root), 2);
        assert!(original == evidence(&run));
    }

    #[test]
    fn failed_witness_removal_and_unlock_still_block_reuse() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let input = input(root);
        let cancel = AtomicBool::new(false);
        FAIL_UNPIN.set(true);
        FAIL_UNLOCK.set(true);
        let first = check(&input, &cancel, None);
        let run = root.join(first.evidence.as_ref().unwrap());
        // Even a published receipt cannot clear a remaining witness.
        let original = evidence(&run);
        let blocked = check(&input, &cancel, None);
        let pin = read_witness(&witness_path(root)).unwrap();
        let recovery = check(&input, &cancel, first.run_id.as_deref());
        assert!(recovery.passed && !witness_path(root).exists());
        assert_eq!(first.error, Some(Fault::MissingTool));
        assert_eq!(first.exit_code(), 3);
        assert!(!first.passed);
        let json = serde_json::to_value(&first).unwrap();
        assert_eq!(json["cleanup"]["failed"]["first"], "directory");
        assert_eq!(
            json["failures"],
            serde_json::json!([
                {"resource":"directory","cause":"directory"},
                {"resource":"directory","cause":"io"}
            ])
        );
        assert_eq!(json["finalization_error"], "io");
        assert_eq!(blocked.error, Some(Fault::PendingRecovery));
        assert_eq!(blocked.cleanup, Cleanup::Unverified);
        assert_eq!(blocked.run_id, first.run_id);
        assert_eq!(blocked.run_id, Some(pin.run));
        assert!(blocked.native.is_none());
        assert_eq!(journals(root), 1);
        assert!(original == evidence(&run));
    }
}
