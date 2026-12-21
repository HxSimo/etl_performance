use etl_performance::{
    Digest256, V1,
    config::{Config, Overrides, Resolved},
    identity::*,
    measurement::{
        Measurement::{self, *},
        *,
    },
    outcome::{Check::*, NotApplicable as NoPersistence, *},
    plan::{Mode, Workload},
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
    Observed {
        value: DataEvidence {
            rows: Rows(1000),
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
    let shared = SharedOperation {
        id: OperationId::Commit(trial(), 1.try_into().unwrap()),
        elapsed: Observed {
            value: WallNs::between(30, 60).unwrap(),
        },
        covered_batches: BatchLinks::Observed([prepared.id(), other.id(), prepared.id()].into()),
    };
    let BatchLinks::Observed(links) = shared.covered_batches else {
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
