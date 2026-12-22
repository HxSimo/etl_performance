use super::*;
use etl_performance::{
    cluster::fixture::Preparation,
    config::Overrides,
    local,
    workloads::{Selection, Source},
};
use std::sync::atomic::AtomicBool;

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
    let doc = std::thread::scope(|scope| {
        if fs::read_to_string(root.join("bin/scenario"))
            .as_deref()
            .ok()
            == Some("cancel")
        {
            scope.spawn(|| {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while std::time::Instant::now() < deadline {
                    if fs::metadata(root.join("bin/commands")).unwrap().len() > 0 {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                cancel.store(true, std::sync::atomic::Ordering::Release);
            });
        }
        p.prepare(&cancel).unwrap()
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
        ("late", "close", "transport"),
    ] {
        plan(
            root,
            if action == "timeout" {
                "setup_timeout_s=3"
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
        assert_eq!(doc["catalog"].is_object(), action == "late");
        let sql = fs::read_to_string(bin.join("commands")).unwrap();
        assert_eq!(sql.is_empty(), action == "invalid");
        assert_eq!(
            sql.contains("VACUUM"),
            matches!(action, "vacuum" | "publication" | "late")
        );
        assert_eq!(
            sql.contains("CREATE PUBLICATION"),
            matches!(action, "publication" | "late")
        );
        assert_eq!(sql.contains("pg_publication_tables"), action == "late");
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
