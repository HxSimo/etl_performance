use super::*;
use etl_performance::{
    cluster::fixture::Preparation,
    config::Overrides,
    local,
    workloads::{Selection, Source},
};
use std::{
    io::Write,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

// The simulated client announces its PID only after consuming the quit
// command. Keep a second writer in the test process, with no orphan helper.
fn hold_stdout(root: &Path, action: &str, cancel: &AtomicBool) -> fs::File {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
    let deadline = Instant::now() + Duration::from_secs(10);
    let pause = || {
        assert!(Instant::now() < deadline, "writer handshake timed out");
        std::thread::sleep(Duration::from_millis(2));
    };
    let pid = loop {
        if let Some(pid) = fs::read_to_string(root.join("bin").join(action))
            .ok()
            .and_then(|s| s.parse().ok())
            .and_then(Pid::from_raw)
        {
            break pid;
        }
        pause();
    };
    let mut pipe = fs::OpenOptions::new()
        .write(true)
        .open(format!("/proc/{}/fd/1", pid.as_raw_nonzero()))
        .unwrap();
    fs::write(root.join(format!("bin/{action}-ready")), "").unwrap();
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    while waitid(WaitId::Pid(pid), options).unwrap().is_none() {
        pause();
    }
    match action {
        "writer-byte" => pipe.write_all(b"!").unwrap(),
        "writer-cancel" => cancel.store(true, Ordering::Release),
        "writer-timeout" => (),
        _ => unreachable!(),
    }
    pipe
}

fn prepare(root: &Path, docker: bool) -> Value {
    let input = local::resolve_file(
        &root.join("plan.toml"),
        Overrides {
            pg_bindir: (!docker).then(|| "bin".into()),
            ..Overrides::default()
        },
    )
    .unwrap();
    let file = root.join("pressure.toml");
    let source = if docker {
        Source::File(&file)
    } else {
        Source::PlanWidths
    };
    let s = Selection::resolve(source, Some(input.plan())).unwrap();
    let p = Preparation::compile(&input, &s)
        .unwrap()
        .program(None)
        .unwrap();
    if docker {
        assert!(p.load_sql().len() > 100_000);
    }
    let cancel = AtomicBool::new(false);
    let action = fs::read_to_string(root.join("bin/scenario")).unwrap_or_default();
    let doc = std::thread::scope(|scope| {
        let writer = action
            .starts_with("writer-")
            .then(|| scope.spawn(|| hold_stdout(root, &action, &cancel)));
        if action == "cancel" || action == "copy-cancel" {
            scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(10);
                while Instant::now() < deadline {
                    if (action == "copy-cancel" && root.join("bin/copy-started").exists())
                        || (action == "cancel"
                            && fs::metadata(root.join("bin/commands")).unwrap().len() > 0)
                    {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                cancel.store(true, Ordering::Release);
            });
        }
        let doc = if action.starts_with("copy-") {
            p.certify(&cancel)
        } else {
            p.prepare(&cancel)
        }
        .unwrap();
        if let Some(writer) = writer {
            drop(writer.join().unwrap());
        }
        doc
    });
    serde_json::to_value(doc).unwrap()
}

#[test]
#[ignore = "uses a disposable foreground test process, Unix socket and loopback listener"]
fn simulated_native_stage_failures() {
    let tmp = scope::lab();
    let root = tmp.path();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    fake_tools(&bin);
    fs::write(bin.join("case"), "ok").unwrap();
    fs::write(bin.join("catalog"), include_str!("catalog.json")).unwrap();
    fs::write(bin.join("system"), "333").unwrap();
    fs::write(
        bin.join("server"),
        server(333, "", "", 0, "127.0.0.1").to_string(),
    )
    .unwrap();
    for (action, stage, error) in [
        ("invalid", "acquisition", "slots"),
        ("transaction", "load", "fixture"),
        ("eof", "load", "transport"),
        ("timeout", "load", "deadline"),
        ("cancel", "load", "cancelled"),
        ("vacuum", "vacuum", "transport"),
        ("publication", "publication", "transport"),
        ("unfinished", "handoff", "transport"),
        ("late", "close", "transport"),
        ("stderr-overflow", "close", "transport"),
        ("writer-byte", "close", "transport"),
        ("writer-timeout", "close", "deadline"),
        ("writer-cancel", "close", "cancelled"),
    ] {
        plan(
            root,
            if action.ends_with("timeout") {
                "setup_timeout_s=3\nwidths=[8]"
            } else {
                "widths=[8]"
            },
        );
        fs::write(bin.join("scenario"), action).unwrap();
        fs::write(bin.join("calls"), "").unwrap();
        fs::write(bin.join("commands"), "").unwrap();
        let doc = prepare(root, false);
        let report = &doc["cluster"];
        assert_eq!(doc["stage"], stage, "{action}: {report}");
        assert_eq!(report["error"], error, "{action}: {report}");
        assert_eq!(report["passed"], false);
        assert_eq!(report["cleanup"], "released");
        let evidence = root.join(report["evidence"].as_str().unwrap());
        assert!(evidence.join("release.json").is_file());
        assert!(!evidence.join("work").exists());
        assert!(report["failures"].as_array().unwrap().is_empty());
        assert!(report.get("finalization_error").is_none());
        assert_eq!(doc["catalog"].is_object(), stage == "close");
        let sql = fs::read_to_string(bin.join("commands")).unwrap();
        assert_eq!(sql.is_empty(), action == "invalid");
        assert_eq!(
            sql.contains("VACUUM"),
            matches!(stage, "vacuum" | "publication" | "handoff" | "close")
        );
        assert_eq!(
            sql.contains("CREATE PUBLICATION"),
            matches!(stage, "publication" | "handoff" | "close")
        );
        assert_eq!(
            sql.contains("pg_publication_tables"),
            matches!(stage, "handoff" | "close")
        );
        if action == "transaction" {
            assert_eq!(report["sqlstate"], "23505");
        }
    }
}

// As in the CLI tests, constrain PATH only in the subprocess that sees the
// simulated daemon. No process-wide environment changes in the test harness.
pub(super) fn compose_child(root: &Path) -> Value {
    let out = Command::new(std::env::current_exe().unwrap())
        .env("PATH", root)
        .env("PRESSURE_CASE", root)
        .args([
            "--exact",
            "fixture::simulated_compose_backpressure",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&fs::read(root.join("out.json")).unwrap()).unwrap()
}

#[test]
#[ignore = "uses a disposable loopback listener and simulated Docker client"]
fn simulated_compose_backpressure() {
    if let Some(path) = std::env::var_os("PRESSURE_CASE") {
        let root = Path::new(&path);
        let doc = prepare(root, true);
        fs::write(root.join("out.json"), doc.to_string()).unwrap();
        return;
    }
    let tmp = scope::lab();
    let root = tmp.path();
    let mut recipe = include_str!("../../workloads/reference/key-only.toml").to_owned();
    let values = (0..16)
        .map(|k| format!("'{k:045}'"))
        .collect::<Vec<_>>()
        .join(",");
    for i in 0..60 {
        recipe.push_str(&format!("\n[[dataset.columns]]\nname='c{i}'\ntype='text'\ngenerator='choice'\nvalues=[{values}]\n"));
    }
    fs::write(root.join("pressure.toml"), recipe).unwrap();
    docker_server(root, 333, 1234);
    let doc = served(root, "fail-stop", Route::Good);
    let report = &doc["cluster"];
    assert_eq!(doc["stage"], "vacuum", "{report}");
    assert!(calls(root).iter().any(|s| s == "pressure-vacuum"));
    assert_eq!(report["error"], "transport");
    assert_eq!(report["cleanup"]["failed"]["first"], "container");
    assert_eq!(report["passed"], false);
    fs::write(root.join("case"), "ok").unwrap();
    assert_eq!(docker_recover(root, report)["cleanup"], "released");
}

#[test]
#[ignore = "uses a disposable foreground test process, Unix socket and loopback listener"]
fn simulated_certification_requires_completion_exit_and_release() {
    let dir = scope::lab();
    let root = dir.path();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    fake_tools(&bin);
    fs::write(bin.join("case"), "ok").unwrap();
    fs::write(bin.join("catalog"), include_str!("catalog.json")).unwrap();
    fs::write(bin.join("system"), "333").unwrap();
    fs::write(
        bin.join("server"),
        server(333, "", "", 0, "127.0.0.1").to_string(),
    )
    .unwrap();
    for (action, error) in [
        ("copy-ok", None),
        ("copy-edit", Some("fixture")),
        ("copy-timeout", Some("deadline")),
        ("copy-cancel", Some("cancelled")),
        ("copy-error", Some("fixture")),
        ("copy-late-error", Some("fixture")),
        ("copy-short", Some("transport")),
        ("copy-extra", Some("transport")),
        ("copy-exit", Some("transport")),
        ("copy-cleanup", None),
    ] {
        plan(
            root,
            if action == "copy-timeout" {
                "setup_timeout_s=3\nwidths=[8]"
            } else {
                "widths=[8]"
            },
        );
        fs::write(bin.join("scenario"), action).unwrap();
        fs::write(bin.join("calls"), "").unwrap();
        fs::write(bin.join("commands"), "").unwrap();
        if action == "copy-cancel" && bin.join("copy-started").exists() {
            fs::remove_file(bin.join("copy-started")).unwrap();
        }
        // A recovery command must observe an exited owner. Run the fixture
        // CLI as that owner, except where we need the in-process cancel flag.
        let doc = if action == "copy-cancel" {
            prepare(root, false)
        } else {
            let out = Command::new(env!("CARGO_BIN_EXE_etl-performance"))
                .current_dir(root)
                .args(["fixture", "plan.toml", "--pg-bindir", "bin", "--json"])
                .output()
                .unwrap();
            assert!(out.stderr.is_empty());
            assert_eq!(out.status.success(), action == "copy-ok");
            serde_json::from_slice(&out.stdout).unwrap()
        };

        let cluster = &doc["cluster"];
        assert_eq!(cluster["error"].as_str(), error, "{action}: {cluster}");
        assert_eq!(doc["passed"], action == "copy-ok");
        assert_eq!(doc["data_validated"], error.is_none());
        assert_eq!(doc["validation"].is_object(), error.is_none());
        if matches!(action, "copy-error" | "copy-late-error") {
            assert_eq!(cluster["sqlstate"], "22003");
        }
        let sql = fs::read_to_string(bin.join("commands")).unwrap();
        assert_eq!(sql.matches("COPY (").count(), 1);
        if action == "copy-edit" {
            assert_eq!(doc["difference"]["position"], 37);
            assert_eq!(doc["difference"]["column"], "payload");
            assert_eq!(doc["difference"]["element"], 2);
        }
        if action == "copy-cleanup" {
            assert_eq!(cluster["cleanup"]["failed"]["first"], "slots");
            assert_eq!(
                doc["validation"]["proof"]["observed_sha256"],
                "51da7e07a1931b14695f4bdf4afd02bc33a13f3b71da8197fd3da9cfeb6f8c2e"
            );
            let recovered = cycle(
                root,
                &[
                    "--pg-bindir",
                    "bin",
                    "--recover",
                    cluster["run_id"].as_str().unwrap(),
                ],
            );
            assert_eq!(recovered["cleanup"], "released", "{recovered}");
        } else {
            assert_eq!(cluster["cleanup"], "released");
        }
    }
}
