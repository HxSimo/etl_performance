use super::*;
use rustix::process::{Pid, Signal, WaitOptions, kill_process, set_child_subreaper, waitpid};
use std::{
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

// Run in a dedicated subreaper so a refused signal or a failed assertion
// cannot strand the fake postmaster or reap another test's children.
struct Reap<'a>(&'a Path);
impl Drop for Reap<'_> {
    fn drop(&mut self) {
        let _ = fs::write(self.0.join("finish"), "");
        let until = Instant::now() + Duration::from_secs(32);
        loop {
            match waitpid(None, WaitOptions::NOHANG) {
                Err(rustix::io::Errno::CHILD) => break,
                Ok(Some(_)) => continue,
                _ if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
                _ => panic!("test child did not exit"),
            }
        }
    }
}

#[test]
#[ignore = "uses a disposable foreground test process, Unix socket and loopback listener"]
fn simulated_native_shutdown() {
    if std::env::var_os("LAB_SHUTDOWN_CHILD").is_none() {
        let status = Command::new(std::env::current_exe().unwrap())
            .env("LAB_SHUTDOWN_CHILD", "1")
            .args([
                "--exact",
                "shutdown::simulated_native_shutdown",
                "--ignored",
                "--nocapture",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    set_child_subreaper(Some(rustix::process::getpid())).unwrap();
    let tools = tempfile::tempdir().unwrap();
    fake_tools(tools.path());
    for case in [
        "ok",
        "slow",
        "closed",
        "handoff-stopping",
        "kill",
        "recover",
        "recover-kill",
        "replaced",
        "changed-pidfile",
        "changed-start",
        "changed-control",
        "changed-token",
        "incomplete",
        "cancel-starting",
        "cancel-sql",
    ] {
        run_case(tools.path(), case);
    }
}

fn interrupt(root: &Path, case: &str) -> Value {
    if case == "cancel-starting" {
        let child = launch_until(root, "bin/starting");
        kill_process(Pid::from_child(&child), Signal::TERM).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(!out.status.success());
        return serde_json::from_slice::<Value>(&out.stdout).unwrap()["cluster"].clone();
    }

    // Crash the supervisor only after it has sent INT and the same postmaster
    // has published stopping. Reap its adopted child like the host's init.
    let mut child = launch_until(root, "bin/stopping");
    child.kill().unwrap();
    child.wait().unwrap();
    let state = last_snapshot(root);
    assert_eq!(state["reference"]["started"], 1234);
    assert!(state["server"].is_object());
    let pid = Pid::from_raw(state["native"]["postmaster"]["pid"].as_i64().unwrap() as i32).unwrap();
    let start = Instant::now();
    let waiter = thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(6);
        loop {
            if let Some((_, status)) = waitpid(Some(pid), WaitOptions::NOHANG).unwrap() {
                return (status, start.elapsed());
            }
            assert!(Instant::now() < until, "adopted postmaster still alive");
            thread::sleep(Duration::from_millis(2));
        }
    });
    let run = run_folder(root);
    let r = cycle(
        root,
        &[
            "--pg-bindir",
            "bin",
            "--recover",
            run.file_name().unwrap().to_str().unwrap(),
        ],
    );
    let (status, elapsed) = waiter.join().unwrap();
    eprintln!(
        "adopted {case} exit={:?} signal={:?} recovery-to-exit={elapsed:?}",
        status.exit_status(),
        status.terminating_signal()
    );
    if case == "recover-kill" {
        assert_eq!(status.terminating_signal(), Some(9));
    } else {
        assert_eq!(status.exit_status(), Some(0));
    }
    r
}

fn run_case(tools: &Path, case: &str) {
    let trial = scope::lab();
    let root = trial.path();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    for name in ["postgres", "psql", "initdb"] {
        fs::copy(tools.join(name), bin.join(name)).unwrap();
    }
    plan(root, "shutdown_grace_s=2\nsetup_timeout_s=8");
    fs::write(bin.join("case"), case).unwrap();
    fs::write(bin.join("system"), "123").unwrap();
    fs::write(
        bin.join("server"),
        server(123, "", "", 0, "127.0.0.1").to_string(),
    )
    .unwrap();
    let _reap = Reap(&bin);
    let mut sentinel = Command::new("/usr/bin/cat")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    fs::write(root.join("sentinel"), b"untouched").unwrap();
    let recovery = case.starts_with("recover");
    let early = case == "cancel-starting";
    let handoff = case == "handoff-stopping";
    let r = if recovery || early {
        interrupt(root, case)
    } else {
        cycle(root, &["--pg-bindir", "bin"])
    };
    let signals = fs::read_to_string(bin.join("signals")).unwrap_or_default();
    let pid = r["native"]["postmaster"]["pid"].as_u64().unwrap();
    let inode = r["native"]["pid_file"]["ino"].as_u64();
    let alive = Path::new(&format!("/proc/{pid}")).exists();
    let elapsed = fs::read_to_string(bin.join("elapsed"))
        .ok()
        .map(|s| s.parse::<u64>().unwrap());
    let run = run_folder(root);
    let work = run.join("work");
    let pidfile = work.join("data/postmaster.pid");
    let socket = work
        .join("socket")
        .join(format!(".s.PGSQL.{}", r["loopback_port"]));
    eprintln!(
        "{case}: signals={signals:?} INT-to-QUIT-ms={elapsed:?} sql={} late_sql={} live={alive} work={} pidfile={} socket={} error={} cleanup={} failures={}",
        calls(&bin).len(),
        bin.join("late-sql").exists(),
        work.exists(),
        pidfile.exists(),
        socket.exists(),
        r["error"],
        r["cleanup"],
        r["failures"]
    );
    let cancelled = case.starts_with("cancel-");
    let forced = case.ends_with("kill");
    let changed = case == "replaced" || case.starts_with("changed-");
    let refused = changed || case == "incomplete";
    let escalated = matches!(case, "slow" | "closed") || forced || recovery;
    assert_eq!(r["benchmark_sample"], false);
    assert_eq!(
        r["error"],
        if handoff {
            Value::from("readiness")
        } else if cancelled {
            Value::from("cancelled")
        } else {
            Value::Null
        }
    );
    assert_eq!(alive, refused);
    assert_eq!(bin.join("gone").exists(), !refused && !forced);
    if early {
        assert!(inode.is_none());
        assert_eq!(signals.lines().count(), 1);
        assert!(signals.starts_with(&format!("SIGINT starting {pid} ")));
    } else {
        let inode = inode.unwrap();
        let initial = if handoff { "stopping" } else { "ready" };
        let mut expected = format!("SIGINT {initial} {pid} {inode}\n");
        if recovery {
            expected.push_str(&format!("SIGINT stopping {pid} {inode}\n"));
        }
        if escalated {
            expected.push_str(&format!("SIGQUIT stopping {pid} {inode}\n"));
            assert!(elapsed.unwrap() < 2000);
        }
        assert_eq!(signals, expected);
    }
    if handoff || escalated || refused {
        assert_eq!(
            fs::read_to_string(bin.join("stopping")).unwrap(),
            "stopping"
        );
    }
    if recovery || handoff {
        assert_eq!(r["failures"][0]["cause"], "readiness");
        assert_eq!(r["failures"][0]["resource"], "slots");
        assert!(
            !r["released"]
                .as_array()
                .unwrap()
                .contains(&Value::from("slots"))
        );
    }
    if refused || forced || recovery || handoff {
        assert!(r["cleanup"]["failed"].is_object());
        assert!(work.is_dir() && !run.join("release.json").exists());
        assert_eq!(pidfile.exists(), refused || forced);
        assert_eq!(socket.exists(), refused || forced);
        assert_eq!(
            r["failures"].as_array().unwrap().last().unwrap()["resource"],
            "directory"
        );
        let state = last_snapshot(root);
        assert_eq!(state["phase"], "unresolved");
        assert_eq!(!state["conflict"].is_null(), changed);
        assert_eq!(
            cycle(root, &["--pg-bindir", "bin"])["error"],
            "pending_recovery"
        );
        if refused || forced {
            let failure = &r["failures"][usize::from(recovery)];
            assert_eq!(failure["resource"], "cluster");
            assert_eq!(
                failure["cause"],
                if changed {
                    "identity_conflict"
                } else {
                    "identity"
                }
            );
        } else {
            assert!(
                r["released"]
                    .as_array()
                    .unwrap()
                    .contains(&Value::from("cluster"))
            );
        }
        let recover = [
            "--pg-bindir",
            "bin",
            "--recover",
            r["run_id"].as_str().unwrap(),
        ];
        if changed {
            assert_eq!(cycle(root, &recover)["error"], "identity_conflict");
        } else if case == "recover" || handoff {
            let again = cycle(root, &recover);
            assert_eq!(again["cleanup"], "released");
            assert_eq!(again["previous_failures"], r["failures"]);
            assert!(!work.exists());
        } else if forced {
            assert!(cycle(root, &recover)["cleanup"]["failed"].is_object());
            assert!(pidfile.exists() && socket.exists());
        }
    } else {
        assert_eq!(r["cleanup"], "released");
        assert!(!work.exists());
    }
    assert_eq!(fs::read_to_string(bin.join("signals")).unwrap(), signals);
    assert_eq!(
        calls(&bin).len(),
        if early {
            0
        } else if handoff {
            assert!(!bin.join("handoff").exists());
            3
        } else if cancelled {
            1
        } else {
            4
        }
    );
    assert!(!bin.join("late-sql").exists());
    assert!(sentinel.try_wait().unwrap().is_none());
    assert_eq!(fs::read(root.join("sentinel")).unwrap(), b"untouched");
    drop(sentinel.stdin.take());
    assert!(sentinel.wait().unwrap().success());
}
