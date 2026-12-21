// Only the ETL identifiers and the tracing sink are stand-ins. Exercise the
// exact emitted fields, including records from dropping unfinished operations.
extern crate self as tracing;
mod destination {
    pub type TableCopyAttemptId = u64;
    pub type TableCopyBatchId = u64;
}
pub mod field {
    pub fn display(v: u64) -> u64 {
        v
    }
}
use lab_copy::{LabPartition, LabWrite};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    time::{Duration, Instant},
};

type Event = BTreeMap<&'static str, String>;
thread_local! { static EVENTS: RefCell<Vec<Event>> = RefCell::default(); }
#[macro_export]
macro_rules! info {
    (target: "etl_lab", $($name:ident = $value:expr,)* $event:literal $(,)?) => {
        $crate::EVENTS.with_borrow_mut(|events| events.push(
            std::collections::BTreeMap::from([("event", $event.to_owned()),
                $((stringify!($name), format!("{:?}", $value)),)*])
        ))
    }
}
fn events() -> Vec<Event> {
    EVENTS.take()
}
fn clock() -> impl Fn(u64) -> Instant {
    let zero = Instant::now();
    move |ms| zero + Duration::from_millis(ms)
}
fn ns(ms: u64) -> String {
    format!("Some({})", ms * 1_000_000)
}

#[test]
fn ready_and_successive_pending_including_terminal_polls() {
    let t = clock();
    for outcome in ["eof", "source_error"] {
        let mut p = LabPartition::new(1, 0);
        p.poll(t(0), t(1), false);
        p.poll(t(1), t(2), true);
        p.poll(t(5), t(6), true);
        p.poll(t(9), t(10), false);
        p.outcome = outcome;
        drop(p);
        let got = events();
        assert_eq!(got.len(), 1);
        let e = &got[0];
        assert_eq!(e["polls"], "4");
        assert_eq!(e["poll_ns"], ns(4));
        assert_eq!(e["local_pending_count"], "2");
        assert_eq!(e["local_pending_ns"], ns(6));
        assert_eq!(e["cross_flush_pending_ns"], "None");
        assert_eq!(e["pending_open_ns"], "None");
        assert_eq!(e["end"], format!("{outcome:?}"));
    }
}

#[test]
fn slow_consumer_does_not_transfer_pending_to_next_batch() {
    let t = clock();
    for reason in ["deadline", "pressure"] {
        let mut p = LabPartition::new(7, 3);
        p.poll(t(0), t(0), false);
        p.poll(t(0), t(0), true);
        p.flush(reason, t(5));
        p.batch.id = Some(41);
        p.consumer_done(t(205));
        p.poll(t(205), t(205), false);
        p.flush("target", t(206));
        p.batch.id = Some(42);
        p.consumer_done(t(210));
        p.poll(t(215), t(215), false);
        p.flush("eof", t(216));
        p.consumer_done(t(217));
        p.outcome = "eof";
        drop(p);
        let got = events();
        assert_eq!(got.len(), 3);
        assert_eq!(got[0]["flush"], format!("Some({reason:?})"));
        assert_eq!(got[0]["batch"], "Some(41)");
        assert_eq!(got[0]["cross_flush_pending_ns"], ns(205));
        assert_eq!(got[0]["consumer_ns"], ns(200));
        assert_eq!(got[1]["consumer_ns"], ns(4));
        assert_eq!(got[1]["batch"], "Some(42)");
        assert_eq!(got[1]["flush"], "Some(\"target\")");
        assert_eq!(got[2]["flush"], "Some(\"eof\")");
        assert!(
            got[1..]
                .iter()
                .all(|e| e["cross_flush_pending_ns"] == "None")
        );
        assert!(got.iter().all(|e| e["local_pending_count"] == "0"));
    }
}

#[test]
fn paused_after_pressure_and_pending_again() {
    let t = clock();
    let mut p = LabPartition::new(1, 0);
    p.poll(t(0), t(1), true);
    p.flush("pressure", t(3));
    p.consumer_done(t(8));
    p.poll(t(30), t(31), true);
    p.poll(t(31), t(32), false);
    drop(p);
    let got = events();
    assert_eq!(got[0]["cross_flush_pending_ns"], ns(29));
    assert_eq!(got[0]["consumer_ns"], ns(5));
    assert_eq!(got[1]["local_pending_ns"], ns(0));
    assert_eq!(got[1]["local_pending_count"], "1");
}

#[test]
fn cancellation_and_independent_partitions_and_restarts() {
    let now = Instant::now();
    let mut a = LabPartition::new(8, 0);
    let mut b = LabPartition::new(8, 1);
    a.poll(now, now, true);
    b.poll(now, now, true);
    a.flush("deadline", now);
    drop(a);
    drop(b);
    drop(LabPartition::new(9, 0));
    let got = events();
    assert_eq!(got.len(), 3);
    for e in &got[..2] {
        assert_eq!(e["attempt"], "8");
        assert_eq!(e["end"], "\"incomplete\"");
        assert_ne!(e["pending_open_ns"], "None");
        assert_eq!(e["cross_flush_pending_ns"], "None");
        assert_eq!(e["local_pending_count"], "0");
    }
    assert_eq!(got[0]["partition"], "0");
    assert_ne!(got[0]["consumer_open_ns"], "None");
    assert_eq!(got[0]["consumer_ns"], "None");
    assert_eq!(got[1]["partition"], "1");
    assert_eq!(got[1]["consumer_open_ns"], "None");
    assert_eq!(got[2]["attempt"], "9");
    assert_eq!(got[2]["pending_open_ns"], "None");
}

#[test]
fn closed_cancelled_and_failed_writes_never_submit() {
    let t = clock();
    for id in 0..4 {
        let mut w = LabWrite::new(1, Some(id), t(0));
        w.admitting(t(2));
        if id > 0 {
            w.acquired(t(7), id == 1);
        }
        if id > 1 {
            w.invoked(t(8));
        }
        if id == 3 {
            w.returned(t(10), false);
        }
    }
    let got = events();
    assert_eq!(got.len(), 4);
    assert_eq!(got[0]["admission"], "\"awaiting\"");
    assert_eq!(got[0]["admission_ns"], "None");
    assert_eq!(got[1]["admission"], "\"closed\"");
    assert_eq!(got[1]["admission_ns"], ns(5));
    for e in &got[..2] {
        assert_eq!(e["method"], "\"not_invoked\"");
        assert_eq!(e["invoked_ns"], "None");
    }
    assert_eq!(got[2]["method"], "\"incomplete\"");
    assert_eq!(got[3]["method"], "\"error\"");
    assert_eq!(got[3]["method_ns"], ns(2));
    assert!(got.iter().all(|e| e["completion"] == "\"unobserved\""));
}

#[test]
fn submission_is_independent_of_signal_and_resumption() {
    let t = clock();
    for (id, status, sent) in [
        (Some(1), Some("accepted"), Some(3)),
        (Some(2), Some("durable"), Some(20)),
        (Some(3), Some("error"), Some(4)),
        (Some(4), Some("error"), None),
        (Some(5), None, None),
        (None, Some("durable"), Some(21)),
    ] {
        let mut w = LabWrite::new(8, id, t(0));
        if id.is_some() {
            w.admitting(t(0));
            w.acquired(t(1), false);
        }
        w.invoked(t(2));
        w.returned(t(6), true);
        if let Some(status) = status {
            w.received(sent.map(&t), t(30), status);
        }
    }
    let got = events();
    assert_eq!(got.len(), 6);
    for (idx, e) in got.iter().enumerate() {
        assert_eq!(e["attempt"], "8");
        assert_eq!(e["method"], "\"submitted\"");
        assert_eq!(e["method_ns"], ns(4));
        assert_eq!(e["batch"], format!("{:?}", (idx < 5).then_some(idx + 1)));
    }
    assert_eq!(got[0]["completion"], "\"accepted\"");
    assert_eq!(got[0]["sender_ns"], ns(3)); // synchronous signal before return
    assert_eq!(got[1]["completion"], "\"durable\"");
    assert_eq!(got[1]["sender_ns"], ns(20));
    assert_eq!(got[1]["resumed_ns"], ns(30));
    assert_eq!(got[2]["completion"], "\"error\"");
    assert_eq!(got[3]["completion"], "\"channel_closed\"");
    assert_eq!(got[3]["sender_ns"], "None");
    assert_eq!(got[3]["resumed_ns"], ns(30));
    assert_eq!(got[4]["completion"], "\"unobserved\"");
    assert_eq!(got[4]["resumed_ns"], "None");
    assert_eq!(got[5]["kind"], "\"barrier\"");
    assert_eq!(got[5]["admission"], "\"not_applicable\"");
    assert_eq!(got[5]["completion"], "\"durable\"");
}

#[test]
fn ready_alone_and_duration_overflow() {
    let now = Instant::now();
    let mut p = LabPartition::new(1, 0);
    p.poll(now, now, false);
    p.batch.accumulation = Duration::MAX;
    drop(p);
    let got = events();
    let e = &got[0];
    assert_eq!(e["polls"], "1");
    assert_eq!(e["poll_ns"], ns(0));
    assert_eq!(e["local_pending_count"], "0");
    assert_eq!(e["pending_open_ns"], "None");
    assert_eq!(e["accumulation_ns"], "None");
}

#[test]
fn terminal_exit_after_flush_does_not_invent_a_poll() {
    let now = Instant::now();
    for outcome in ["error", "closed", "incomplete"] {
        let mut p = LabPartition::new(1, 0);
        p.poll(now, now, true);
        p.flush("pressure", now);
        p.outcome = outcome;
        drop(p);
        let got = events();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["end"], format!("{outcome:?}"));
        assert_ne!(got[0]["pending_open_ns"], "None");
        assert_ne!(got[0]["consumer_open_ns"], "None");
        assert_eq!(got[0]["cross_flush_pending_ns"], "None");
        assert_eq!(got[0]["local_pending_count"], "0");
        assert_eq!(got[0]["batch"], "None");
    }
}
