use super::*;
use rustix::{
    io::Errno,
    process::{
        Pid, Signal, WaitOptions, getpgid, kill_process_group, test_kill_process_group, waitpgid,
    },
};
use std::{
    os::unix::process::{CommandExt, ExitStatusExt},
    process::Stdio,
};

const POLL: Duration = Duration::from_millis(5);
const QUOTA: u64 = 8 * 1024 * 1024;

#[derive(Default, Serialize)]
pub(in crate::cluster) struct Status {
    pub spawned: bool,
    identity: Option<Process>,
    pub group_released: bool,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub deadline_ms: u64,
    pub shutdown_grace_ms: u64,
    pub elapsed_ns: Option<u64>,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub stdout_eof: bool,
    pub stderr_eof: bool,
    pub capture_limit_bytes: u64,
    pub rss_poll_ms: u64,
    pub rss_samples: u64,
    pub rss_lost: u64,
    pub sampled_peak_rss_lower_bound_bytes: Option<u64>,
    pub clock_ticks_per_second: u64,
    pub user_ticks: Option<u64>,
    pub system_ticks: Option<u64>,
    pub lifetime_cpu_ns: Option<u64>,
    pub term_requested: bool,
    pub kill_requested: bool,
}

impl Status {
    pub fn success(&self) -> bool {
        self.spawned
            && self.group_released
            && self.exit_code == Some(0)
            && self.stdout_eof
            && self.stderr_eof
    }
    fn sample(&mut self, pid: u32) {
        let kb = fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()
            .and_then(|text| {
                let mut fields = text
                    .lines()
                    .find(|line| line.starts_with("VmHWM:"))?
                    .split_whitespace();
                let kb = fields.nth(1)?.parse::<u64>().ok()?;
                (fields.next() == Some("kB")).then_some(kb)
            });
        if let Some(bytes) = kb.and_then(|n| n.checked_mul(1024)) {
            self.rss_samples += 1;
            self.sampled_peak_rss_lower_bound_bytes =
                Some(bytes.max(self.sampled_peak_rss_lower_bound_bytes.unwrap_or_default()));
        } else {
            self.rss_lost += 1
        }
    }
    // Read the unreaped child's own utime/stime only. The control client,
    // Postgres and any grandchildren are excluded.
    fn cpu(&mut self, pid: u32) -> Option<u64> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
        let user = fields.nth(11)?.parse::<u64>().ok()?;
        let system = fields.next()?.parse::<u64>().ok()?;
        self.user_ticks = Some(user);
        self.system_ticks = Some(system);
        let ticks = u128::from(user.checked_add(system)?);
        (ticks * 1_000_000_000)
            .checked_div(self.clock_ticks_per_second.into())?
            .try_into()
            .ok()
    }
}

pub(in crate::cluster) fn group_gone(pid: u32) -> bool {
    i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .is_some_and(|id| test_kill_process_group(id) == Err(Errno::SRCH))
}

fn drain(
    stream: &mut impl Read,
    bytes: &mut u64,
    eof: &mut bool,
) -> std::result::Result<(), Problem> {
    if *eof {
        return Ok(());
    }
    let mut buf = [0; 16384];
    // Bound each turn even when both pipes are continuously writable.
    for _ in 0..8 {
        match stream.read(&mut buf) {
            Ok(0) => {
                *eof = true;
                break;
            }
            Ok(n) => {
                *bytes += n as u64;
                if *bytes > QUOTA {
                    return Err(Problem::CaptureQuota);
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                break;
            }
            Err(_) => return Err(Problem::Capture),
        }
    }
    Ok(())
}

fn descendants(group: Pid) -> Result<bool> {
    // Kernel threads can have PGID zero, outside rustix's positive Pid domain.
    // Read the group field directly and ignore vanished processes.
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|v| v.parse::<i32>().ok())
        else {
            continue;
        };
        if pid == group.as_raw_nonzero().get() {
            continue;
        }
        let stat = match fs::read(entry.path().join("stat")) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let pgid = stat
            .rsplit(|&b| b == b')')
            .next()
            .and_then(|s| std::str::from_utf8(s).ok())
            .and_then(|s| s.split_ascii_whitespace().nth(2))
            .and_then(|s| s.parse::<i32>().ok())
            .ok_or(Fault::Identity)?;
        if pgid == group.as_raw_nonzero().get() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn run(
    cmd: &mut Command,
    out: &mut Observation,
    limit: Duration,
    grace: Duration,
    mut monitor: impl FnMut(Option<Process>) -> Result<()>,
) {
    let s = &mut out.process;
    s.deadline_ms = limit.as_millis() as u64;
    s.shutdown_grace_ms = grace.as_millis() as u64;
    s.clock_ticks_per_second = rustix::param::clock_ticks_per_second();
    s.rss_poll_ms = POLL.as_millis() as u64;
    s.capture_limit_bytes = QUOTA;
    cmd.process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let start = Instant::now();
    let Ok(mut child) = cmd.spawn() else {
        out.fail(Problem::Launch);
        return;
    };
    s.spawned = true;
    let group = Pid::from_child(&child);
    let id = child.id();
    let mut exited = None;
    let result = (|| {
        let owner = Process::read(id)
            .map_err(Problem::Monitor)?
            .ok_or(Problem::Monitor(Fault::Identity))?;
        if getpgid(Some(group)) != Ok(group) {
            return Err(Problem::Monitor(Fault::Identity));
        }
        s.identity = Some(owner.clone());
        monitor(Some(owner)).map_err(Problem::Monitor)?;
        let mut stdout = child.stdout.take().ok_or(Problem::Capture)?;
        let mut stderr = child.stderr.take().ok_or(Problem::Capture)?;
        route::nonblocking(&stdout).map_err(Problem::Monitor)?;
        route::nonblocking(&stderr).map_err(Problem::Monitor)?;
        loop {
            if start.elapsed() >= limit {
                return Err(Problem::Monitor(Fault::Deadline));
            }
            monitor(None).map_err(Problem::Monitor)?;
            drain(&mut stdout, &mut s.stdout_bytes, &mut s.stdout_eof)?;
            drain(&mut stderr, &mut s.stderr_bytes, &mut s.stderr_eof)?;
            if process::finished(&child).map_err(Problem::Monitor)? {
                let end = exited.get_or_insert_with(Instant::now);
                if s.stdout_eof && s.stderr_eof {
                    if descendants(group).map_err(Problem::Monitor)? {
                        return Err(Problem::Descendant);
                    }
                    return Ok(());
                }
                if end.elapsed() >= Duration::from_millis(150) {
                    return Err(Problem::Descendant);
                }
            } else {
                s.sample(id)
            }
            thread::sleep(POLL);
        }
    })();
    if let Err(problem) = result {
        out.primary = Some(problem);
        // The unreaped direct child reserves this PGID through both signals.
        // Never reconstruct a target from the journal after a restart.
        let signal = |sig| {
            getpgid(Some(group)) == Ok(group)
                && s.identity.as_ref().is_none_or(|p| p.alive() == Ok(true))
                && kill_process_group(group, sig).is_ok()
        };
        s.term_requested = signal(Signal::TERM);
        let until = Instant::now() + grace;
        loop {
            if process::finished(&child) == Ok(true) {
                exited.get_or_insert_with(Instant::now);
                if descendants(group) == Ok(false) {
                    break;
                }
            }
            if Instant::now() >= until {
                s.kill_requested = signal(Signal::KILL);
                break;
            }
            thread::sleep(POLL);
        }
    }
    let until = Instant::now() + Duration::from_secs(1);
    while process::finished(&child) != Ok(true) && Instant::now() < until {
        thread::sleep(POLL)
    }
    if process::finished(&child) == Ok(true) {
        s.elapsed_ns = Some(
            exited
                .unwrap_or_else(Instant::now)
                .duration_since(start)
                .as_nanos() as u64,
        );
        s.lifetime_cpu_ns = s.cpu(id);
        if let Ok(Some(status)) = child.try_wait() {
            s.exit_code = status.code();
            s.signal = status.signal();
            if !status.success() {
                out.primary.get_or_insert(if s.signal.is_some() {
                    Problem::Signal
                } else {
                    Problem::Exit
                });
            }
            while !group_gone(id) && Instant::now() < until {
                if !matches!(waitpgid(group, WaitOptions::NOHANG), Ok(Some(_))) {
                    thread::sleep(POLL)
                }
            }
            s.group_released = group_gone(id);
        }
    }
    if !s.group_released {
        out.cleanup.push(Problem::Reap);
        out.fail(Problem::Reap)
    }
}
