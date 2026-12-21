use etl_performance::{
    Digest256, V1,
    config::{Config, Overrides, Resolved},
    identity::*,
    measurement::{
        Measurement::{self, *},
        *,
    },
    outcome::{Check::*, NotApplicable as NoPersistence, *},
    plan::{Destination, Mode, Workload},
};
use std::path::Path;

fn smoke(mode: Mode) -> Resolved {
    Config::parse(include_str!("../plans/smoke.toml"))
        .unwrap()
        .resolve(
            Path::new("/lab/plans"),
            Overrides {
                mode: Some(mode),
                ..Overrides::default()
            },
        )
        .unwrap()
}

fn trial() -> TrialId {
    TrialId {
        experiment_id: 1.try_into().unwrap(),
        run_id: 2.try_into().unwrap(),
    }
}

fn evidence() -> Measurement<DataEvidence> {
    evidence_with_rows(1000)
}

fn evidence_with_rows(rows: u64) -> Measurement<DataEvidence> {
    Observed {
        value: DataEvidence {
            rows: Rows(rows),
            ordered_sha256: Digest256::of(b"ordered"),
        },
    }
}

fn result() -> TrialResult {
    let timers = StockTimers {
        pipeline_start_ms: 2,
        copy_wait_ms: 3,
    };
    let duration = |ms| Observed {
        value: WallNs::between(0, ms * 1_000_000u64).unwrap(),
    };
    TrialResult {
        trial: trial(),
        schema_version: V1,
        plan_sha256: smoke(Mode::Stock).plan().digest().clone(),
        revision_role: RevisionRole::Primary,
        width: Workload::Int4Array8,
        treatment: Treatment::Stock {
            uninstrumented_build: Observed {
                value: Digest256::of(b"fixture"),
            },
        },
        execution: Execution::Succeeded,
        observation: Observation::Complete,
        validation: Validation {
            schema_version: V1,
            expected: evidence(),
            source: evidence(),
            source_truth: Passed,
            dispatch_counts_and_input_agreement: Passed,
            completion: Passed,
            sink: SinkValidation::Null {
                persistent_data: NoPersistence::NotApplicable,
            },
        },
        cleanup: Cleanup::Released,
        copy_attempts: Unavailable {
            reason: Missing::NotInstrumented,
        },
        measurements: Observed {
            value: Measurements {
                windows: Windows {
                    process_startup_ns: Unavailable {
                        reason: Missing::UnalignedClocks,
                    },
                    destination_init_ns: Unavailable {
                        reason: Missing::InsufficientResolution,
                    },
                    pipeline_startup_ns: duration(2),
                    copy_wait_ns: duration(3),
                    operational_copy_ns: timers.operational_copy(),
                    sync: Unavailable {
                        reason: Missing::NotInstrumented,
                    },
                    ready_observation_ns: Unavailable {
                        reason: Missing::NotInstrumented,
                    },
                    shutdown_ns: duration(1),
                },
                native_timers: Observed { value: timers },
                copy_process_cpu_ns: Observed {
                    value: CpuNs(6_000_000),
                },
                child_exit_peak_rss_bytes: Observed {
                    value: MemoryBytes(123456),
                },
                source_copy_payload_bytes: Unavailable {
                    reason: Missing::NotInstrumented,
                },
                estimated_decoded_bytes: Observed {
                    value: EstimatedDecodedBytes(176000),
                },
                persisted_file_bytes: Measurement::NotApplicable,
                dispatched_rows: Observed { value: Rows(1000) },
                nonempty_batches: Observed { value: Batches(1) },
            },
        },
    }
}

fn round_trip(r: &TrialResult) {
    let json = serde_json::to_value(r).unwrap();
    let decoded: TrialResult = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(&decoded, r);
    for field in ["/schema_version", "/validation/schema_version"] {
        let mut bad = json.clone();
        *bad.pointer_mut(field).unwrap() = 2.into();
        assert!(serde_json::from_value::<TrialResult>(bad).is_err());
    }
}

#[test]
fn finished_copy_has_no_sync_evidence() {
    let mut r = result();
    let plan = smoke(Mode::Stock);
    r.check_contract(plan.plan()).unwrap();
    round_trip(&r);
    let mut m = *r.measurements.value().unwrap();
    assert!(m.windows.sync.value().is_none());
    assert!(matches!(
        m.windows.operational_copy_ns,
        Approximate {
            formula: Formula::RoundedStartupPlusWait,
            ..
        }
    ));
    assert_eq!(
        m.windows.operational_copy_ns.value().unwrap().0.get(),
        5_000_000
    );
    let derived = |ns| Derived {
        formula: Formula::MonotonicDifference,
        value: WallNs::between(0, ns).unwrap(),
    };
    m.windows.sync = Observed {
        value: Synchronization {
            endpoint: SyncEndpoint::SyncDone,
            post_copy_handoff_ns: derived(10),
            synchronization_ns: derived(5_000_010),
        },
    };
    assert!(m.windows.ready_observation_ns.value().is_none());
    r.measurements = Observed { value: m };
    assert!(r.check_contract(plan.plan()).is_err());
    assert!(serde_json::from_str::<SyncEndpoint>("\"finished_copy\"").is_err());
    assert_ne!(SyncEndpoint::Ready, SyncEndpoint::SyncDone);
}

#[test]
fn diagnostic_stays_separate_even_when_qualified() {
    let mut r = result();
    let diagnostic = smoke(Mode::Diagnostic);
    r.plan_sha256 = diagnostic.plan().digest().clone();
    assert!(r.check_contract(diagnostic.plan()).is_err());
    r.treatment = Treatment::Diagnostic {
        availability: Availability::Available,
        activation: Activation::Enabled {
            build_sha256: Digest256::of(b"probe"),
            probe_settings_sha256: Digest256::of(b"settings"),
        },
        qualification: Qualification::Qualified,
    };
    r.check_contract(diagnostic.plan()).unwrap();
    round_trip(&r);
    r.plan_sha256 = smoke(Mode::Stock).plan().digest().clone();
    assert!(r.check_contract(smoke(Mode::Stock).plan()).is_err());
}

#[test]
fn cleanup_and_observation_never_replace_execution() {
    let mut r = result();
    r.cleanup = Cleanup::Failed {
        first: Resource::Cluster,
        additional: vec![Resource::Directory],
    };
    for execution in [
        Execution::Succeeded,
        Execution::TimedOut,
        Execution::Cancelled,
        Execution::Failed,
    ] {
        r.execution = execution;
        if execution != Execution::Succeeded {
            r.observation = Observation::Incomplete;
            r.measurements = Unavailable {
                reason: Missing::Censored,
            };
            r.validation.completion = Incomplete;
        }
        round_trip(&r);
    }
}

#[test]
fn incorrect_or_incomplete_readback_survives_successful_exit() {
    let mut r = result();
    r.validation.sink = SinkValidation::Ducklake {
        reader_sha256: Observed {
            value: Digest256::of(b"reader"),
        },
        readback: evidence(),
        durable_finish: Passed,
        logical_types: Passed,
        counts_and_unique_keys: Passed,
        values_nulls_lengths_and_order: Passed,
        eof: Incomplete,
        reader_exit: Passed,
    };
    assert_eq!(r.validation.outcome(), Incomplete);
    if let SinkValidation::Ducklake {
        values_nulls_lengths_and_order,
        ..
    } = &mut r.validation.sink
    {
        *values_nulls_lengths_and_order = Incorrect;
    }
    assert_eq!(r.validation.outcome(), Incorrect);
    assert_eq!(r.execution, Execution::Succeeded);
    let json = serde_json::to_value(&r.validation).unwrap();
    assert_eq!(
        serde_json::from_value::<Validation>(json.clone()).unwrap(),
        r.validation
    );
    let mut bad = json;
    bad["sink"]["destination"] = "null".into();
    assert!(serde_json::from_value::<Validation>(bad).is_err());
}

#[test]
fn ambiguous_batches_fresh_snapshots_and_actual_retries() {
    let mut copies = CopyAttempts::new(trial());
    let mut original = copies.fresh().unwrap();
    let mut prepared = original.prepare().unwrap();
    let proof = || RetryProof::SamePreparedBatchWithUnchangedSchemaRowsAndOrder;
    assert_eq!(prepared.retry(proof()), Err(RetryError::NoPriorWrite));
    let failed = prepared.first_write().unwrap();
    assert!(prepared.first_write().is_none());
    let accepted = WriteAttempt {
        id: prepared.retry(proof()).unwrap(),
        outcome: WriteOutcome::Accepted,
        elapsed: Unavailable {
            reason: Missing::LostObservation,
        },
        backoff_before: Unavailable {
            reason: Missing::LostObservation,
        },
    };
    assert_ne!(failed, accepted.id);
    assert_ne!(accepted.outcome, WriteOutcome::Durable);
    let other = original.prepare().unwrap();
    assert_ne!(prepared.id(), other.id());
    let mut restarted = copies.fresh().unwrap();
    assert_ne!(original.id(), restarted.id());
    assert_ne!(prepared.id(), restarted.prepare().unwrap().id());
    let shared = SharedOperation::new(
        OperationId::Commit(trial(), 1.try_into().unwrap()),
        Observed {
            value: WallNs::between(30, 60).unwrap(),
        },
        BatchLinks::Observed([prepared.id(), other.id(), prepared.id()].into()),
    )
    .unwrap();
    let BatchLinks::Observed(links) = shared.covered_batches() else {
        panic!()
    };
    assert_eq!(links.len(), 2);
    assert_eq!(shared.elapsed.value().unwrap().0.get(), 30);
}

#[test]
fn stock_sums_cannot_be_promoted_to_direct_observations() {
    let mut r = result();
    let mut data = *r.measurements.value().unwrap();
    data.windows.operational_copy_ns = Observed {
        value: WallNs::between(0, 5_000_000).unwrap(),
    };
    r.measurements = Observed { value: data };
    assert!(r.check_contract(smoke(Mode::Stock).plan()).is_err());
}

#[test]
fn digest_mismatch_and_absent_evidence_cannot_pass_even_at_equal_counts() {
    let mut validation = result().validation;
    assert_eq!(validation.outcome(), Passed);
    validation.source = Unavailable {
        reason: Missing::LostObservation,
    };
    assert_eq!(validation.outcome(), Incomplete);
    validation.source = Observed {
        value: DataEvidence {
            rows: Rows(1000),
            ordered_sha256: Digest256::of(b"changed"),
        },
    };
    assert_eq!(validation.outcome(), Incorrect);
}

fn measurements(r: &mut TrialResult) -> &mut Measurements {
    let Observed { value } = &mut r.measurements else {
        panic!("expected the observed measurement fixture")
    };
    value
}

#[test]
fn dispatch_agreement_requires_consistent_counts() {
    let plan = smoke(Mode::Stock);
    for (input, dispatched) in [
        (1000, 999),
        (1000, 1001),
        (1000, 0),
        (0, 0),
        (999, 1000),
        (999, 999),
    ] {
        let mut r = result();
        r.validation.source = evidence_with_rows(input);
        measurements(&mut r).dispatched_rows = Observed {
            value: Rows(dispatched),
        };
        if input != 1000 {
            r.validation.source_truth = Incorrect;
        }
        let original = r.clone();
        assert!(
            r.check_contract(plan.plan()).is_err(),
            "input {input}, dispatched {dispatched}"
        );
        assert_eq!(r, original);

        r.validation.dispatch_counts_and_input_agreement = Incorrect;
        r.check_contract(plan.plan()).unwrap();
        assert_eq!(r.validation.outcome(), Incorrect);
        assert_eq!(r.execution, Execution::Succeeded);
        round_trip(&r);
    }
}

#[test]
fn final_dispatch_requires_consistent_nonempty_batches() {
    let plan = smoke(Mode::Stock);
    for (batches, valid) in [
        (1, true),
        (500, true),
        (1000, true),
        (0, false),
        (1001, false),
    ] {
        let mut r = result();
        measurements(&mut r).nonempty_batches = Observed {
            value: Batches(batches),
        };
        assert_eq!(r.validation.outcome(), Passed);
        round_trip(&r);
        assert_eq!(
            r.check_contract(plan.plan()).is_ok(),
            valid,
            "{batches} batches"
        );

        r.validation.dispatch_counts_and_input_agreement = Incorrect;
        r.check_contract(plan.plan()).unwrap();
        assert_eq!(r.validation.outcome(), Incorrect);
        round_trip(&r);
    }
}

#[test]
fn dispatch_preserves_partial_and_missing_counters() {
    let plan = smoke(Mode::Stock);
    let mut r = result();
    measurements(&mut r).nonempty_batches = Approximate {
        value: Batches(0),
        formula: Formula::SampledPeak,
    };
    r.check_contract(plan.plan()).unwrap();
    measurements(&mut r).nonempty_batches = Unavailable {
        reason: Missing::LostObservation,
    };
    r.check_contract(plan.plan()).unwrap();
    measurements(&mut r).dispatched_rows = Unavailable {
        reason: Missing::LostObservation,
    };
    assert!(r.check_contract(plan.plan()).is_err());
    r.validation.dispatch_counts_and_input_agreement = Incomplete;
    r.check_contract(plan.plan()).unwrap();
    round_trip(&r);

    let mut partial = result();
    partial.observation = Observation::Incomplete;
    measurements(&mut partial).nonempty_batches = Observed { value: Batches(0) };
    partial.check_contract(plan.plan()).unwrap();
    round_trip(&partial);
}

#[test]
fn a_failed_dispatch_check_cannot_hide_a_contradictory_source_pass() {
    let mut r = result();
    r.validation.dispatch_counts_and_input_agreement = Incorrect;
    r.validation.source = evidence_with_rows(999);
    assert!(r.check_contract(smoke(Mode::Stock).plan()).is_err());
}

#[test]
fn ducklake_readback_and_dispatch_are_separate_checks() {
    let plan = Config::parse(include_str!("../plans/smoke.toml"))
        .unwrap()
        .resolve(
            Path::new("/lab/plans"),
            Overrides {
                destination: Some(Destination::Ducklake),
                ..Overrides::default()
            },
        )
        .unwrap();
    let mut r = result();
    r.plan_sha256 = plan.plan().digest().clone();
    measurements(&mut r).persisted_file_bytes = Observed {
        value: PersistedFileBytes(457),
    };
    r.validation.sink = SinkValidation::Ducklake {
        reader_sha256: Observed {
            value: Digest256::of(b"reader"),
        },
        readback: evidence(),
        durable_finish: Passed,
        logical_types: Passed,
        counts_and_unique_keys: Passed,
        values_nulls_lengths_and_order: Passed,
        eof: Passed,
        reader_exit: Passed,
    };
    r.check_contract(plan.plan()).unwrap();
    assert_eq!(r.validation.outcome(), Passed);
    let mut impossible = r.clone();
    measurements(&mut impossible).nonempty_batches = Observed {
        value: Batches(1001),
    };
    round_trip(&impossible);
    assert!(impossible.check_contract(plan.plan()).is_err());
    if let SinkValidation::Ducklake { readback, .. } = &mut r.validation.sink {
        *readback = evidence_with_rows(999);
    }
    assert!(r.check_contract(plan.plan()).is_err());
    let SinkValidation::Ducklake {
        counts_and_unique_keys,
        ..
    } = &mut r.validation.sink
    else {
        unreachable!()
    };
    *counts_and_unique_keys = Incorrect;
    r.check_contract(plan.plan()).unwrap();
    assert_eq!(r.validation.outcome(), Incorrect);
    measurements(&mut r).dispatched_rows = Observed { value: Rows(999) };
    assert!(r.check_contract(plan.plan()).is_err());
}

#[test]
fn missing_counts_preserve_incomplete_results_and_never_supply_a_zero() {
    let plan = smoke(Mode::Stock);
    let mut r = result();
    assert_eq!(r.validation.outcome(), Passed);
    r.check_contract(plan.plan()).unwrap();

    measurements(&mut r).dispatched_rows = Unavailable {
        reason: Missing::LostObservation,
    };
    assert!(r.check_contract(plan.plan()).is_err());
    r.validation.dispatch_counts_and_input_agreement = Incomplete;
    r.check_contract(plan.plan()).unwrap();
    assert_eq!(r.validation.outcome(), Incomplete);
    round_trip(&r);

    r.validation.source = Unavailable {
        reason: Missing::Censored,
    };
    r.validation.source_truth = Incomplete;
    r.measurements = Unavailable {
        reason: Missing::Censored,
    };
    r.check_contract(plan.plan()).unwrap();
    assert_eq!(r.validation.outcome(), Incomplete);
    r.validation.expected = evidence_with_rows(0);
    assert!(r.check_contract(plan.plan()).is_err());
}

#[test]
fn diagnostic_state_matrix() {
    use Availability::{Available, Incompatible, NotApplicable, Unavailable, Unknown};
    use Qualification::{Qualified, Rejected, Unassessed};

    let plan = smoke(Mode::Diagnostic);
    let mut r = result();
    r.plan_sha256 = plan.plan().digest().clone();
    let enabled = Activation::Enabled {
        build_sha256: Digest256::of(b"probe"),
        probe_settings_sha256: Digest256::of(b"settings"),
    };
    // Allowed qualifications for enabled, not enabled, and unknown activation.
    let all = &[Unassessed, Qualified, Rejected][..];
    let none = &[][..];
    let pending = &[Unassessed][..];
    for (availability, allowed) in [
        (Available, [all, pending, pending]),
        (Unavailable, [none, pending, none]),
        (Incompatible, [none, pending, none]),
        (Unknown, [none, pending, pending]),
        (NotApplicable, [none, none, none]),
    ] {
        for (activation, allowed) in [enabled.clone(), Activation::NotEnabled, Activation::Unknown]
            .into_iter()
            .zip(allowed)
        {
            for qualification in [Unassessed, Qualified, Rejected] {
                r.treatment = Treatment::Diagnostic {
                    availability,
                    activation: activation.clone(),
                    qualification,
                };
                assert_eq!(
                    r.check_contract(plan.plan()).is_ok(),
                    allowed.contains(&qualification),
                    "{:?}",
                    r.treatment
                );
            }
        }
    }
}

fn observed_ns(ns: u64) -> Measurement<WallNs> {
    Observed {
        value: WallNs::between(0, ns).unwrap(),
    }
}

#[test]
fn stock_components_truncate_individually_even_if_the_sum_matches() {
    let plan = smoke(Mode::Stock);
    for (start, wait, valid) in [
        (2_000_000, 3_000_000, true),
        (2_999_999, 3_999_999, true),
        (1_999_999, 3_000_000, false),
        (2_000_000, 4_000_000, false),
        (3_000_000, 2_000_000, false),
        (100_000_000, 200_000_000, false),
    ] {
        let mut r = result();
        let data = measurements(&mut r);
        data.windows.pipeline_startup_ns = observed_ns(start);
        data.windows.copy_wait_ns = observed_ns(wait);
        let original = r.clone();
        assert_eq!(
            r.check_contract(plan.plan()).is_ok(),
            valid,
            "{start}, {wait}"
        );
        assert_eq!(r, original);
    }
}

#[test]
fn missing_stock_timers_do_not_hide_observed_contradictions() {
    let plan = smoke(Mode::Stock);
    let mut r = result();
    let missing = Unavailable {
        reason: Missing::LostObservation,
    };
    measurements(&mut r).windows.pipeline_startup_ns = missing;
    measurements(&mut r).windows.operational_copy_ns = missing;
    r.check_contract(plan.plan()).unwrap();
    measurements(&mut r).windows.copy_wait_ns = observed_ns(1);
    assert!(r.check_contract(plan.plan()).is_err());
    measurements(&mut r).native_timers = Unavailable {
        reason: Missing::LostObservation,
    };
    r.check_contract(plan.plan()).unwrap();
    measurements(&mut r).windows.operational_copy_ns = observed_ns(1);
    assert!(r.check_contract(plan.plan()).is_err());
}

#[test]
fn truncated_zero_and_overflow_do_not_wrap() {
    let plan = smoke(Mode::Stock);
    let max_ms = u64::MAX / 1_000_000;
    for (ms, ns, valid) in [
        (0, 999_999, true),
        (0, 1_000_000, false),
        (max_ms, u64::MAX, true),
        (max_ms + 1, u64::MAX, false),
        (u64::MAX, u64::MAX, false),
    ] {
        let mut r = result();
        let data = measurements(&mut r);
        let timers = StockTimers {
            pipeline_start_ms: ms,
            copy_wait_ms: 3,
        };
        data.native_timers = Observed { value: timers };
        data.windows.pipeline_startup_ns = observed_ns(ns);
        data.windows.operational_copy_ns = timers.operational_copy();
        assert_eq!(
            r.check_contract(plan.plan()).is_ok(),
            valid,
            "{ms} ms, {ns} ns"
        );
    }
}

fn diagnostic_result(plan: &Resolved) -> TrialResult {
    let mut r = result();
    r.plan_sha256 = plan.plan().digest().clone();
    r.treatment = Treatment::Diagnostic {
        availability: Availability::Available,
        activation: Activation::Enabled {
            build_sha256: Digest256::of(b"probe"),
            probe_settings_sha256: Digest256::of(b"settings"),
        },
        qualification: Qualification::Unassessed,
    };
    r
}

#[test]
fn separate_diagnostic_clocks_do_not_have_to_match_stock_json() {
    let plan = smoke(Mode::Diagnostic);
    let mut r = diagnostic_result(&plan);
    let windows = &mut measurements(&mut r).windows;
    windows.pipeline_startup_ns = observed_ns(3_000_001);
    windows.copy_wait_ns = observed_ns(4_000_001);
    windows.operational_copy_ns = observed_ns(7_000_002);
    r.check_contract(plan.plan()).unwrap();

    // An explicit claim to have used the native sum is still checkable.
    let value = WallNs::between(0, 7_000_002).unwrap();
    let formula = Formula::RoundedStartupPlusWait;
    for sum in [Approximate { value, formula }, Derived { value, formula }] {
        measurements(&mut r).windows.operational_copy_ns = sum;
        assert!(r.check_contract(plan.plan()).is_err(), "{sum:?}");
    }
}

#[test]
fn native_copy_sum_requires_observed_timers_in_both_modes() {
    let formula = Formula::RoundedStartupPlusWait;
    let value = WallNs::between(0, 5_000_000).unwrap();
    let wrong = Approximate {
        value: WallNs::between(0, 7_000_002).unwrap(),
        formula,
    };
    for mode in [Mode::Stock, Mode::Diagnostic] {
        let plan = smoke(mode);
        let mut r = match mode {
            Mode::Stock => result(),
            Mode::Diagnostic => diagnostic_result(&plan),
        };
        let native = measurements(&mut r).native_timers;
        let estimated = Approximate {
            value: *native.value().unwrap(),
            formula: Formula::SampledPeak,
        };
        let missing = Unavailable {
            reason: Missing::LostObservation,
        };
        for (timers, operational, valid) in [
            (native, Approximate { value, formula }, true),
            (native, Derived { value, formula }, false),
            (native, wrong, false),
            (missing, observed_ns(7_000_002), mode == Mode::Diagnostic),
            (missing, NotApplicable, true),
            (missing, wrong, false),
            (missing, Approximate { value, formula }, false),
            (NotApplicable, Approximate { value, formula }, false),
            (estimated, Approximate { value, formula }, false),
            (missing, Derived { value, formula }, false),
        ] {
            measurements(&mut r).native_timers = timers;
            measurements(&mut r).windows.operational_copy_ns = operational;
            round_trip(&r);
            assert_eq!(
                r.check_contract(plan.plan()).is_ok(),
                valid,
                "{mode:?}, {timers:?}, {operational:?}"
            );
        }
    }
}

#[test]
fn unrepresentable_native_sums_cannot_support_a_duration() {
    let plan = smoke(Mode::Diagnostic);
    let mut r = diagnostic_result(&plan);
    for (pipeline_start_ms, copy_wait_ms, reason) in [
        (0, 0, Missing::InsufficientResolution),
        (u64::MAX, 0, Missing::Overflow),
        (u64::MAX, 1, Missing::Overflow),
    ] {
        let timers = StockTimers {
            pipeline_start_ms,
            copy_wait_ms,
        };
        let data = measurements(&mut r);
        data.native_timers = Observed { value: timers };
        data.windows.operational_copy_ns = Unavailable { reason };
        r.check_contract(plan.plan()).unwrap();
        round_trip(&r);
        measurements(&mut r).windows.operational_copy_ns = Approximate {
            value: WallNs::between(0, 1_000_000).unwrap(),
            formula: Formula::RoundedStartupPlusWait,
        };
        assert!(r.check_contract(plan.plan()).is_err());
    }
}

#[test]
fn shared_operations_enforce_trial_ownership_across_all_operation_kinds() {
    let owner = trial();
    let mut copies = CopyAttempts::new(owner);
    let mut copy = copies.fresh().unwrap();
    let first = copy.prepare().unwrap().id();
    let next = copies.fresh().unwrap().prepare().unwrap().id();
    let sequence = 1.try_into().unwrap();
    for id in [
        OperationId::SharedWrite(owner, sequence),
        OperationId::Transaction(owner, sequence),
        OperationId::Commit(owner, sequence),
        OperationId::Finalization(copy.id(), sequence),
    ] {
        let operation = |links| SharedOperation::new(id, observed_ns(30), links);
        assert!(matches!(
            operation(BatchLinks::Unknown).unwrap().covered_batches(),
            BatchLinks::Unknown
        ));
        assert_eq!(
            operation(BatchLinks::Observed([first].into()))
                .unwrap()
                .id(),
            id
        );
        let op = operation(BatchLinks::Observed([next, first, next].into())).unwrap();
        let BatchLinks::Observed(batches) = op.covered_batches() else {
            panic!()
        };
        assert!(batches.iter().copied().eq([first, next]));
        for foreign in [
            TrialId {
                run_id: 3.try_into().unwrap(),
                ..owner
            },
            TrialId {
                experiment_id: 3.try_into().unwrap(),
                ..owner
            },
        ] {
            let other = CopyAttempts::new(foreign)
                .fresh()
                .unwrap()
                .prepare()
                .unwrap()
                .id();
            assert!(operation(BatchLinks::Observed([other].into())).is_err());
            assert!(operation(BatchLinks::Observed([first, other].into())).is_err());
        }
    }
}
