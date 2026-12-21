//! Build subprocesses write to two private, unlinked files. No pipe can
//! block the child or keep the parent waiting for a grandchild to close it.
use super::{Error, Kind, Result};
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Seek, Write},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

pub(crate) struct Supervisor<'a> {
    pub dir: &'a Path,
    pub cancel: &'a AtomicBool,
    pub deadline: Instant,
}

pub(crate) fn command(program: impl AsRef<std::ffi::OsStr>, cwd: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env("CARGO_NET_OFFLINE", "true")
        .stdin(Stdio::null())
        .process_group(0);
    cmd
}

impl Supervisor<'_> {
    pub fn log_name(&self) -> String {
        let suffix = self.dir.file_name().unwrap_or_default().to_string_lossy();
        format!("cargo{suffix}.json")
    }

    fn cargo_log(
        &self,
        out: &mut File,
        err: &File,
        exit_code: Option<i32>,
        failure: Option<&Error>,
    ) -> Result<()> {
        let mut errors = Vec::new();
        let mut artifacts = 0u64;
        let stdout_bytes = out.metadata()?.len();
        let stderr_bytes = err.metadata()?.len();
        if failure.is_none() {
            out.rewind()?;
            let mut reader = BufReader::new(out);
            let mut line = Vec::new();
            loop {
                line.clear();
                if reader
                    .by_ref()
                    .take(2 * 1024 * 1024)
                    .read_until(b'\n', &mut line)?
                    == 0
                    || !line.ends_with(b"\n")
                {
                    break;
                }
                if let Ok(msg) = serde_json::from_slice::<serde_json::Value>(&line) {
                    if msg["reason"] == "compiler-artifact" {
                        artifacts += 1;
                    }
                    if msg["message"]["level"] == "error" && errors.len() < 32 {
                        let code = msg["message"]["code"]["code"].as_str().filter(|s| {
                            s.len() == 5
                                && s.starts_with('E')
                                && s[1..].bytes().all(|b| b.is_ascii_digit())
                        });
                        let span = &msg["message"]["spans"][0];
                        errors.push(serde_json::json!({"code":code,"line":span["line_start"].as_u64(),"column":span["column_start"].as_u64()}));
                    }
                }
            }
        }
        let log = serde_json::json!({"exit_code":exit_code,"interruption":failure.map(|e|e.kind),
            "stdout_bytes":stdout_bytes,"stderr_bytes":stderr_bytes,"compiler_artifacts":artifacts,"errors":errors});
        let mut file = File::create_new(
            self.dir
                .parent()
                .ok_or_else(Error::cache)?
                .join(self.log_name()),
        )?;
        writeln!(file, "{log}")?;
        Ok(())
    }

    pub fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Error::new(
                Kind::Interrupted,
                "Build preparation cancelled.",
            ));
        }
        if Instant::now() >= self.deadline {
            return Err(Error::new(
                Kind::Timeout,
                "Build preparation deadline exceeded.",
            ));
        }
        Ok(())
    }

    pub fn text(&self, cmd: &mut Command, failure: Error, max: u64) -> Result<String> {
        let mut output = self.run(cmd, failure.clone(), max, Duration::from_secs(30))?;
        let mut s = String::new();
        output.read_to_string(&mut s).map_err(|_| failure)?;
        Ok(s)
    }

    pub fn run(
        &self,
        cmd: &mut Command,
        failure: Error,
        limit: u64,
        timeout: Duration,
    ) -> Result<File> {
        self.check()?;
        let mut out = tempfile::tempfile_in(self.dir)?;
        let mut err = tempfile::tempfile_in(self.dir)?;
        let mut child = cmd
            .stdout(out.try_clone()?)
            .stderr(err.try_clone()?)
            .spawn()
            .map_err(|_| {
                Error::new(
                    Kind::MissingTool,
                    format!(
                        "Cannot start {}. Check installation and execution permissions.",
                        failure.field
                    ),
                )
            })?;
        let pid = Pid::from_child(&child);
        let start = Instant::now();
        let waited = (|| loop {
            self.check()?;
            if start.elapsed() >= timeout {
                return Err(
                    Error::new(Kind::Timeout, "Subprocess exceeded its deadline.")
                        .at(failure.field),
                );
            }
            let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
            let exited = waitid(WaitId::Pid(pid), options)
                .map_err(std::io::Error::from)?
                .is_some();
            if out.metadata()?.len() > limit || err.metadata()?.len() > 32 * 1024 * 1024 {
                return Err(Error::new(
                    Kind::ExcessiveOutput,
                    "Subprocess exceeded the output limit.",
                )
                .at(failure.field));
            }
            if exited {
                break Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        })();
        // Keep the leader unreaped until after signalling, reserving its PGID.
        let killed = kill_process_group(pid, Signal::KILL);
        let until = Instant::now() + Duration::from_secs(2);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(5)),
                _ => break None,
            }
        };
        let cleanup = status.is_none() || killed.is_err_and(|e| e != rustix::io::Errno::SRCH);
        // Preserve only structural Cargo evidence. Raw diagnostics may contain
        // source snippets, credentials, command lines or private locations.
        let log = if failure.kind == Kind::Compilation {
            self.cargo_log(
                &mut out,
                &err,
                status.and_then(|s| s.code()),
                waited.as_ref().err(),
            )
        } else {
            Ok(())
        };
        waited.map_err(|mut e| {
            e.cleanup_failed = cleanup;
            e
        })?;
        let status = status.ok_or_else(Error::cleanup)?;
        err.rewind()?;
        let mut data = Vec::new();
        err.take(128 * 1024).read_to_end(&mut data)?;
        let diagnostic = String::from_utf8_lossy(&data);
        if !status.success() || (failure.field == "git" && diagnostic.contains("ambiguous")) {
            let mut error = failure;
            if diagnostic.contains("ambiguous") && error.field == "git" {
                error = Error::new(
                    Kind::AmbiguousRevision,
                    "Use a full object ID or fully qualified local ref.",
                );
            } else if error.kind == Kind::Compilation {
                if [
                    "--offline",
                    "offline mode",
                    "failed to download",
                    "no matching package",
                    "can't checkout",
                ]
                .iter()
                .any(|s| diagnostic.contains(s))
                {
                    error = Error::new(
                        Kind::MissingDependency,
                        "Populate the locked registry and Git caches before building offline.",
                    );
                } else if diagnostic.contains("--locked") {
                    error = Error::new(
                        Kind::UnsupportedRevision,
                        "Cargo cannot build with the committed lockfile.",
                    );
                }
            }
            error.exit_code = status.code();
            error.cleanup_failed = cleanup;
            return Err(error);
        }
        if cleanup {
            return Err(Error::cleanup());
        }
        log?;
        out.rewind()?;
        Ok(out)
    }
}
