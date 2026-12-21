//! Execution, observation, correctness and cleanup are independent evidence.
//! Downstream analysis must exclude incorrect or incomplete validation.
use crate::{
    Digest256, V1,
    identity::TrialId,
    measurement::{Measurement, Measurements, Rows},
    plan::{Destination, Mode, Plan, Workload},
};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Execution {
    Succeeded,
    InvalidConfiguration,
    UnsupportedConfiguration,
    MissingCapability,
    Failed,
    TimedOut,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Observation {
    Complete,
    Incomplete,
    NotStarted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resource {
    Child,
    Reader,
    Slots,
    Cluster,
    Container,
    Network,
    Volume,
    Directory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Cleanup {
    NotAcquired,
    Released,
    Unverified,
    Failed {
        first: Resource,
        additional: Vec<Resource>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    Passed,
    Incorrect,
    Incomplete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotApplicable {
    NotApplicable,
}

/// Digest of the typed, ordered stream through EOF, including keys and null tags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataEvidence {
    pub rows: Rows,
    pub ordered_sha256: Digest256,
}

fn compare_evidence(
    expected: &Measurement<DataEvidence>,
    actual: &Measurement<DataEvidence>,
) -> Check {
    match (expected, actual) {
        (Measurement::Observed { value: a }, Measurement::Observed { value: b }) if a == b => {
            Check::Passed
        }
        (Measurement::Observed { .. }, Measurement::Observed { .. }) => Check::Incorrect,
        _ => Check::Incomplete,
    }
}

/// Source truth includes typed, ordered comparison to the generator through EOF.
/// The DuckLake checks require a fresh read-only attachment after shutdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "destination", rename_all = "lowercase", deny_unknown_fields)]
pub enum SinkValidation {
    Null {
        persistent_data: NotApplicable,
    },
    Ducklake {
        reader_sha256: Measurement<Digest256>,
        readback: Measurement<DataEvidence>,
        durable_finish: Check,
        logical_types: Check,
        counts_and_unique_keys: Check,
        values_nulls_lengths_and_order: Check,
        eof: Check,
        reader_exit: Check,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Validation {
    pub schema_version: V1,
    pub expected: Measurement<DataEvidence>,
    pub source: Measurement<DataEvidence>,
    pub source_truth: Check,
    pub dispatch_counts_and_input_agreement: Check,
    pub completion: Check,
    pub sink: SinkValidation,
}

impl Validation {
    pub fn destination(&self) -> Destination {
        match self.sink {
            SinkValidation::Null { .. } => Destination::Null,
            SinkValidation::Ducklake { .. } => Destination::Ducklake,
        }
    }

    /// A mismatch recorded as a failed check remains useful evidence,
    /// even when execution succeeded.
    fn check_counts(
        &self,
        planned: Rows,
        measurements: Option<&Measurements>,
        observation: Observation,
    ) -> Result<(), &'static str> {
        if self.expected.value().is_some_and(|e| e.rows != planned) {
            return Err("Expected validation count does not match the dataset.");
        }
        let input_mismatch =
            matches!(&self.source, Measurement::Observed { value } if value.rows != planned);
        if input_mismatch && self.source_truth == Check::Passed {
            return Err("Source truth passed despite a source row count mismatch.");
        }
        if self.dispatch_counts_and_input_agreement == Check::Passed {
            let observed = match measurements.map(|data| data.dispatched_rows) {
                Some(Measurement::Observed { value }) => Some(value),
                _ => None,
            };
            if input_mismatch || observed.is_some_and(|rows| rows != planned) {
                return Err(
                    "Dispatch agreement passed despite conflicting input, dispatch or dataset counts.",
                );
            }
            if observed.is_none() && self.outcome() == Check::Passed {
                return Err("Successful validation requires an observed dispatch count.");
            }
            // The wrapper updates separate atomics. Partial snapshots can straddle a write.
            if observation == Observation::Complete
                && let Some(rows) = observed
                && let Some(Measurement::Observed { value: batches }) =
                    measurements.map(|data| data.nonempty_batches)
            {
                rows.check_nonempty_batches(batches)?;
            }
        }
        if let SinkValidation::Ducklake {
            readback: Measurement::Observed { value },
            counts_and_unique_keys: Check::Passed,
            ..
        } = &self.sink
            && value.rows != planned
        {
            return Err("DuckLake count validation passed despite a readback row count mismatch.");
        }
        Ok(())
    }

    /// Summarizes the validation record alone. Check the enclosing trial
    /// against its plan before trusting claims about external counters.
    pub fn outcome(&self) -> Check {
        let common = [
            compare_evidence(&self.expected, &self.source),
            self.source_truth,
            self.dispatch_counts_and_input_agreement,
            self.completion,
        ];
        let persisted = match &self.sink {
            SinkValidation::Null { .. } => None,
            SinkValidation::Ducklake {
                reader_sha256,
                readback,
                durable_finish,
                logical_types,
                counts_and_unique_keys,
                values_nulls_lengths_and_order,
                eof,
                reader_exit,
            } => Some([
                compare_evidence(&self.expected, readback),
                if matches!(reader_sha256, Measurement::Observed { .. }) {
                    Check::Passed
                } else {
                    Check::Incomplete
                },
                *durable_finish,
                *logical_types,
                *counts_and_unique_keys,
                *values_nulls_lengths_and_order,
                *eof,
                *reader_exit,
            ]),
        };
        common
            .into_iter()
            .chain(persisted.into_iter().flatten())
            .fold(Check::Passed, |a, b| match (a, b) {
                (Check::Incorrect, _) | (_, Check::Incorrect) => Check::Incorrect,
                (Check::Incomplete, _) | (_, Check::Incomplete) => Check::Incomplete,
                _ => Check::Passed,
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Available,
    Unavailable,
    Incompatible,
    Unknown,
    NotApplicable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Qualification {
    Unassessed,
    Qualified,
    Rejected,
}

/// A failed diagnostic request stays diagnostic. Evidence for the observed
/// build and the probe configuration is separate from the plan hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "requested", rename_all = "snake_case", deny_unknown_fields)]
pub enum Treatment {
    Stock {
        uninstrumented_build: Measurement<Digest256>,
    },
    Diagnostic {
        availability: Availability,
        activation: Activation,
        qualification: Qualification,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Activation {
    Unknown,
    NotEnabled,
    Enabled {
        build_sha256: Digest256,
        probe_settings_sha256: Digest256,
    },
}

impl Treatment {
    pub fn mode(&self) -> Mode {
        match self {
            Self::Stock { .. } => Mode::Stock,
            Self::Diagnostic { .. } => Mode::Diagnostic,
        }
    }

    fn check_contract(&self) -> Result<(), &'static str> {
        let Self::Diagnostic {
            availability,
            activation,
            qualification,
        } = self
        else {
            return Ok(());
        };
        // Only an enabled treatment identifies the build and probe settings
        // that could have been assessed in this trial.
        match (availability, activation, qualification) {
            (Availability::Available, Activation::Enabled { .. }, _) => Ok(()),
            (_, Activation::Enabled { .. }, _) => {
                Err("Enabled diagnostics require available instrumentation.")
            }
            (_, _, Qualification::Qualified | Qualification::Rejected) => {
                Err("Diagnostic qualification requires an enabled treatment.")
            }
            (Availability::NotApplicable, _, _) => {
                Err("Requested diagnostics cannot be inapplicable.")
            }
            (_, Activation::NotEnabled, Qualification::Unassessed) => Ok(()),
            (
                Availability::Available | Availability::Unknown,
                Activation::Unknown,
                Qualification::Unassessed,
            ) => Ok(()),
            (
                Availability::Unavailable | Availability::Incompatible,
                Activation::Unknown,
                Qualification::Unassessed,
            ) => Err("Unavailable or incompatible diagnostics must be marked not enabled."),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrialResult {
    pub revision_role: RevisionRole,
    pub width: Workload,
    pub schema_version: V1,
    pub trial: TrialId,
    pub plan_sha256: Digest256,
    pub treatment: Treatment,
    pub execution: Execution,
    pub observation: Observation,
    pub validation: Validation,
    pub cleanup: Cleanup,
    pub measurements: Measurement<Measurements>,
    pub copy_attempts: Measurement<NonZeroU32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionRole {
    Primary,
    Candidate,
}

impl TrialResult {
    /// Check artifact linkage before consuming observations. A well-formed
    /// timeout, incorrect result or failed cleanup still passes this check.
    pub fn check_contract(&self, plan: &Plan) -> Result<(), &'static str> {
        let experiment = plan.experiment();
        if self.plan_sha256 != *plan.digest()
            || self.treatment.mode() != experiment.mode
            || !experiment
                .destinations
                .contains(&self.validation.destination())
            || !experiment.dataset.widths.contains(&self.width)
            || (self.revision_role == RevisionRole::Candidate && experiment.pairing.is_none())
        {
            return Err("Trial does not match the planned workload, revision role or treatment.");
        }
        self.treatment.check_contract()?;
        let measurements = self.measurements.value();
        self.validation.check_counts(
            Rows(u64::from(experiment.dataset.rows)),
            measurements,
            self.observation,
        )?;
        if let Some(data) = measurements {
            data.check_timers(experiment.mode)?;
            if self.validation.destination() == Destination::Null
                && data.persisted_file_bytes != Measurement::NotApplicable
            {
                return Err("Persisted file bytes do not apply to Null.");
            }
        }
        Ok(())
    }
}
