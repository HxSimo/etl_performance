//! IDs are local to their parent. A run owns one sequence for the single
//! published table. Ordinals and row counts carry no cross-attempt evidence.
use crate::measurement::{Measurement, WallNs};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, num::NonZeroU64};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrialId {
    pub experiment_id: NonZeroU64,
    pub run_id: NonZeroU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CopyAttemptId {
    trial: TrialId,
    attempt: NonZeroU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct BatchId {
    copy: CopyAttemptId,
    sequence: NonZeroU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerInstanceId(pub CopyAttemptId, pub NonZeroU64);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartitionId(pub CopyAttemptId, pub NonZeroU64);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteAttemptId {
    batch: BatchId,
    sequence: NonZeroU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdExhausted;

fn advance(counter: &mut u64) -> Result<NonZeroU64, IdExhausted> {
    let next = counter
        .checked_add(1)
        .and_then(NonZeroU64::new)
        .ok_or(IdExhausted)?;
    *counter = next.get();
    Ok(next)
}

/// Kept by the trial owner across worker restarts and new snapshots.
pub struct CopyAttempts {
    trial: TrialId,
    last: u64,
}

impl CopyAttempts {
    pub fn new(trial: TrialId) -> Self {
        Self { trial, last: 0 }
    }
    pub fn fresh(&mut self) -> Result<CopyAttempt, IdExhausted> {
        Ok(CopyAttempt {
            id: CopyAttemptId {
                trial: self.trial,
                attempt: advance(&mut self.last)?,
            },
            last_batch: 0,
        })
    }
}

pub struct CopyAttempt {
    id: CopyAttemptId,
    last_batch: u64,
}

impl CopyAttempt {
    pub fn id(&self) -> CopyAttemptId {
        self.id
    }

    /// Also used for regrouped data and unproven retries. Never infer a
    /// relationship to an earlier batch just from the partition or size.
    pub fn prepare(&mut self) -> Result<PreparedBatch, IdExhausted> {
        Ok(PreparedBatch {
            id: BatchId {
                copy: self.id,
                sequence: advance(&mut self.last_batch)?,
            },
            last_write: 0,
        })
    }
}

pub struct PreparedBatch {
    id: BatchId,
    last_write: u64,
}

/// Assertion by the observer of actual reuse, never inferred from IDs.
pub enum RetryProof {
    SamePreparedBatchWithUnchangedSchemaRowsAndOrder,
}

impl PreparedBatch {
    pub fn id(&self) -> BatchId {
        self.id
    }

    pub fn first_write(&mut self) -> Option<WriteAttemptId> {
        if self.last_write != 0 {
            return None;
        }
        self.last_write = 1;
        Some(WriteAttemptId {
            batch: self.id,
            sequence: NonZeroU64::MIN,
        })
    }

    pub fn retry(&mut self, _: RetryProof) -> Result<WriteAttemptId, RetryError> {
        if self.last_write == 0 {
            return Err(RetryError::NoPriorWrite);
        }
        Ok(WriteAttemptId {
            batch: self.id,
            sequence: advance(&mut self.last_write).map_err(|_| RetryError::Exhausted)?,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RetryError {
    NoPriorWrite,
    Exhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    Accepted,
    Durable,
    Failed,
    TimedOut,
    Cancelled,
    Unknown,
}

pub struct WriteAttempt {
    pub id: WriteAttemptId,
    pub elapsed: Measurement<WallNs>,
    pub backoff_before: Measurement<WallNs>,
    pub outcome: WriteOutcome,
}

/// A duration belongs to one operation. Links never allocate a share of it.
/// Finalization may be an ID-less empty write, with no logical batch of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OperationId {
    SharedWrite(TrialId, NonZeroU64),
    Transaction(TrialId, NonZeroU64),
    Commit(TrialId, NonZeroU64),
    Finalization(CopyAttemptId, NonZeroU64),
}

impl OperationId {
    fn trial(self) -> TrialId {
        match self {
            Self::SharedWrite(trial, _) | Self::Transaction(trial, _) | Self::Commit(trial, _) => {
                trial
            }
            Self::Finalization(copy, _) => copy.trial,
        }
    }
}

pub enum BatchLinks {
    Unknown,
    Observed(BTreeSet<BatchId>),
}

pub struct SharedOperation {
    id: OperationId,
    pub elapsed: Measurement<WallNs>,
    covered_batches: BatchLinks,
}

impl SharedOperation {
    pub fn new(
        id: OperationId,
        elapsed: Measurement<WallNs>,
        covered_batches: BatchLinks,
    ) -> Result<Self, &'static str> {
        if let BatchLinks::Observed(batches) = &covered_batches
            && batches.iter().any(|batch| batch.copy.trial != id.trial())
        {
            return Err("Shared operation and covered batches must belong to the same trial.");
        }
        Ok(Self {
            id,
            elapsed,
            covered_batches,
        })
    }

    pub fn id(&self) -> OperationId {
        self.id
    }

    pub fn covered_batches(&self) -> &BatchLinks {
        &self.covered_batches
    }
}
