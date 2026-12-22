use super::*;
use journal::uid;
use rustix::{
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid},
};
use std::{
    io::Read,
    os::unix::{fs::MetadataExt, process::CommandExt},
    process::{Command, Stdio},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Process {
    pub pid: u32,
    pub start_ticks: u64,
    boot: Digest256,
    namespace: u64,
    uid: u32,
}

impl Process {
    pub fn current() -> Result<Self> {
        Self::read(std::process::id())?.ok_or(Fault::Identity)
    }
    pub fn read(pid: u32) -> Result<Option<Self>> {
        let dir = PathBuf::from(format!("/proc/{pid}"));
        let stat = match fs::read_to_string(dir.join("stat")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let fields = stat
            .rsplit_once(')')
            .ok_or(Fault::Identity)?
            .1
            .split_whitespace()
            .collect::<Vec<_>>();
        let start_ticks = fields
            .get(19)
            .and_then(|v| v.parse().ok())
            .ok_or(Fault::Identity)?;
        Ok(Some(Self {
            pid,
            start_ticks,
            boot: Digest256::of(&fs::read("/proc/sys/kernel/random/boot_id")?),
            namespace: fs::metadata("/proc/self/ns/pid")?.ino(),
            uid: dir.metadata()?.uid(),
        }))
    }
    pub fn alive(&self) -> Result<bool> {
        if self.namespace != fs::metadata("/proc/self/ns/pid")?.ino() {
            return Err(Fault::Identity);
        }
        match Self::read(self.pid)? {
            None => Ok(false),
            Some(now) if &now == self && now.uid == uid() => Ok(true),
            _ => Err(Fault::Identity),
        }
    }
}

pub(super) fn command(path: &Path, work: &Path, token: &str) -> Command {
    let mut cmd = Command::new(path);
    cmd.current_dir(work)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .env("HOME", "/nonexistent")
        .env("ETL_PG_OWNER", token)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

pub(super) fn capture(
    child: &mut Child,
    mut check: impl FnMut(&mut Child, &[u8]) -> Result<()>,
) -> Result<String> {
    let mut stdout = child.stdout.take().ok_or(Fault::Helper)?;
    fcntl_setfl(
        &stdout,
        fcntl_getfl(&stdout).map_err(|_| Fault::Helper)? | OFlags::NONBLOCK,
    )
    .map_err(|_| Fault::Helper)?;
    let mut bytes = Vec::new();
    let mut buf = [0; 8192];
    loop {
        check(child, &bytes)?;
        match stdout.read(&mut buf) {
            // A writer may outlive the direct child. Only a zero-length
            // read proves EOF. Leave the exit status and PID to supervise.
            Ok(0) if finished(child)? => {
                // Drain diagnostics written between the last poll and exit.
                check(child, &bytes)?;
                return String::from_utf8(bytes).map_err(|_| Fault::Helper);
            }
            Ok(0) => (),
            Ok(n) => {
                if bytes.len() + n > 256 * 1024 {
                    return Err(Fault::Helper);
                }
                bytes.extend_from_slice(&buf[..n]);
                continue;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
            Err(_) => return Err(Fault::Helper),
        }
        thread::sleep(Duration::from_millis(5));
    }
}

pub(super) fn finished(child: &Child) -> Result<bool> {
    waitid(
        WaitId::Pid(Pid::from_child(child)),
        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
    )
    .map(|status| status.is_some())
    .map_err(|_| Fault::Helper)
}

impl Lease<'_> {
    pub(super) fn helper(&mut self, cmd: &mut Command) -> Result<String> {
        self.observe_helper(cmd, |_, _, _| Ok(()))
    }

    pub(super) fn observe_helper(
        &mut self,
        cmd: &mut Command,
        mut poll: impl FnMut(&mut Self, &mut Child, &[u8]) -> Result<()>,
    ) -> Result<String> {
        self.supervise(cmd, |lease, child| {
            capture(child, |child, bytes| {
                lease.guard()?;
                poll(lease, child, bytes)
            })
        })
    }

    // Only the driver differs between one-shot helpers and duplex sessions.
    // The journal, process group, exit status and reaping rules are shared.
    pub(super) fn supervise<T>(
        &mut self,
        cmd: &mut Command,
        drive: impl FnOnce(&mut Self, &mut Child) -> Result<T>,
    ) -> Result<T> {
        self.guard()?;
        let phase = self.journal.state.phase;
        self.journal.state.helper_intent = true;
        self.journal.record(phase)?;
        let mut child = cmd
            .process_group(0)
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|_| Fault::MissingTool)?;
        let pid = Pid::from_child(&child);
        let output = (|| {
            self.journal.state.helper = Process::read(child.id())?;
            self.journal.record(phase)?;
            drive(self, &mut child)
        })();
        // The unreaped direct child reserves this process group even on error.
        let killed = kill_process_group(pid, Signal::KILL);
        let until = (Instant::now() + Duration::from_millis(250)).min(if self.releasing {
            self.deadline
        } else {
            self.deadline + Duration::from_millis(250)
        });
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(2)),
                _ => break None,
            }
        };
        if status.is_none() || killed.is_err_and(|e| e != rustix::io::Errno::SRCH) {
            self.report.failed(Resource::Child, Fault::Helper);
            return output.and(Err(Fault::Helper));
        }
        self.journal.state.helper = None;
        self.journal.state.helper_intent = false;
        let recorded = self.journal.record(self.journal.state.phase);
        let output = output?;
        recorded?;
        if !status.is_some_and(|s| s.success()) {
            return Err(Fault::Helper);
        }
        Ok(output)
    }

    pub(super) fn helpers_gone(&self) -> Result<()> {
        if let Some(driver) = &self.journal.state.driver
            && (driver.alive()? || !driver::group_gone(driver.pid))
        {
            return Err(Fault::Driver);
        }
        if let Some(helper) = &self.journal.state.helper
            && helper.alive()?
        {
            return Err(Fault::Helper);
        }
        Ok(())
    }

    // Also covers the fork-to-journal gap. An unknown live owner is never
    // adopted as a target for signals.
    pub(super) fn processes_gone(&self) -> Result<()> {
        let marker = format!("ETL_PG_OWNER={}", self.journal.state.token);
        for entry in fs::read_dir("/proc")? {
            let path = entry?.path();
            if path
                .file_name()
                .and_then(|s| s.to_str()?.parse::<u32>().ok())
                .is_none()
                || !path.metadata().is_ok_and(|m| m.uid() == uid())
            {
                continue;
            }
            if fs::read_link(path.join("cwd")).is_ok_and(|p| p.starts_with(&self.journal.work))
                || fs::read(path.join("environ"))
                    .is_ok_and(|env| env.split(|b| *b == 0).any(|s| s == marker.as_bytes()))
            {
                return Err(Fault::Identity);
            }
        }
        Ok(())
    }
}
