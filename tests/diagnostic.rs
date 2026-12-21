//! Compile the adapter's own state and event emission without linking ETL into the Lab.
use std::{fs, path::Path, process::Command};

const PATCH: &str = include_str!("../src/build/diagnostic.patch");

#[test]
fn diagnostic_events() {
    // The inline module is one addition to lib.rs. Keep the Tokio scope outside it.
    let additions = PATCH
        .split("diff --git ")
        .find(|s| s.starts_with("a/crates/etl/src/lib.rs "))
        .unwrap()
        .lines()
        .filter_map(|s| s.strip_prefix('+'))
        .collect::<Vec<_>>()
        .join("\n");
    let start = additions
        .find("mod lab_copy {")
        .expect("partition and write probes");
    let end = additions.find("tokio::task_local!").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("events.rs");
    let exe = dir.path().join("events");
    fs::write(
        &source,
        [&additions[start..end], include_str!("diagnostic/cases.rs")].concat(),
    )
    .unwrap();
    let rustc = Path::new(env!("CARGO")).with_file_name("rustc");
    assert!(
        Command::new(rustc)
            .args(["--edition=2024", "--test"])
            .arg(source)
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap()
            .success()
    );
    assert!(Command::new(exe).status().unwrap().success());
}

#[test]
fn probes_follow_the_upstream_control_flow() {
    // The state tests supply timestamps. Also pin the wiring to the actual await/return sites.
    let section = |name: &str| {
        PATCH
            .split("diff --git ")
            .find(|s| s.starts_with(name))
            .unwrap()
            .lines()
            .filter(|line| !line.starts_with('-'))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let copy = section("a/crates/etl/src/replication/table_sync/copy.rs ");
    let mut rest = copy.as_str();
    for boundary in [
        "copy_attempt.next_batch_id()",
        "lab_write.admitting(",
        "writes_closed.read().await",
        "lab_write.acquired(",
        "if *writes_closed",
        "return Ok(progress)",
        "lab_write.invoked(",
        ".write_table_rows(",
        "lab_write.returned(",
        "lab_result?",
        "pending_flush_result.await",
        "lab_write.received(",
        "let write_status = result?",
    ] {
        rest = rest
            .split_once(boundary)
            .unwrap_or_else(|| panic!("missing or misplaced {boundary}"))
            .1;
    }
    assert!(!copy.contains("\"dispatch\""));
    assert!(copy.contains("p.consumer_done(Instant::now())"));
    let source = section("a/crates/etl/src/postgres/stream/table_copy.rs ");
    assert_eq!(source.matches("this.stream.poll_next(cx)").count(), 1);
    assert!(source.contains("p.poll(start, end, item.is_pending())"));
    let stream = section("a/crates/etl/src/runtime/concurrency/stream.rs ");
    for (reason, count) in [("pressure", 2), ("deadline", 1), ("target", 1), ("eof", 1)] {
        assert_eq!(
            stream.matches(&format!("p.flush(\"{reason}\"")).count(),
            count
        );
    }
    let completion = section("a/crates/etl/src/destination/async_result.rs ");
    assert!(completion.contains("lab_sent: false"));
    assert!(completion.contains("lab_sent: true"));
    let barrier = section("a/crates/etl/src/replication/table_sync/mod.rs ");
    assert!(barrier.contains("lab_write.received("));
    assert!(!barrier.contains("lab_write.admitting("));
}
