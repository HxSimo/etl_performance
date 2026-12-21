//! Wall clocks use aligned monotonic marks. A rounded zero is retained in
//! the native report but cannot establish a positive interval.
use crate::plan::Mode;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Missing {
    NotInstrumented,
    Unsupported,
    UnalignedClocks,
    LostObservation,
    Censored,
    InsufficientResolution,
    ClockRegression,
    Overflow,
    InvalidValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Formula {
    MonotonicDifference,
    RoundedStartupPlusWait,
    SampledPeak,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Measurement<T> {
    Observed { value: T },
    Derived { value: T, formula: Formula },
    Approximate { value: T, formula: Formula },
    Unavailable { reason: Missing },
    NotApplicable,
}

macro_rules! quantity {
    ($($name:ident),+) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub struct $name(pub u64);
    )+};
}
quantity!(
    CpuNs,
    MemoryBytes,
    SourcePayloadBytes,
    EstimatedDecodedBytes,
    PersistedFileBytes,
    Rows,
    Batches
);

impl Rows {
    pub(crate) fn check_nonempty_batches(self, batches: Batches) -> Result<(), &'static str> {
        if batches.0 > self.0 || (self.0 == 0) != (batches.0 == 0) {
            return Err("Nonempty batch count contradicts the dispatched row count.");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WallNs(pub NonZeroU64);

impl WallNs {
    pub fn between(start_ns: u64, end_ns: u64) -> Result<Self, Missing> {
        let elapsed = end_ns
            .checked_sub(start_ns)
            .ok_or(Missing::ClockRegression)?;
        NonZeroU64::new(elapsed)
            .map(Self)
            .ok_or(Missing::InsufficientResolution)
    }
}

/// Preserve both independently truncated fields, including zeros.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StockTimers {
    pub pipeline_start_ms: u64,
    pub copy_wait_ms: u64,
}

impl StockTimers {
    const NS_PER_MS: u64 = 1_000_000;

    pub fn operational_copy(self) -> Measurement<WallNs> {
        let ns = self
            .pipeline_start_ms
            .checked_add(self.copy_wait_ms)
            .and_then(|ms| ms.checked_mul(Self::NS_PER_MS));
        match ns {
            None => Measurement::Unavailable {
                reason: Missing::Overflow,
            },
            Some(value) => match NonZeroU64::new(value) {
                Some(value) => Measurement::Approximate {
                    value: WallNs(value),
                    formula: Formula::RoundedStartupPlusWait,
                },
                None => Measurement::Unavailable {
                    reason: Missing::InsufficientResolution,
                },
            },
        }
    }

    fn check_components(self, windows: &Windows) -> Result<(), &'static str> {
        // The stock driver truncates each direct duration with as_millis().
        // Divide the finer reading so even u64::MAX needs no widening or tolerance.
        if let Measurement::Observed { value } = windows.pipeline_startup_ns
            && value.0.get() / Self::NS_PER_MS != self.pipeline_start_ms
        {
            return Err("Stock pipeline_startup_ns contradicts pipeline_start_ms.");
        }
        if let Measurement::Observed { value } = windows.copy_wait_ns
            && value.0.get() / Self::NS_PER_MS != self.copy_wait_ms
        {
            return Err("Stock copy_wait_ns contradicts copy_wait_ms.");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncEndpoint {
    SyncDone,
    Ready,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Synchronization {
    /// t3 is the first observed qualifying condition.
    pub endpoint: SyncEndpoint,
    /// t3 - t2 includes coordination and observation delay.
    pub post_copy_handoff_ns: Measurement<WallNs>,
    /// t3 - t0. The stock driver cannot supply this observation.
    pub synchronization_ns: Measurement<WallNs>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Windows {
    /// Spawn to driver entry, only with aligned clocks.
    pub process_startup_ns: Measurement<WallNs>,
    /// Destination builder entry to return, excluding settle.
    pub destination_init_ns: Measurement<WallNs>,
    /// t0 immediately before Pipeline::start to t1 on successful return.
    pub pipeline_startup_ns: Measurement<WallNs>,
    /// t1 to t2 when the driver observes FinishedCopy.
    pub copy_wait_ns: Measurement<WallNs>,
    /// t0 to t2, including startup. Stock JSON supplies an approximation.
    pub operational_copy_ns: Measurement<WallNs>,
    pub sync: Measurement<Synchronization>,
    /// t0 to first observed Ready, independently optional even after SyncDone.
    pub ready_observation_ns: Measurement<WallNs>,
    /// Shutdown entry to return, independent of t2 and t3.
    pub shutdown_ns: Measurement<WallNs>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Measurements {
    pub windows: Windows,
    pub native_timers: Measurement<StockTimers>,
    /// Child process user + system CPU across pipeline startup and wait.
    pub copy_process_cpu_ns: Measurement<CpuNs>,
    pub child_exit_peak_rss_bytes: Measurement<MemoryBytes>,
    pub source_copy_payload_bytes: Measurement<SourcePayloadBytes>,
    pub estimated_decoded_bytes: Measurement<EstimatedDecodedBytes>,
    pub persisted_file_bytes: Measurement<PersistedFileBytes>,
    pub dispatched_rows: Measurement<Rows>,
    pub nonempty_batches: Measurement<Batches>,
}

impl Measurements {
    pub(crate) fn check_timers(&self, mode: Mode) -> Result<(), &'static str> {
        let windows = &self.windows;
        let operational = windows.operational_copy_ns;
        if mode == Mode::Stock
            && (windows.sync.value().is_some() || windows.ready_observation_ns.value().is_some())
        {
            return Err("Stock FinishedCopy cannot establish SyncDone or Ready.");
        }
        // Diagnostic clocks can be independent. An explicit native sum
        // still carries the same truncation and inter-timer gap in both modes.
        let uses_native_sum = matches!(
            operational,
            Measurement::Approximate {
                formula: Formula::RoundedStartupPlusWait,
                ..
            } | Measurement::Derived {
                formula: Formula::RoundedStartupPlusWait,
                ..
            }
        );
        let requires_native =
            uses_native_sum || (mode == Mode::Stock && operational.value().is_some());
        let Measurement::Observed { value: timers } = self.native_timers else {
            if requires_native {
                return Err("The native COPY approximation requires both observed timing fields.");
            }
            return Ok(());
        };
        if mode == Mode::Stock {
            timers.check_components(windows)?;
        }
        if requires_native && operational != timers.operational_copy() {
            return Err(
                "Operational COPY disagrees with the rounded native startup plus wait approximation.",
            );
        }
        Ok(())
    }
}

impl<T> Measurement<T> {
    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Observed { value }
            | Self::Derived { value, .. }
            | Self::Approximate { value, .. } => Some(value),
            Self::Unavailable { .. } | Self::NotApplicable => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonempty_batches_match_dispatched_rows_independently_of_plan_size() {
        for (rows, batches, valid) in [
            (0, 0, true),
            (0, 1, false),
            (1, 0, false),
            (1, 1, true),
            (1, 2, false),
            (1000, 0, false),
            (1000, 1, true),
            (1000, 500, true),
            (1000, 1000, true),
            (1000, 1001, false),
            (u64::MAX, u64::MAX, true),
        ] {
            assert_eq!(
                Rows(rows).check_nonempty_batches(Batches(batches)).is_ok(),
                valid,
                "{rows} rows, {batches} batches"
            );
        }
    }

    #[test]
    fn zero_is_distinct_from_absent_and_under_resolved() {
        let no_data: Measurement<Rows> = Measurement::Unavailable {
            reason: Missing::LostObservation,
        };
        let zero = Measurement::Observed { value: Rows(0) };
        assert_ne!(
            serde_json::to_value(no_data).unwrap(),
            serde_json::to_value(zero).unwrap()
        );
        assert_eq!(WallNs::between(9, 8), Err(Missing::ClockRegression));
        assert_eq!(WallNs::between(9, 9), Err(Missing::InsufficientResolution));
        assert!(serde_json::from_str::<WallNs>("0").is_err());
        assert!(serde_json::from_str::<CpuNs>("-1").is_err());
        assert!(serde_json::from_str::<Rows>("18446744073709551616").is_err());
        for (start, wait, reason) in [
            (0, 0, Missing::InsufficientResolution),
            (u64::MAX, 0, Missing::Overflow),
            (u64::MAX, 1, Missing::Overflow),
        ] {
            let raw = StockTimers {
                pipeline_start_ms: start,
                copy_wait_ms: wait,
            };
            assert_eq!(raw.operational_copy(), Measurement::Unavailable { reason });
        }
    }
}
