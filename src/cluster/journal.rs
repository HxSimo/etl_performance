//! The private scope lock serializes acquisition and recovery. Each synced
//! line commits one complete snapshot, chained to the preceding exact bytes.
use super::*;
mod receipt;
mod scope;
#[cfg(test)]
mod tests;
use process::Process;
use receipt::{Receipt, Stamp};
use scope::Scope;
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
        net::UnixListener,
    },
};

pub(super) fn uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FileId {
    dev: u64,
    ino: u64,
}
impl FileId {
    pub fn from(m: &fs::Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
        }
    }
    fn private(path: &Path, dir: bool) -> Result<Self> {
        let m = path.symlink_metadata().map_err(|_| Fault::Directory)?;
        if m.uid() != uid()
            || m.mode() & 0o7777 != if dir { 0o700 } else { 0o600 }
            || (if dir {
                !m.is_dir()
            } else {
                !m.is_file() || m.nlink() != 1
            })
        {
            return Err(Fault::Directory);
        }
        Ok(Self::from(&m))
    }
}

pub(super) fn random() -> Result<String> {
    let mut bytes = [0; 32];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(Digest256::of(&bytes).hex().to_owned())
}
fn mkdir(path: &Path) -> Result<FileId> {
    fs::DirBuilder::new()
        .mode(0o700)
        .create(path)
        .map_err(|_| Fault::Directory)?;
    FileId::private(path, true)
}
fn create(path: &Path, data: &[u8]) -> Result<FileId> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    FileId::private(path, false)
}
fn valid_id(id: &str) -> bool {
    id.len() == 16
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    Intent,
    Prepare,
    Private,
    Init,
    Launch,
    Waiting,
    Inspect,
    Verified,
    Releasing,
    Removing,
    Released,
    Unresolved,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    version: V1,
    pub run: String,
    plan: Digest256,
    uid: u32,
    owner: Process,
    scope: FileId,
    root: FileId,
    journal: FileId,
    marker: FileId,
    pub token: String,
    pub phase: Phase,
    work: Option<FileId>,
    entries: BTreeMap<String, FileId>,
    pending_entry: Option<String>,
    pub released: Vec<Resource>,
    pub port: u16,
    pub native: Option<native::Evidence>,
    pub compose: Option<compose::Evidence>,
    pub helper: Option<Process>,
    pub helper_intent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<Process>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub driver_intent: bool,
    pub server: Option<sql::Server>,
    // Omit absent additions so earlier v1 snapshots still hash identically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<sql::Stamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<Conflict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<FileId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binding: Option<scope::Binding>,
    pub primary: Option<Fault>,
    pub failures: Vec<Failure>,
}

pub(super) struct Journal {
    scope_lock: Scope,
    file: File,
    chain: Digest256,
    stamp: Stamp,
    pub root: PathBuf,
    pub work: PathBuf,
    pub state: State,
}

const MAX_LOG: u64 = 64 * 1024 * 1024;
// Stop starting helpers before the reader limit. Release still needs space
// for repeated identity checks, Docker inspections and the final record.
const SHUTDOWN_RESERVE: u64 = 4 * 1024 * 1024;

const SCOPE: &str = ".etl-pg";
const LOG: &str = "journal.jsonl";
const MARKER: &str = "owner";

fn digest(state: &State) -> Result<Digest256> {
    Ok(Digest256::of(
        &serde_json::to_vec(state).map_err(|_| Fault::Io)?,
    ))
}

fn open_private(path: &Path, id: FileId) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    if FileId::from(&file.metadata()?) != id {
        return Err(Fault::Directory);
    }
    Ok(file)
}

fn small_file(path: &Path, id: FileId) -> Result<Vec<u8>> {
    let file = open_private(path, id)?;
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err(Fault::Directory);
    }
    #[cfg(test)]
    tests::count(|c| c.small_bytes += bytes.len());
    Ok(bytes)
}

struct Audit {
    state: State,
    chain: Digest256,
    stamp: Stamp,
}

fn read(root: &Path, scope: FileId, budget: Budget<'_>) -> Result<Audit> {
    budget.check()?;
    let dir = FileId::private(root, true)?;
    let path = root.join(LOG);
    let id = FileId::private(&path, false)?;
    let mut chain = Digest256::of(b"etl-pg-v1");
    let mut last: Option<State> = None;
    let file = open_private(&path, id)?;
    #[cfg(test)]
    tests::count(|c| c.logs += 1);
    let stamp = Stamp::from(&file.metadata()?);
    if stamp.len > MAX_LOG {
        return Err(Fault::InterruptedJournal);
    }
    let marker = FileId::private(&root.join(MARKER), false)?;
    let token = small_file(&root.join(MARKER), marker)?;
    let mut reader = BufReader::new(file.take(stamp.len));
    let mut line = Vec::new();
    let mut conflict = false;
    loop {
        budget.check()?;
        line.clear();
        // Keep checking even for a torn record with no newline.
        while reader
            .by_ref()
            .take(64 * 1024)
            .read_until(b'\n', &mut line)?
            > 0
        {
            budget.check()?;
            if line.ends_with(b"\n") {
                break;
            }
        }
        if line.is_empty() {
            break;
        }
        #[cfg(test)]
        tests::count(|c| {
            c.log_bytes += line.len();
            c.snapshots += 1;
        });
        let (hash, checksum, state): (Digest256, Digest256, State) =
            serde_json::from_slice(&line).map_err(|_| Fault::InterruptedJournal)?;
        if !line.ends_with(b"\n")
            || hash != chain
            || checksum != digest(&state)?
            || state.root != dir
            || state.scope != scope
            || state.journal != id
            || state.uid != uid()
            || !valid_id(&state.run)
            || !root.ends_with(&state.run)
            || state.marker != marker
            || state.token.len() != 64
            || token != state.token.as_bytes()
        {
            return Err(Fault::InterruptedJournal);
        }
        // Before separate conflict records, an identity failure on the final
        // inspection could be followed by destruction and even a later
        // "released" snapshot. Absence can no longer resolve that ambiguity.
        if state.reference.is_none()
            && state.server.is_some()
            && state.released.contains(&Resource::Cluster)
            && state
                .failures
                .iter()
                .any(|f| f.resource == Resource::Slots && f.cause == Fault::Identity)
        {
            return Err(Fault::UnverifiedHistory);
        }
        if (last.is_none() && state.phase != Phase::Intent)
            || (conflict && state.conflict.is_none())
            || last.as_ref().is_some_and(|prior| {
                prior.phase == Phase::Released
                    || prior.plan != state.plan
                    || prior.owner != state.owner
                    || prior.binding != state.binding
                    || (prior.reference.is_some() && prior.reference != state.reference)
                    || (prior.server.is_some() && prior.server != state.server)
            })
            || (state.phase == Phase::Released
                && last
                    .as_ref()
                    .is_none_or(|prior| prior.phase != Phase::Removing))
        {
            return Err(Fault::UnverifiedHistory);
        }
        conflict |= state.conflict.is_some();
        chain = Digest256::of(&line);
        last = Some(state);
    }
    let state = last.ok_or(Fault::InterruptedJournal)?;
    if reader.get_ref().limit() != 0
        || stamp != Stamp::from(&reader.get_ref().get_ref().metadata()?)
        || FileId::private(&path, false)? != id
        || FileId::private(&root.join(MARKER), false)? != marker
        || small_file(&root.join(MARKER), marker)? != token
        || FileId::private(root, true)? != dir
    {
        return Err(Fault::InterruptedJournal);
    }
    budget.check()?;
    Ok(Audit {
        state,
        chain,
        stamp,
    })
}

impl Journal {
    pub fn driver_password(&self) -> Result<String> {
        self.validate()?;
        let id = *self.state.entries.get("pass").ok_or(Fault::Directory)?;
        let bytes = small_file(&self.work.join("pass"), id)?;
        let password = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| s.strip_suffix('\n'))
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or(Fault::Identity)?;
        Ok(password.to_owned())
    }

    pub fn close(self) -> Result<()> {
        self.scope_lock.unlock()
    }

    pub fn open(
        input: &Resolved,
        parent: &Path,
        recover: Option<&str>,
        report: &mut Report,
        budget: Budget<'_>,
    ) -> Result<Self> {
        if recover.is_some_and(|s| !valid_id(s)) {
            return Err(Fault::Identity);
        }
        let mut scope_lock =
            Scope::locate(input, parent, recover, report, budget).inspect_err(|_| {
                if !report.evidence_parent_levels.is_empty() {
                    report.cleanup = Cleanup::Unverified;
                    report.evidence.get_or_insert_with(|| PathBuf::from(SCOPE));
                }
            })?;
        budget.check()?;
        // The first audit may have published receipts on a different
        // filesystem or consumed some of the initial free space.
        if recover.is_none() {
            report.storage.observe(free(scope_lock.parent()))?;
        }
        let base = scope_lock.parent().join(SCOPE);
        let scope = scope_lock.id();
        let run = match recover {
            Some(id) => id.to_owned(),
            None => random()?[..16].to_owned(),
        };
        let root = base.join(&run);
        let work = root.join("work");
        if recover.is_some() {
            report.evidence = Some(Path::new(SCOPE).join(&run));
            report.run_id = Some(run.clone());
        }
        let path = root.join(LOG);
        let (state, chain, audited) = if recover.is_some() {
            let Audit {
                state,
                chain,
                stamp,
            } = scope_lock.recovery.take().ok_or(Fault::Directory)?;
            if state.plan != *input.plan().digest() {
                return Err(Fault::Identity);
            }
            if state.phase != Phase::Released && state.owner.alive()? {
                return Err(Fault::ActiveOwner);
            }
            // A crash during first inspection can lose the SQL observation.
            // Never install a fresh baseline on recovery or promote an old
            // seconds-only server. Existing conflicts retain their own path.
            if state.phase != Phase::Released
                && state.conflict.is_none()
                && match &state.server {
                    Some(server) => !server.complete() || state.reference.is_none(),
                    None => {
                        state.reference.is_some()
                            || matches!(state.phase, Phase::Inspect | Phase::Verified)
                    }
                }
            {
                return Err(Fault::UnverifiedHistory);
            }
            budget.check()?;
            (state, chain, Some(stamp))
        } else {
            #[cfg(test)]
            let budget = tests::before_allocation(budget);
            budget.check()?;
            // Once allocated, commit intent and pin even on cancellation.
            // Lease::release then owns cleanup with a fresh grace period.
            let directory = mkdir(&root)?;
            report.evidence = Some(Path::new(SCOPE).join(&run));
            report.run_id = Some(run.clone());
            report.cleanup = Cleanup::Unverified;
            let token = random()?;
            let marker = create(&root.join(MARKER), token.as_bytes())?;
            let journal = create(&path, b"")?;
            File::open(&root)?.sync_all()?;
            scope_lock.sync()?;
            (
                State {
                    version: V1,
                    run,
                    plan: input.plan().digest().clone(),
                    uid: uid(),
                    owner: Process::current()?,
                    scope,
                    root: directory,
                    journal,
                    marker,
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
                    binding: Some(scope_lock.binding()),
                    primary: None,
                    failures: vec![],
                },
                Digest256::of(b"etl-pg-v1"),
                None,
            )
        };
        let file = OpenOptions::new()
            .append(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(path)?;
        let stamp = Stamp::from(&file.metadata()?);
        if audited.map_or(stamp.len != 0, |prior| stamp != prior) {
            return Err(Fault::InterruptedJournal);
        }
        let mut j = Self {
            stamp,
            scope_lock,
            file,
            root,
            work,
            state,
            chain,
        };
        j.validate()?;
        if recover.is_none() {
            #[cfg(test)]
            tests::interrupt("before-intent");
            j.record(Phase::Intent)?;
            #[cfg(test)]
            tests::interrupt("after-intent");
        }
        if j.state.phase != Phase::Released {
            j.scope_lock.pin(&j.state)?;
            #[cfg(test)]
            tests::interrupt("after-pin");
        }
        Ok(j)
    }

    fn route_id(&self) -> Result<FileId> {
        let m = self.work.join("socket/.s.PGSQL.5432").symlink_metadata()?;
        if !m.file_type().is_socket() || m.uid() != uid() || m.nlink() != 1 {
            return Err(Fault::Directory);
        }
        Ok(FileId::from(&m))
    }

    pub fn has_socket_dir(&self) -> bool {
        self.state.entries.contains_key("socket")
    }

    pub fn bind_route(&mut self) -> Result<UnixListener> {
        self.validate()?;
        self.state.pending_entry = Some("socket/.s.PGSQL.5432".into());
        self.record(self.state.phase)?;
        let listener = UnixListener::bind(self.work.join("socket/.s.PGSQL.5432"))
            .map_err(|_| Fault::Directory)?;
        self.state.route = Some(self.route_id()?);
        self.state.pending_entry = None;
        self.record(self.state.phase)?;
        listener.set_nonblocking(true)?;
        Ok(listener)
    }

    pub fn validate(&self) -> Result<()> {
        let s = &self.state;
        self.scope_lock.validate()?;
        let file = self.file.metadata()?;
        if Stamp::from(&file) != self.stamp {
            return Err(Fault::InterruptedJournal);
        }
        if self.root.canonicalize()? != self.root
            || FileId::private(self.root.parent().ok_or(Fault::Directory)?, true)? != s.scope
            || FileId::private(&self.root, true)? != s.root
            || FileId::private(&self.root.join(LOG), false)? != s.journal
            || FileId::from(&file) != s.journal
            || FileId::private(&self.root.join(MARKER), false)? != s.marker
            || small_file(&self.root.join(MARKER), s.marker)? != s.token.as_bytes()
        {
            return Err(Fault::Directory);
        }
        match s.work {
            Some(id) => {
                if absent(&self.work)? && s.phase == Phase::Removing {
                    return Ok(());
                }
                if FileId::private(&self.work, true)? != id {
                    return Err(Fault::Directory);
                }
                for (name, expected) in &s.entries {
                    if !matches!(
                        name.as_str(),
                        "token" | "data" | "socket" | "pass" | "pgpass" | "compose.json"
                    ) || FileId::private(
                        &self.work.join(name),
                        matches!(name.as_str(), "data" | "socket"),
                    )? != *expected
                    {
                        return Err(Fault::Directory);
                    }
                }
                if let Some(id) = s.route
                    && self.route_id()? != id
                {
                    return Err(Fault::Directory);
                }
                if fs::read(self.work.join("token"))? != s.token.as_bytes() {
                    return Err(Fault::Identity);
                }
            }
            None if !absent(&self.work)? => return Err(Fault::Directory),
            None => (),
        }
        Ok(())
    }

    pub fn record(&mut self, phase: Phase) -> Result<()> {
        self.validate()?;
        if self.state.phase == Phase::Released {
            return Err(Fault::UnverifiedHistory);
        }
        self.state.phase = phase;
        if phase == Phase::Released {
            self.state.confirm_release()?;
            #[cfg(test)]
            tests::interrupt("before-released");
        }
        let mut line = serde_json::to_vec(&(&self.chain, digest(&self.state)?, &self.state))
            .map_err(|_| Fault::Io)?;
        line.push(b'\n');
        let limit = match phase {
            Phase::Releasing | Phase::Removing | Phase::Unresolved | Phase::Released => MAX_LOG,
            _ => MAX_LOG - SHUTDOWN_RESERVE,
        };
        let end = self
            .stamp
            .len
            .checked_add(line.len() as u64)
            .filter(|&n| n <= limit)
            .ok_or(Fault::JournalFull)?;
        self.file.write_all(&line)?;
        self.file.sync_data()?;
        self.stamp = Stamp::from(&self.file.metadata()?);
        if self.stamp.len != end {
            return Err(Fault::InterruptedJournal);
        }
        self.chain = Digest256::of(&line);
        Ok(())
    }

    pub fn release(&mut self, deadline: Instant) -> Result<()> {
        let budget = Budget {
            deadline,
            cancel: None,
        };
        budget.check()?;
        match self.state.phase {
            Phase::Released => (), // An explicitly audited retry.
            Phase::Removing => {
                self.record(Phase::Released)?;
                #[cfg(test)]
                tests::interrupt("after-released");
            }
            _ => return Err(Fault::UnverifiedHistory),
        }
        self.validate()?;
        let proof = Receipt::new(&self.state, &self.chain, self.stamp, &self.scope_lock)?;
        proof.publish(&self.root, &self.state.token, budget)?;
        self.validate()?;
        budget.check()?;
        self.scope_lock.unpin(&self.state.run)?;
        #[cfg(test)]
        tests::interrupt("after-unpin");
        Ok(())
    }

    pub fn create_work(&mut self) -> Result<()> {
        self.state.work = Some(mkdir(&self.work)?);
        self.add("token", self.state.token.clone().as_bytes())?;
        File::open(&self.root)?.sync_all()?;
        self.record(Phase::Private)
    }

    pub fn add(&mut self, name: &str, data: &[u8]) -> Result<()> {
        if name != "token" {
            self.state.pending_entry = Some(name.into());
            self.record(self.state.phase)?;
        }
        let path = self.work.join(name);
        let id = if matches!(name, "data" | "socket") {
            mkdir(&path)?
        } else {
            create(&path, data)?
        };
        self.state.entries.insert(name.to_owned(), id);
        self.state.pending_entry = None;
        File::open(&self.work)?.sync_all()?;
        self.record(self.state.phase)
    }

    pub fn remove_work(&mut self, deadline: Instant) -> Result<()> {
        let budget = Budget {
            deadline,
            cancel: None,
        };
        budget.check()?;
        self.validate()?;
        if self.state.work.is_some() && !absent(&self.work)? {
            for entry in fs::read_dir(&self.work)? {
                budget.check()?;
                let name = entry?.file_name();
                if !self
                    .state
                    .entries
                    .contains_key(name.to_str().ok_or(Fault::Directory)?)
                {
                    return Err(Fault::Directory);
                }
            }
            check_tree(&self.work, self.state.root.dev, deadline, self.state.route)?;
            self.validate()?;
            budget.check()?;
            #[cfg(test)]
            tests::interrupt("before-remove");
            fs::remove_dir_all(&self.work)?;
            #[cfg(test)]
            tests::interrupt("after-remove");
            File::open(&self.root)?.sync_all()?;
            #[cfg(test)]
            tests::interrupt("after-remove-sync");
        }
        if !absent(&self.work)? {
            return Err(Fault::Directory);
        }
        self.state.work = None;
        self.state.pending_entry = None;
        self.state.entries.clear();
        Ok(())
    }
}

pub(super) fn absent(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Ok(_) => Ok(false),
        Err(_) => Err(Fault::Directory),
    }
}

fn check_tree(path: &Path, dev: u64, deadline: Instant, route: Option<FileId>) -> Result<()> {
    for entry in fs::read_dir(path)? {
        if Instant::now() >= deadline {
            return Err(Fault::Deadline);
        }
        let entry = entry?;
        let m = entry.metadata()?;
        if m.file_type().is_socket() && route == Some(FileId::from(&m)) && m.nlink() == 1 {
            continue;
        }
        if m.dev() != dev || m.uid() != uid() || !(m.is_dir() || (m.is_file() && m.nlink() == 1)) {
            return Err(Fault::Directory);
        }
        if m.is_dir() {
            check_tree(&entry.path(), dev, deadline, route)?
        }
    }
    Ok(())
}
