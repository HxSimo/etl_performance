//! Fixed, offline version queries. A tool can hang, flood stdout or leave
//! descendants holding a pipe open. Never wait for EOF on a blocking pipe.
use rustix::{
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid},
};
use std::{
    env,
    ffi::OsStr,
    io::{self, Read},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Missing,
    Failed,
    TimedOut,
    InvalidOutput,
}

impl Failure {
    pub fn detail(&self) -> &'static str {
        match self {
            Self::Missing => {
                "Executable missing or inaccessible. Check the selected directory and PATH."
            }
            Self::Failed => "Probe failed. Check execution permissions and local prerequisites.",
            Self::TimedOut => "Probe exceeded its deadline. Check the local tool or daemon.",
            Self::InvalidOutput => "Unexpected or excessive probe output. Check the tool version.",
        }
    }
}

pub(crate) fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub(crate) fn search(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .filter(|d| d.is_absolute())
        .map(|dir| dir.join(name))
        .find(|path| executable(path))
}

fn proxy(path: &Path) -> bool {
    if path
        .canonicalize()
        .is_ok_and(|p| p.file_name() == Some(OsStr::new("rustup")))
    {
        return true;
    }
    // rustup also uses hard links. Avoid invoking either form of the proxy.
    let Ok(meta) = path.metadata() else {
        return true;
    };
    [Some(path.with_file_name("rustup")), search("rustup")]
        .into_iter()
        .flatten()
        .filter_map(|p| p.metadata().ok())
        .any(|m| (m.dev(), m.ino()) == (meta.dev(), meta.ino()))
}

pub(crate) fn rust_tool(name: &str, required: &str) -> Option<PathBuf> {
    let direct = search(name).filter(|p| !proxy(p));
    let home = env::var_os("RUSTUP_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".rustup")));
    let installed = |channel: &str| {
        let host = format!(
            "{}-unknown-linux-{}",
            env::consts::ARCH,
            if cfg!(target_env = "musl") {
                "musl"
            } else {
                "gnu"
            }
        );
        let tool = home
            .as_ref()?
            .join("toolchains")
            .join(format!("{channel}-{host}"))
            .join("bin")
            .join(name);
        (tool.is_absolute() && executable(&tool) && !proxy(&tool)).then_some(tool)
    };
    installed(required)
        .or(direct)
        .or_else(|| installed("stable"))
}

pub(crate) fn run(path: &Path, args: &[&str]) -> Result<String, Failure> {
    bounded(path, args, Duration::from_secs(2))
}

fn bounded(path: &Path, args: &[&str], timeout: Duration) -> Result<String, Failure> {
    let start = Instant::now();
    if !path.is_absolute() || !executable(path) {
        return Err(Failure::Missing);
    }
    let mut child = Command::new(path)
        .args(args)
        .current_dir("/")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("HOME", "/proc/self")
        .env("DOCKER_CONFIG", "/proc/self")
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env("RUSTUP_HOME", "/dev/null")
        .env("CARGO_NET_OFFLINE", "true")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|_| Failure::Failed)?;
    let pid = Pid::from_child(&child);
    let output = capture(&mut child, pid, start, timeout);
    // NOWAIT keeps the group leader's PID reserved until the group is signalled.
    let _ = kill_process_group(pid, Signal::KILL);
    let until = Instant::now() + Duration::from_millis(250);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return output.and_then(|s| {
                    if status.success() {
                        Ok(s)
                    } else {
                        Err(Failure::Failed)
                    }
                });
            }
            Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(2)),
            _ => return Err(Failure::TimedOut),
        }
    }
}

fn capture(
    child: &mut Child,
    pid: Pid,
    start: Instant,
    timeout: Duration,
) -> Result<String, Failure> {
    let mut stdout = child.stdout.take().ok_or(Failure::Failed)?;
    let flags = fcntl_getfl(&stdout).map_err(|_| Failure::Failed)?;
    fcntl_setfl(&stdout, flags | OFlags::NONBLOCK).map_err(|_| Failure::Failed)?;
    let mut bytes = Vec::new();
    let mut buf = [0; 4096];
    let mut exited = false;
    while start.elapsed() < timeout {
        match stdout.read(&mut buf) {
            Ok(n) if n > 0 => {
                if bytes.len() + n > 16 * 1024 {
                    return Err(Failure::InvalidOutput);
                }
                bytes.extend_from_slice(&buf[..n]);
                continue;
            }
            Err(e) if e.kind() != io::ErrorKind::WouldBlock => return Err(Failure::Failed),
            _ => {}
        }
        if exited {
            return String::from_utf8(bytes).map_err(|_| Failure::InvalidOutput);
        }
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        exited = waitid(WaitId::Pid(pid), options)
            .map_err(|_| Failure::Failed)?
            .is_some();
        if !exited {
            thread::sleep(Duration::from_millis(5));
        }
    }
    Err(Failure::TimedOut)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deadlines_failures_descendants_and_floods_are_bounded() {
        let shell = Path::new("/bin/sh");
        let probe = |script| bounded(shell, &["-c", script], Duration::from_millis(300));
        assert_eq!(probe("exit 7"), Err(Failure::Failed));
        assert_eq!(probe("sleep 30"), Err(Failure::TimedOut));
        assert_eq!(probe("sleep 30 & echo done"), Ok("done\n".into()));
        assert_eq!(probe("yes private"), Err(Failure::InvalidOutput));
    }
}
