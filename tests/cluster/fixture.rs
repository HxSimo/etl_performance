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
        "writer-timeout" | "copy-writer-timeout" => (),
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
            .contains("writer-")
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
    let bin = simulator::fixture_bin(root);
    for (action, stage, error) in [
        ("invalid", "acquisition", "slots"),
        ("transaction", "load", "fixture"),
        ("eof", "load", "transport"),
        ("timeout", "load", "deadline"),
        ("cancel", "load", "cancelled"),
        ("vacuum", "vacuum", "transport"),
        ("publication", "publication", "transport"),
        ("unfinished", "commit", "transport"),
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
        simulator::scenario(&bin, action);
        let doc = prepare(root, false);
        let report = &doc["cluster"];
        assert_eq!(doc["stage"], stage, "{action}: {report}");
        assert_eq!(doc["materialized"], matches!(stage, "commit" | "close"));
        assert_eq!(doc["passed"], false);
        assert_eq!(doc["client_completed"], false);
        assert_eq!(doc["benchmark_sample"], false);
        assert_eq!(doc["data_validated"], false);
        assert_eq!(doc["certification"], "uncertified");
        assert!(doc["validation"].is_null());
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
        assert!(!sql.contains("COPY ("));
        assert_eq!(sql.is_empty(), action == "invalid");
        assert_eq!(
            sql.contains("VACUUM"),
            matches!(stage, "vacuum" | "publication" | "commit" | "close")
        );
        assert_eq!(
            sql.contains("CREATE PUBLICATION"),
            matches!(stage, "publication" | "commit" | "close")
        );
        assert_eq!(
            sql.contains("pg_publication_tables"),
            matches!(stage, "commit" | "close")
        );
        if action == "transaction" {
            assert_eq!(report["sqlstate"], "23505");
        }
    }
    simulator::scenario(&bin, "prepare-ok");
    let doc = prepare(root, false);
    assert_eq!(doc["stage"], "close");
    assert_eq!(doc["passed"], true);
    assert_eq!(doc["materialized"], true);
    assert_eq!(doc["client_completed"], true);
    assert_eq!(doc["certification"], "uncertified");
    assert_eq!(doc["data_validated"], false);
    assert_eq!(doc["benchmark_sample"], false);
    assert!(doc["validation"].is_null());
    assert_eq!(doc["cluster"]["cleanup"], "released");
    assert!(
        !fs::read_to_string(bin.join("commands"))
            .unwrap()
            .contains("COPY (")
    );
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
    let bin = simulator::fixture_bin(root);
    for (action, stage, error) in [
        ("copy-ok", "close", None),
        ("copy-stale", "catalog", Some("catalog")),
        ("copy-edit", "read", Some("fixture")),
        ("copy-timeout", "read", Some("deadline")),
        ("copy-cancel", "read", Some("cancelled")),
        ("copy-error", "read", Some("fixture")),
        ("copy-short", "read", Some("transport")),
        ("copy-ack", "read", Some("transport")),
        ("copy-commit-error", "commit", Some("fixture")),
        ("copy-unfinished", "commit", Some("transport")),
        ("copy-late-error", "close", Some("fixture")),
        ("copy-extra", "close", Some("transport")),
        ("copy-exit", "close", Some("transport")),
        ("copy-writer-timeout", "close", Some("deadline")),
        ("copy-edit-cleanup", "read", Some("fixture")),
        ("copy-cleanup", "close", None),
    ] {
        plan(
            root,
            if action.ends_with("timeout") {
                "setup_timeout_s=3\nwidths=[8]"
            } else {
                "widths=[8]"
            },
        );
        simulator::scenario(&bin, action);
        if action == "copy-cancel" && bin.join("copy-started").exists() {
            fs::remove_file(bin.join("copy-started")).unwrap();
        }
        // A recovery command must observe an exited owner. Run the fixture
        // CLI as that owner, except for in-process cancellation and EOF tests.
        let doc = if matches!(action, "copy-cancel" | "copy-writer-timeout") {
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

        simulator::assert_certification(&bin, &doc, action, stage, error);
        let cluster = &doc["cluster"];
        if matches!(action, "copy-error" | "copy-late-error") {
            assert_eq!(cluster["sqlstate"], "22003");
        }
        if action.ends_with("-cleanup") {
            assert_eq!(cluster["cleanup"]["failed"]["first"], "slots");
            assert_eq!(
                cluster["failures"],
                serde_json::json!([
                    {"resource":"slots", "cause":"slots"},
                    {"resource":"directory", "cause":"identity"}
                ])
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
            assert_eq!(recovered["original_error"], cluster["error"]);
            assert_eq!(recovered["previous_failures"], cluster["failures"]);
        }
        let evidence = root.join(cluster["evidence"].as_str().unwrap());
        assert!(evidence.join("release.json").is_file());
        assert!(!evidence.join("work").exists());
    }
}
