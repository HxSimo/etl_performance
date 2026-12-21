//! A snapshot of local prerequisites, independent of later build and runtime evidence.
use crate::{
    Digest256, V1,
    measurement::{Measurement, MemoryBytes},
    outcome::Availability,
    plan::Mode,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Requirement {
    Required,
    Optional,
    /// Required later, impossible to establish in a read-only inspection.
    Deferred,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capability {
    pub name: String,
    pub requirement: Requirement,
    pub status: Availability,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    pub schema_version: V1,
    pub plan_sha256: Digest256,
    pub mode: Mode,
    pub os: String,
    pub architecture: String,
    pub available_logical_cpus: Measurement<u64>,
    pub host_available_memory_bytes: Measurement<MemoryBytes>,
    pub output_available_disk_bytes: Measurement<u64>,
    pub checks: Vec<Capability>,
}

impl Environment {
    /// Only the prerequisites actually testable now. No execution guarantee.
    pub fn required_checks_passed(&self) -> bool {
        self.checks
            .iter()
            .any(|c| c.requirement == Requirement::Required)
            && self
                .checks
                .iter()
                .filter(|c| c.requirement == Requirement::Required)
                .all(|c| c.status == Availability::Available)
    }
}
