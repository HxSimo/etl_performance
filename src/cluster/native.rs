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

fn listeners(pid: u32, port: u16, socket: &Path) -> Result<(u64, u64)> {
    let fds = socket_inodes(pid)?;
    let address = format!("0100007F:{port:04X}");
    let tcp = fs::read_to_string("/proc/net/tcp")?;
    let tcp = tcp
        .lines()
        .find_map(|line| {
            let f = line.split_whitespace().collect::<Vec<_>>();
            (f.get(1) == Some(&address.as_str()) && f.get(3) == Some(&"0A"))
                .then(|| f.get(9)?.parse::<u64>().ok())?
        })
        .ok_or(Fault::Port)?;
    let unix = fs::read_to_string("/proc/net/unix")?;
    let unix = unix
        .lines()
        .find_map(|line| {
            let mut f = line.split_whitespace();
            let inode = f.nth(6)?.parse::<u64>().ok()?;
            (Path::new(f.next()?) == socket && fds.contains(&inode)).then_some(inode)
        })
        .ok_or(Fault::Identity)?;
    if !fds.contains(&tcp) || !socket.symlink_metadata()?.file_type().is_socket() {
        return Err(Fault::Identity);
    }
    Ok((tcp, unix))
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
        if !p.alive().map_err(|e| {
            if e == Fault::Identity {
                Fault::IdentityConflict
            } else {
                e
            }
        })? {
            return Err(Fault::Startup);
        }
        if FileId::from(&proc.join("exe").metadata()?)
            != e.tools.get("postgres").ok_or(Fault::Identity)?.file
            || !fs::read(proc.join("environ"))?
                .split(|b| *b == 0)
                .any(|s| s == format!("ETL_PG_OWNER={}", self.journal.state.token).as_bytes())
            || Some(control(&data)?) != e.control_id
        {
            return Err(Fault::IdentityConflict);
        }
        let cwd = fs::read_link(proc.join("cwd"))?;
        if cwd != data && cwd != self.journal.work {
            return Err(Fault::IdentityConflict);
        }
        Ok(p)
    }

    pub(super) fn native_gate(&mut self) -> Result<sql::Identity> {
        self.guard()?;
        let pid = self.postmaster()?.pid;
        let port = self.journal.state.port;
        let data = self.journal.work.join("data");
        let socket = self.journal.work.join("socket");
        let pidfile = data.join("postmaster.pid");
        let meta = pidfile.symlink_metadata()?;
        if !meta.is_file() || meta.uid() != uid() || meta.nlink() != 1 {
            return Err(Fault::IdentityConflict);
        }
        let file = crate::local::read_text(&pidfile)?;
        let lines = file.lines().collect::<Vec<_>>();
        if lines.len() < 8 || lines[7].trim() != "ready" {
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
        let (tcp, unix) = listeners(pid, port, &socket_path)?;
        let socket_meta = socket_path.symlink_metadata()?;
        if socket_meta.uid() != uid() {
            return Err(Fault::IdentityConflict);
        }
        let e = self.native_mut()?;
        if *e.pid_file.get_or_insert(FileId::from(&meta)) != FileId::from(&meta)
            || *e.socket_file.get_or_insert(FileId::from(&socket_meta))
                != FileId::from(&socket_meta)
            || *e.listener_inode.get_or_insert(tcp) != tcp
            || *e.socket_inode.get_or_insert(unix) != unix
        {
            return Err(Fault::IdentityConflict);
        }
        Ok(sql::Identity {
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
        if self.pinned() {
            self.gate()?;
        } else {
            self.postmaster()?;
        }
        pidfd_send_signal(fd, signal).map_err(|_| Fault::Identity)
    }

    fn running(&mut self) -> Result<bool> {
        if let Some(child) = self.server.as_mut() {
            return Ok(child.try_wait()?.is_none());
        }
        match &self.native()?.postmaster {
            Some(p) => p.alive(),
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
        self.gate()?;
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
                if let Err(e) = self.signal(signal)
                    && (e == Fault::IdentityConflict || self.running()?)
                {
                    return Err(e);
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
            if !absent(&data.join("postmaster.pid"))? || fs::read_dir(socket)?.next().is_some() {
                return Err(Fault::Identity);
            }
            if Some(control(&data)?) != self.native()?.control_id {
                return Err(Fault::IdentityConflict);
            }
            if let Some(inode) = self.native()?.listener_inode
                && fs::read_to_string("/proc/net/tcp")?
                    .lines()
                    .any(|l| l.split_whitespace().nth(9) == Some(&inode.to_string()))
            {
                return Err(Fault::Port);
            }
        }
        self.processes_gone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert!(listeners(std::process::id(), address.port(), &path).is_ok());
        let mut other = Command::new("/bin/sleep").arg("20").spawn().unwrap();
        let result = listeners(other.id(), address.port(), &path);
        assert!(other.try_wait().unwrap().is_none());
        other.kill().unwrap();
        other.wait().unwrap();
        assert!(result.is_err());
        assert_eq!(sentinel.local_addr().unwrap(), address);
    }
}
