use super::*;
use crate::{doctor, probe};
use journal::{FileId, absent, uid};
use process::{Process, command};
use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    net::TcpListener,
    os::unix::fs::{FileTypeExt, MetadataExt},
    process::Command,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Tool {
    file: FileId,
    sha256: Digest256,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub(super) struct Evidence {
    tools: BTreeMap<String, Tool>,
    postmaster: Option<Process>,
    control_id: Option<u64>,
    pid_file: Option<FileId>,
    socket_file: Option<FileId>,
    socket_inode: Option<u64>,
    listener_inode: Option<u64>,
    inherited_cpu_list: Option<String>,
    inherited_memory_max: Option<String>,
    inherited_cpu_max: Option<String>,
    filesystem_type: Option<i64>,
    pub launched: bool,
}

fn privileges(real: u32, effective: u32) -> Result<()> {
    if effective == 0 || real != effective {
        Err(Fault::Privilege)
    } else {
        Ok(())
    }
}

fn tool(path: &Path) -> Result<Tool> {
    let m = path.symlink_metadata().map_err(|_| Fault::MissingTool)?;
    if !m.is_file()
        || !probe::executable(path)
        || path.canonicalize()? != path
        || m.mode() & 0o6022 != 0
        || m.len() > 256 * 1024 * 1024
    {
        return Err(Fault::Untrusted);
    }
    Ok(Tool {
        file: FileId::from(&m),
        sha256: Digest256::of(&fs::read(path)?),
    })
}

fn control(data: &Path) -> Result<u64> {
    let path = data.join("global/pg_control");
    if path.canonicalize()? != path || !path.symlink_metadata()?.is_file() {
        return Err(Fault::Identity);
    }
    let mut bytes = [0; 8];
    File::open(path)?.read_exact(&mut bytes)?;
    Ok(u64::from_ne_bytes(bytes))
}

fn socket_inodes(pid: u32) -> Result<BTreeSet<u64>> {
    Ok(fs::read_dir(format!("/proc/{pid}/fd"))?
        .filter_map(|f| {
            let p = fs::read_link(f.ok()?.path()).ok()?;
            p.to_str()?
                .strip_prefix("socket:[")?
                .strip_suffix(']')?
                .parse()
                .ok()
        })
        .collect())
}

#[derive(Clone, Copy)]
pub(super) enum Purpose {
    Sql,
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Ready,
    Stopping,
}

impl Purpose {
    fn status(self, value: &str) -> Result<Status> {
        match (self, value.trim()) {
            (_, "ready") => Ok(Status::Ready),
            (Self::Shutdown, "stopping") => Ok(Status::Stopping),
            (Self::Sql, "stopping") => Err(Fault::Readiness),
            _ => Err(Fault::Identity),
        }
    }
}

// Stopping may retire an endpoint, never introduce one. Unavailable
// evidence is distinct from a positive mismatch of recorded identities.
fn endpoint<T: Copy + Eq>(status: Status, prior: Option<T>, now: Option<T>) -> Result<Option<T>> {
    match (status, prior, now) {
        (_, Some(old), Some(new)) if old != new => Err(Fault::IdentityConflict),
        (Status::Stopping, None, _) | (Status::Ready, _, None) => Err(Fault::Identity),
        (_, old, new) => Ok(old.or(new)),
    }
}

fn listeners(e: &mut Evidence, status: Status, pid: u32, port: u16, socket: &Path) -> Result<()> {
    let fds = socket_inodes(pid)?;
    let address = format!("0100007F:{port:04X}");
    let wildcard = format!("00000000:{port:04X}");
    let mut tcp = None;
    for line in fs::read_to_string("/proc/net/tcp")?.lines() {
        let f = line.split_whitespace().collect::<Vec<_>>();
        if f.get(3) != Some(&"0A") {
            continue;
        }
        if f[1] == wildcard {
            return Err(if e.listener_inode.is_some() {
                Fault::IdentityConflict
            } else {
                Fault::Port
            });
        }
        if f[1] == address {
            if tcp.is_some() {
                return Err(Fault::Port);
            }
            tcp = Some(f.get(9).and_then(|s| s.parse().ok()).ok_or(Fault::Port)?);
        }
    }
    let mut unix = None;
    for line in fs::read_to_string("/proc/net/unix")?.lines() {
        let f = line.split_whitespace().collect::<Vec<_>>();
        if f.get(3) == Some(&"00010000") && f.get(7).is_some_and(|p| Path::new(p) == socket) {
            if unix.is_some() {
                return Err(Fault::Identity);
            }
            unix = Some(f[6].parse().map_err(|_| Fault::Identity)?);
        }
    }
    let file = match socket.symlink_metadata() {
        Ok(m) if m.file_type().is_socket() && m.uid() == uid() => Some(FileId::from(&m)),
        Ok(_) => return Err(Fault::IdentityConflict),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err.into()),
    };
    if status == Status::Ready && tcp.is_none() {
        return Err(Fault::Port);
    }
    let listener_inode = endpoint(status, e.listener_inode, tcp)?;
    let socket_inode = endpoint(status, e.socket_inode, unix)?;
    let socket_file = endpoint(status, e.socket_file, file)?;
    if tcp.is_some_and(|i| !fds.contains(&i)) || unix.is_some_and(|i| !fds.contains(&i)) {
        return Err(Fault::Identity);
    }
    e.listener_inode = listener_inode;
    e.socket_inode = socket_inode;
    e.socket_file = socket_file;
    Ok(())
}

fn same_process(p: &Process) -> Result<bool> {
    match p.alive() {
        Err(Fault::Identity) => Err(Fault::IdentityConflict),
        result => result,
    }
}

fn socket_present(table: &str, column: usize, inode: Option<u64>) -> Result<bool> {
    let Some(inode) = inode else { return Ok(false) };
    let id = inode.to_string();
    Ok(fs::read_to_string(table)?
        .lines()
        .any(|line| line.split_whitespace().nth(column) == Some(id.as_str())))
}

fn cgroup(pid: u32, name: &str) -> Option<String> {
    let file = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let path = file.trim().strip_prefix("0::/")?;
    if path.contains("..") {
        return None;
    }
    let s = fs::read_to_string(Path::new("/sys/fs/cgroup").join(path).join(name)).ok()?;
    s.split_whitespace()
        .all(|v| v == "max" || v.parse::<u64>().is_ok())
        .then(|| s.trim().into())
}

impl Lease<'_> {
    fn native(&self) -> Result<&Evidence> {
        self.journal.state.native.as_ref().ok_or(Fault::Identity)
    }
    fn native_mut(&mut self) -> Result<&mut Evidence> {
        self.journal.state.native.as_mut().ok_or(Fault::Identity)
    }

    fn pg(&self, name: &str) -> Result<Command> {
        let dir = self.input.bindir.as_ref().ok_or(Fault::MissingTool)?;
        let path = dir.join(name);
        let expected = self.native()?.tools.get(name).ok_or(Fault::Identity)?;
        if path.canonicalize()? != path
            || FileId::from(&path.symlink_metadata()?) != expected.file
            || Digest256::of(&fs::read(&path)?) != expected.sha256
        {
            return Err(Fault::Identity);
        }
        let mut cmd = command(&path, &self.journal.work, &self.journal.state.token);
        // A privately extracted PGDG distribution may carry sibling libraries.
        if dir.ends_with("usr/lib/postgresql/18/bin")
            && let Some(prefix) = dir.ancestors().nth(4)
        {
            let lib = prefix.join("lib/x86_64-linux-gnu");
            if lib.is_dir() && lib.canonicalize()? == lib {
                cmd.env("LD_LIBRARY_PATH", lib);
            }
        }
        Ok(cmd)
    }

    pub(super) fn start_native(&mut self) -> Result<()> {
        let dir = self.input.bindir.as_deref().ok_or(Fault::MissingTool)?;
        privileges(rustix::process::getuid().as_raw(), uid())?;
        if !doctor::postgres::trusted(self.input, dir) {
            return Err(Fault::Untrusted);
        }
        let work = self.journal.work.clone();
        let data = work.join("data");
        let socket = work.join("socket");
        if socket.as_os_str().len() > 90
            || socket
                .to_str()
                .is_none_or(|s| s.contains([',', '\n', '\r', ' ', '"']))
        {
            return Err(Fault::Directory);
        }
        self.journal.state.native = Some(Evidence::default());
        for name in ["postgres", "initdb", "psql"] {
            self.guard()?;
            self.native_mut()?
                .tools
                .insert(name.into(), tool(&dir.join(name))?);
            let version = self.helper(self.pg(name)?.arg("--version"))?;
            if doctor::version(&version, &format!("{name} (PostgreSQL) ")).as_deref()
                != Some("18.7")
            {
                return Err(Fault::WrongVersion);
            }
        }
        self.step(Phase::Init)?;
        self.journal.add("data", b"")?;
        self.journal.add("socket", b"")?;
        let secret = journal::random()?;
        self.journal.add("pass", format!("{secret}\n").as_bytes())?;
        self.journal
            .add("pgpass", format!("*:*:*:postgres:{secret}\n").as_bytes())?;
        self.helper(self.pg("initdb")?.arg("-D").arg(&data).args([
            "-U",
            "postgres",
            "--pwfile=pass",
            "--auth-host=scram-sha-256",
            "--auth-local=scram-sha-256",
            "--locale=C",
            "-E",
            "UTF8",
        ]))?;
        self.native_mut()?.control_id = Some(control(&data)?);
        let reservation = TcpListener::bind(("127.0.0.1", 0)).map_err(|_| Fault::Port)?;
        let port = reservation.local_addr()?.port();
        self.journal.state.port = port;
        self.native_mut()?.launched = true;
        self.step(Phase::Launch)?;
        let mut cmd = self.pg("postgres")?;
        cmd.arg("-D")
            .arg(&data)
            .args(["-h", "127.0.0.1", "-p", &port.to_string(), "-k"])
            .arg(&socket)
            .args(sql::options());
        self.guard()?;
        drop(reservation);
        let child = cmd.spawn().map_err(|_| Fault::Startup)?;
        let pid = child.id();
        self.server = Some(child);
        self.native_mut()?.postmaster = Process::read(pid)?;
        self.journal.record(Phase::Waiting)?;
        loop {
            self.guard()?;
            if self
                .server
                .as_mut()
                .ok_or(Fault::Startup)?
                .try_wait()?
                .is_some()
            {
                return Err(Fault::Startup);
            }
            if crate::local::read_text(&data.join("postmaster.pid"))
                .is_ok_and(|s| s.lines().nth(7).is_some_and(|s| s.trim() == "ready"))
            {
                self.gate()?;
                let e = self.native_mut()?;
                e.inherited_cpu_list = fs::read_to_string(format!("/proc/{pid}/status"))
                    .ok()
                    .and_then(|s| {
                        s.lines().find_map(|v| {
                            v.strip_prefix("Cpus_allowed_list:")
                                .map(|v| v.trim().to_owned())
                        })
                    });
                e.inherited_memory_max = cgroup(pid, "memory.max");
                e.inherited_cpu_max = cgroup(pid, "cpu.max");
                e.filesystem_type = rustix::fs::statfs(&data).ok().map(|s| s.f_type);
                return Ok(());
            }
            self.pause()?;
        }
    }

    fn postmaster(&self) -> Result<&Process> {
        let e = self.native()?;
        let p = e.postmaster.as_ref().ok_or(Fault::Identity)?;
        let proc = PathBuf::from(format!("/proc/{}", p.pid));
        let data = self.journal.work.join("data");
        if !same_process(p)? {
            return Err(Fault::Startup);
        }
        let environment = fs::read(proc.join("environ"))?;
        if environment.is_empty() {
            return Err(Fault::Identity);
        }
        if proc.join("ns/pid").metadata()?.ino() != fs::metadata("/proc/self/ns/pid")?.ino()
            || FileId::from(&proc.join("exe").metadata()?)
                != e.tools.get("postgres").ok_or(Fault::Identity)?.file
            || !environment
                .split(|b| *b == 0)
                .any(|s| s == format!("ETL_PG_OWNER={}", self.journal.state.token).as_bytes())
            || control(&data)? != e.control_id.ok_or(Fault::Identity)?
        {
            return Err(Fault::IdentityConflict);
        }
        let cwd = fs::read_link(proc.join("cwd"))?;
        if cwd != data && cwd != self.journal.work {
            return Err(Fault::IdentityConflict);
        }
        Ok(p)
    }

    pub(super) fn native_gate(&mut self, purpose: Purpose) -> Result<sql::Identity> {
        self.guard()?;
        let pid = self.postmaster()?.pid;
        let port = self.journal.state.port;
        let data = self.journal.work.join("data");
        let socket = self.journal.work.join("socket");
        let pidfile = data.join("postmaster.pid");
        let meta = pidfile.symlink_metadata()?;
        let file_id = FileId::from(&meta);
        if !meta.is_file()
            || meta.uid() != uid()
            || meta.nlink() != 1
            || self.native()?.pid_file.is_some_and(|old| old != file_id)
        {
            return Err(Fault::IdentityConflict);
        }
        let file = crate::local::read_text(&pidfile)?;
        let lines = file.lines().collect::<Vec<_>>();
        let status = purpose.status(lines.get(7).ok_or(Fault::Identity)?)?;
        if status == Status::Stopping && (!self.pinned() || self.native()?.pid_file.is_none()) {
            return Err(Fault::Identity);
        }
        if lines[0] != pid.to_string()
            || Path::new(lines[1]) != data
            || lines[3] != port.to_string()
            || Path::new(lines[4]) != socket
            || lines[5] != "127.0.0.1"
            || fs::read_link(format!("/proc/{pid}/cwd"))? != data
        {
            return Err(Fault::IdentityConflict);
        }
        let socket_path = socket.join(format!(".s.PGSQL.{port}"));
        let e = self.native_mut()?;
        listeners(e, status, pid, port, &socket_path)?;
        e.pid_file = Some(file_id);
        Ok(sql::Identity {
            pid,
            data,
            socket,
            port,
            listen: "127.0.0.1",
            started: lines[2].parse().map_err(|_| Fault::Identity)?,
            system_identifier: e.control_id.ok_or(Fault::Identity)?,
        })
    }

    pub(super) fn native_client(&self, id: &sql::Identity, tcp: bool) -> Result<Command> {
        let host = if tcp {
            "127.0.0.1"
        } else {
            id.socket.to_str().ok_or(Fault::Identity)?
        };
        let mut cmd = self.pg("psql")?;
        cmd.env("PGPASSFILE", self.journal.work.join("pgpass"))
            .env("PGSSLMODE", "disable")
            .env("PGGSSENCMODE", "disable")
            .env("PGREQUIREAUTH", "scram-sha-256")
            .args(sql::psql(host, id.port));
        Ok(cmd)
    }

    fn signal(&mut self, signal: Signal) -> Result<()> {
        self.journal.validate()?;
        let pid = self.postmaster()?.pid;
        let fd = pidfd_open(
            Pid::from_raw(pid as i32).ok_or(Fault::Identity)?,
            PidfdFlags::empty(),
        )
        .map_err(|_| Fault::Identity)?;
        #[cfg(test)]
        tests::after_open(self)?;
        if self.pinned() {
            let id = self.native_gate(Purpose::Shutdown)?;
            self.check_reference(&id)?;
        } else {
            // A foreground child can be cancelled before it has a PID file.
            self.guard()?;
            self.postmaster()?;
        }
        self.guard()?;
        #[cfg(test)]
        tests::SEND_ATTEMPTED.set(true);
        pidfd_send_signal(fd, signal).map_err(|_| Fault::Identity)
    }

    fn running(&mut self) -> Result<bool> {
        if let Some(child) = self.server.as_mut() {
            return Ok(child.try_wait()?.is_none());
        }
        match &self.native()?.postmaster {
            Some(p) => same_process(p),
            None => Ok(false),
        }
    }

    // The launcher may have died after exec and before syncing its child ID.
    // The PID file is only a candidate. Require the complete live gate, the
    // launch token and matching foreground argv before journaling the claim.
    fn reconcile_launch(&mut self) -> Result<()> {
        let data = self.journal.work.join("data");
        let pidfile = data.join("postmaster.pid");
        if self.native()?.postmaster.is_some() || absent(&pidfile)? {
            return Ok(());
        }
        let pid: u32 = crate::local::read_text(&pidfile)?
            .lines()
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or(Fault::Identity)?;
        let process = Process::read(pid)?.ok_or(Fault::Identity)?;
        let cmdline = fs::read(format!("/proc/{pid}/cmdline"))?;
        let args = cmdline.split(|b| *b == 0).collect::<Vec<_>>();
        if !args
            .windows(2)
            .any(|args| args == [b"-D", data.as_os_str().as_encoded_bytes()])
        {
            return Err(Fault::Identity);
        }
        self.native_mut()?.postmaster = Some(process);
        if let Err(err) = self.gate() {
            // Never carry an unverified candidate into the next recovery.
            self.native_mut()?.postmaster = None;
            return Err(err);
        }
        self.journal.record(Phase::Releasing)
    }

    pub(super) fn stop_native(&mut self) -> Result<()> {
        self.journal.validate()?;
        if self
            .journal
            .state
            .native
            .as_ref()
            .is_some_and(|n| n.launched)
        {
            self.reconcile_launch()?;
            let mut remaining = self.deadline.saturating_duration_since(Instant::now());
            for signal in [Signal::INT, Signal::QUIT, Signal::KILL] {
                if !self.running()? {
                    break;
                }
                self.guard()?;
                if let Err(e) = self.signal(signal) {
                    // Reap a concurrent exit without discarding a contradiction.
                    let running = self.running();
                    if e == Fault::IdentityConflict || running? {
                        return Err(e);
                    }
                    break;
                }
                remaining = if signal == Signal::KILL {
                    Duration::ZERO
                } else {
                    remaining / 3
                };
                while self.running()? && Instant::now() + remaining < self.deadline {
                    self.pause()?
                }
            }
            if self.running()? {
                return Err(Fault::Deadline);
            }
            let data = self.journal.work.join("data");
            let socket = self.journal.work.join("socket");
            // Check the original kernel objects even if a forced exit left
            // files behind. A new owner of the port is never a cleanup target.
            let e = self.native()?;
            let descendants = self.processes_gone();
            let tcp = socket_present("/proc/net/tcp", 9, e.listener_inode)?;
            let unix = socket_present("/proc/net/unix", 6, e.socket_inode)?;
            let pid_left = !absent(&data.join("postmaster.pid"))?;
            let socket_left = fs::read_dir(socket)?.next().is_some();
            if control(&data)? != e.control_id.ok_or(Fault::Identity)? {
                return Err(Fault::IdentityConflict);
            }
            if tcp {
                return Err(Fault::Port);
            }
            if unix || pid_left || socket_left {
                return Err(Fault::Identity);
            }
            return descendants;
        }
        self.processes_gone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::{
        fs::{OFlags, fcntl_getfl, fcntl_setfl},
        process::{WaitId, WaitIdOptions, waitid},
    };
    use std::{cell::Cell, io::Write, process::Stdio};

    #[test]
    fn stopping_is_only_for_shutdown() {
        assert_eq!(Purpose::Sql.status("stopping"), Err(Fault::Readiness));
        assert_eq!(Purpose::Shutdown.status("stopping "), Ok(Status::Stopping));
        for purpose in [Purpose::Sql, Purpose::Shutdown] {
            assert_eq!(purpose.status("ready   "), Ok(Status::Ready));
            for other in ["", "starting", "standby", "unknown"] {
                assert_eq!(purpose.status(other), Err(Fault::Identity));
            }
        }
    }

    #[test]
    fn stopping_cannot_establish_or_replace_endpoint_identity() {
        use Status::{Ready, Stopping};
        assert_eq!(endpoint(Ready, None, Some(1)), Ok(Some(1)));
        assert_eq!(endpoint(Ready, Some(1), None), Err(Fault::Identity));
        assert_eq!(endpoint(Stopping, None, Some(1)), Err(Fault::Identity));
        assert_eq!(endpoint(Stopping, None::<u64>, None), Err(Fault::Identity));
        assert_eq!(endpoint(Stopping, Some(1), None), Ok(Some(1)));
        for status in [Ready, Stopping] {
            assert_eq!(endpoint(status, Some(1), Some(1)), Ok(Some(1)));
            assert_eq!(
                endpoint(status, Some(1), Some(2)),
                Err(Fault::IdentityConflict)
            );
        }
    }

    thread_local! {
        static EXIT_AFTER_OPEN: Cell<bool> = const { Cell::new(false) };
        pub(super) static SEND_ATTEMPTED: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) fn after_open(lease: &mut Lease<'_>) -> Result<()> {
        if EXIT_AFTER_OPEN.get() {
            let child = lease.server.as_mut().unwrap();
            drop(child.stdin.take());
            // waitid with NOWAIT leaves the actual reap to stop_native.
            while !process::finished(child)? {
                if Instant::now() >= lease.deadline {
                    return Err(Fault::Deadline);
                }
                thread::sleep(Duration::from_millis(1));
            }
            EXIT_AFTER_OPEN.set(false);
        }
        Ok(())
    }

    // A successful spawn alone does not establish that cat is ready. Keep
    // stdin open after the echo so only after_open can trigger its exit.
    fn echo(child: &mut Child, deadline: Instant) -> Result<()> {
        let stdout = child.stdout.as_ref().ok_or(Fault::Helper)?;
        let flags = fcntl_getfl(stdout).map_err(|_| Fault::Io)?;
        fcntl_setfl(stdout, flags | OFlags::NONBLOCK).map_err(|_| Fault::Io)?;
        child.stdin.as_mut().ok_or(Fault::Helper)?.write_all(b"!")?;
        let mut byte = [0];
        loop {
            if Instant::now() >= deadline {
                return Err(Fault::Deadline);
            }
            if process::finished(child)? {
                return Err(Fault::Startup);
            }
            match child.stdout.as_mut().unwrap().read(&mut byte) {
                Ok(1) if byte == *b"!" => return Ok(()),
                Ok(_) => return Err(Fault::Helper),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(1));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    // Cover failed setup and panics too. The nominal test must prove that
    // stop_native reaped the child before this fallback gets control.
    struct TestServer<'a>(Lease<'a>);

    impl Drop for TestServer<'_> {
        fn drop(&mut self) {
            let child = self.0.server.as_mut().unwrap();
            if matches!(child.try_wait(), Ok(None)) {
                drop(child.stdin.take());
                let _ = child.kill();
                let until = Instant::now() + Duration::from_secs(5);
                while matches!(child.try_wait(), Ok(None)) && Instant::now() < until {
                    thread::sleep(Duration::from_millis(1));
                }
            }
            if !self.0.releasing {
                self.0.release();
            }
        }
    }

    fn assert_reaped(pid: Pid) {
        let reaped = waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        );
        assert!(matches!(reaped, Err(rustix::io::Errno::CHILD)));
    }

    fn with_test_server(exe: &Path, test: impl FnOnce(&mut Lease<'_>)) {
        let dir = tempfile::tempdir().unwrap();
        let input = crate::cluster::tests::input(dir.path());
        let cancel = AtomicBool::new(true);
        let mut report = check(&input, &cancel, None);
        let deadline = Instant::now() + Duration::from_secs(5);
        let budget = Budget {
            deadline,
            cancel: None,
        };
        let mut journal = Journal::open(&input, dir.path(), None, &mut report, budget).unwrap();
        journal.create_work().unwrap();
        journal.add("data", b"").unwrap();
        journal.add("socket", b"").unwrap();
        let data = journal.work.join("data");
        fs::create_dir(data.join("global")).unwrap();
        fs::write(data.join("global/pg_control"), 123u64.to_ne_bytes()).unwrap();
        let server = command(exe, &data, &journal.state.token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = Pid::from_child(&server);
        let mut guarded = TestServer(Lease {
            input: &input,
            cancel: &cancel,
            deadline,
            releasing: false,
            journal,
            server: Some(server),
            route: None,
            docker_root: None,
            load_bytes: 0,
            report: &mut report,
        });
        test(&mut guarded.0);
        drop(guarded);
        assert_reaped(pid);
    }

    #[test]
    fn pidfd_barrier_rejects_early_exit() {
        with_test_server(Path::new("/usr/bin/true"), |lease| {
            let err = echo(lease.server.as_mut().unwrap(), lease.deadline).unwrap_err();
            // Either pipe can close first, or waitid can see the exit first.
            assert!(matches!(err, Fault::Startup | Fault::Helper | Fault::Io));
        });
    }

    #[test]
    fn pidfd_barrier_timeout_reaps_the_waiting_child() {
        with_test_server(Path::new("/usr/bin/cat"), |lease| {
            assert_eq!(
                echo(lease.server.as_mut().unwrap(), Instant::now()),
                Err(Fault::Deadline)
            );
        });
    }

    #[test]
    fn exit_between_pidfd_and_recheck_is_reaped() {
        let exe = Path::new("/usr/bin/cat");
        with_test_server(exe, |lease| {
            let child = lease.server.as_mut().unwrap();
            echo(child, lease.deadline).unwrap();
            lease.journal.state.native = Some(Evidence {
                launched: true,
                tools: BTreeMap::from([("postgres".into(), tool(exe).unwrap())]),
                postmaster: Process::read(child.id()).unwrap(),
                control_id: Some(123),
                ..Evidence::default()
            });
            lease.journal.state.reference = Some(sql::Stamp {
                system_identifier: 123,
                started: 1234,
            });
            lease.postmaster().unwrap();
            SEND_ATTEMPTED.set(false);
            EXIT_AFTER_OPEN.set(true);
            lease.release();
            assert!(!EXIT_AFTER_OPEN.get());
            assert!(!SEND_ATTEMPTED.get());
            let child = lease.server.as_mut().unwrap();
            // Check before try_wait or the guard can reap on our behalf.
            assert_reaped(Pid::from_child(child));
            assert!(child.try_wait().unwrap().unwrap().success());
            assert_eq!(lease.report.cleanup, Cleanup::Released);
            assert!(!lease.journal.work.exists());
        });
    }

    #[test]
    fn refuses_root_and_changed_credentials() {
        assert_eq!(privileges(0, 0), Err(Fault::Privilege));
        assert_eq!(privileges(1000, 1001), Err(Fault::Privilege));
        assert_eq!(privileges(1000, 1000), Ok(()));
    }

    #[test]
    #[ignore = "binds a test-owned occupied port and private socket"]
    fn wrong_listener_cannot_pass_os_gate() {
        use std::os::unix::net::UnixListener;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("socket");
        let _socket = UnixListener::bind(&path).unwrap();
        let sentinel = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = sentinel.local_addr().unwrap();
        assert!(TcpListener::bind(address).is_err());
        assert!(
            listeners(
                &mut Evidence::default(),
                Status::Ready,
                std::process::id(),
                address.port(),
                &path
            )
            .is_ok()
        );
        let mut other = Command::new("/bin/sleep").arg("20").spawn().unwrap();
        let result = listeners(
            &mut Evidence::default(),
            Status::Ready,
            other.id(),
            address.port(),
            &path,
        );
        assert!(other.try_wait().unwrap().is_none());
        other.kill().unwrap();
        other.wait().unwrap();
        assert!(result.is_err());
        assert_eq!(sentinel.local_addr().unwrap(), address);
    }
}
