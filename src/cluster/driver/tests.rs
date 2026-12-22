use super::*;
use serde_json::{Value, json};
use std::os::unix::fs::symlink;

const SECRET: &str = "split-private-test-password";

pub(in crate::cluster) fn example() -> Value {
    serde_json::from_str(include_str!(
        "../../../docs/examples/stock-null.synthetic.json"
    ))
    .unwrap()
}

fn decode(doc: &Value) -> std::result::Result<report::Metrics, Problem> {
    report::decode(doc.to_string().as_bytes(), 42, 1000)
}

#[test]
fn native_and_approximate_windows_do_not_share_a_denominator() {
    let mut doc = example();
    let m = decode(&doc).unwrap();
    assert_eq!(m.native_rows_per_second, 12500.);
    assert_eq!(m.derived_operational_rows_per_second, Some(10000.));
    assert_eq!(
        m.measurements
            .windows
            .operational_copy_ns
            .value()
            .unwrap()
            .0
            .get(),
        100_000_000
    );
    assert_eq!(
        m.measurements.copy_process_cpu_ns.value().unwrap().0,
        12_000_000
    );
    assert_eq!(m.native_copy_cpu_micros_per_row, Some(12.234));
    assert!(m.measurements.windows.sync.value().is_none());
    doc["destination_stats"]["table_row_batches"] = json!(37);
    doc["rows_per_second"] = json!(1000. / 0.0809);
    doc["estimated_mib_per_second"] = json!(1. / 0.0809);
    assert!(decode(&doc).is_ok());
    for key in [
        "pipeline_start_ms",
        "copy_wait_ms",
        "rows_per_second",
        "estimated_mib_per_second",
    ] {
        doc[key] = json!(0)
    }
    let m = decode(&doc).unwrap();
    assert!(m.derived_operational_rows_per_second.is_none());
    assert_eq!(
        json!(m)["measurements"]["windows"]["operational_copy_ns"]["reason"],
        "insufficient_resolution"
    );
    doc["total_ms"] = json!(u64::MAX);
    assert_eq!(decode(&doc).err(), Some(Problem::Overflow));
    doc["pipeline_start_ms"] = json!(u64::MAX);
    assert_eq!(decode(&doc).err(), Some(Problem::Overflow));
}

#[test]
fn required_schema_treatment_identity_counters_and_units_are_independent() {
    let valid = example();
    for key in valid.as_object().unwrap().keys() {
        let mut d = example();
        d.as_object_mut().unwrap().remove(key);
        assert!(decode(&d).is_err(), "accepted missing {key}");
    }
    for key in valid["destination_stats"].as_object().unwrap().keys() {
        let mut d = example();
        d["destination_stats"].as_object_mut().unwrap().remove(key);
        assert!(decode(&d).is_err(), "accepted missing stats.{key}");
    }
    for (field, v) in [
        ("copied_rows", json!(999)),
        ("copied_rows", json!(1001)),
        ("expected_row_count", json!(999)),
        ("table_ids", json!([43])),
        ("pipeline_id", json!("unknown")),
        ("publication_name", json!("other")),
        ("destination", json!("ducklake")),
        ("max_table_sync_workers", json!(2)),
        ("benchmark", json!("other")),
        ("memory_backpressure_enabled", json!(false)),
        ("rows_per_second", json!(-1)),
        ("total_ms", json!(10)),
        ("copy_wait_ms", json!(0.08)),
        ("shutdown_ms", json!("0")),
        ("copy_cpu_ms", json!(null)),
        ("copy_cpu_micros_per_row", json!(1000)),
        ("retries", json!(1)),
        ("errors", json!(1)),
        ("finished_copy", json!(true)),
    ] {
        let mut d = example();
        d[field] = v;
        assert!(decode(&d).is_err(), "{field}");
    }
    for (key, n) in [
        ("table_rows", 999),
        ("table_rows", 1001),
        ("table_row_batches", 0),
        ("table_row_batches", 1001),
        ("cdc_data_events", 1),
        ("table_row_bytes", 7),
    ] {
        let mut d = example();
        d["destination_stats"][key] = json!(n);
        assert_eq!(decode(&d).err(), Some(Problem::Counts));
    }
    assert!(report::decode(valid.to_string().as_bytes(), 42, 999).is_err());
    assert!(report::decode(valid.to_string().as_bytes(), 44, 1000).is_err());
    let mut absent = valid;
    for k in ["copy_cpu_ms", "copy_cpu_micros_per_row"] {
        absent.as_object_mut().unwrap().remove(k);
    }
    assert!(
        decode(&absent)
            .unwrap()
            .measurements
            .copy_process_cpu_ns
            .value()
            .is_none()
    );
}

#[test]
fn only_a_complete_bounded_private_report_can_escape() {
    for (data, problem) in [
        (vec![], Problem::EmptyReport),
        (b"{}".to_vec(), Problem::IncompleteReport),
        (b"{\n".to_vec(), Problem::Schema),
        (format!("{SECRET}\n").into_bytes(), Problem::SensitiveReport),
        (vec![b'a'; 65537], Problem::ReportQuota),
    ] {
        let root = tempfile::tempdir().unwrap();
        let file = report::Reserved::new(root.path()).unwrap();
        let path = root.path().join("report.json");
        fs::write(&path, data).unwrap();
        assert!(report::Reserved::new(root.path()).is_err());
        let mut out = Observation::default();
        out.collect(file, SECRET, 42, 1000);
        assert_eq!(out.primary, Some(problem));
        assert!(out.raw.is_none() && !json!(out).to_string().contains(SECRET));
    }
    for action in ["missing", "symlink", "replace", "hardlink"] {
        let root = tempfile::tempdir().unwrap();
        let file = report::Reserved::new(root.path()).unwrap();
        let path = root.path().join("report.json");
        let old = root.path().join("old");
        fs::rename(&path, &old).unwrap();
        match action {
            "missing" => (),
            "symlink" => symlink(&old, &path).unwrap(),
            "replace" => fs::write(&path, b"{}\n").unwrap(),
            _ => fs::hard_link(&old, &path).unwrap(),
        }
        assert!(file.read(SECRET).is_err());
    }
}

fn child(script: &str, limit: Duration, cancel: bool) -> Observation {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = process::command(Path::new("/usr/bin/python3"), dir.path(), "owner");
    let file = report::Reserved::new(dir.path()).unwrap();
    let source = format!(
        "import os,sys,time,signal\nreport=b'{}\\n'\n{script}",
        example()
    );
    cmd.args(["-c", &source]);
    let mut out = Observation::default();
    let mut registrations = 0;
    supervise::run(
        &mut cmd,
        &mut out,
        limit,
        Duration::from_millis(100),
        |owner| {
            if let Some(owner) = owner {
                registrations += 1;
                assert_eq!(owner.alive(), Ok(true));
            }
            if cancel && dir.path().join("ready").exists() {
                return Err(Fault::Cancelled);
            }
            Ok(())
        },
    );
    out.collect(file, SECRET, 42, 1000);
    assert_eq!(registrations, 1);
    assert!(out.process.group_released, "{}", json!(out));
    assert!(!json!(out).to_string().contains(SECRET));
    out
}

#[test]
fn both_streams_are_drained_and_never_retained() {
    let observed = child(
        r#"
for i in range(24):
    os.write(1,b'x'*8192)
    os.write(2,b'y'*8192)
for fd in (1,2):
    os.write(fd,b'split-private-')
    os.write(fd,b'test-password')
with open('report.json','wb') as f:
    f.write(report[:15])
    f.flush()
    f.write(report[15:])
"#,
        Duration::from_secs(5),
        false,
    );
    assert!(observed.success());
    assert!(observed.process.stdout_bytes > 180000 && observed.process.stderr_bytes > 180000);
    assert!(observed.process.lifetime_cpu_ns.is_some());
    assert!(
        !String::from_utf8(observed.raw.unwrap())
            .unwrap()
            .contains(SECRET)
    );
}

#[test]
fn nonzero_signal_missing_report_deadline_cancellation_and_flood_are_terminal() {
    for (script, why) in [
        ("pass", Problem::EmptyReport),
        (
            "open('report.json','wb').write(report)\nsys.exit(9)",
            Problem::Exit,
        ),
        ("os.kill(os.getpid(),9)", Problem::Signal),
        (
            "signal.signal(signal.SIGTERM,signal.SIG_IGN)\nopen('ready','w').close()\ntime.sleep(30)",
            Problem::Monitor(Fault::Cancelled),
        ),
        ("time.sleep(30)", Problem::Monitor(Fault::Deadline)),
        (
            "while True:\n os.write(1,b'x'*8192)\n os.write(2,b'y'*8192)",
            Problem::CaptureQuota,
        ),
    ] {
        let deadline = why == Problem::Monitor(Fault::Deadline);
        let cancel = why == Problem::Monitor(Fault::Cancelled);
        let out = child(
            script,
            if deadline {
                Duration::from_millis(150)
            } else {
                Duration::from_secs(15)
            },
            cancel,
        );
        assert_eq!(out.primary, Some(why), "{}", json!(out));
        assert!(!out.success());
        if cancel {
            assert!(out.process.kill_requested)
        }
        if deadline {
            assert!(out.process.elapsed_ns.unwrap() >= 150_000_000)
        }
        if why == Problem::Exit {
            assert!(out.raw.is_some());
            assert_eq!(out.process.exit_code, Some(9))
        }
    }
}

#[test]
fn descendant_cannot_hold_a_pipe_or_escape_the_owned_group() {
    // Only the isolated test subprocess changes its Linux subreaper flag.
    if std::env::var_os("LAB_DESCENDANT_TEST").is_none() {
        let status = Command::new(std::env::current_exe().unwrap())
            .env("LAB_DESCENDANT_TEST", "1")
            .args([
                "--exact",
                "cluster::driver::tests::descendant_cannot_hold_a_pipe_or_escape_the_owned_group",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    rustix::process::set_child_subreaper(Some(rustix::process::Pid::INIT)).unwrap();
    let observed = child(
        "if os.fork()==0: time.sleep(30)\nos._exit(0)",
        Duration::from_secs(3),
        false,
    );
    assert_eq!(observed.primary, Some(Problem::Descendant));
    assert!(observed.process.term_requested);
    assert!(!observed.process.stdout_eof);
}

#[test]
fn argv_uses_only_the_current_endpoint_and_effective_volume() {
    let cmd = command(
        Path::new("/unused"),
        Path::new("/tmp"),
        "owner",
        5678,
        SECRET,
        99,
        2719,
    );
    let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
    for pair in [
        ["--host", "127.0.0.1"],
        ["--port", "5678"],
        ["--table-ids", "99"],
        ["--expected-row-count", "2719"],
        ["--publication-name", "bench_pub"],
        ["--password", SECRET],
        ["--destination", "null"],
        ["--max-copy-connections-per-table", "1"],
        ["--max-table-sync-workers", "1"],
    ] {
        assert_eq!(args.windows(2).filter(|w| *w == pair).count(), 1);
    }
    assert!(
        !cmd.get_envs()
            .any(|(key, _)| key.as_encoded_bytes().starts_with(b"PG"))
    );
}
