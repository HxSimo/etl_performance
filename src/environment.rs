//! A snapshot of local prerequisites, independent of later build and runtime evidence.
use crate::{
    Digest256, V1,
    measurement::{Measurement, MemoryBytes},
    outcome::Availability,
    plan::{Destination, Mode, Plan, Postgres},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Requirement {
    Required,
    Optional,
    /// Required later, impossible to establish in a read-only inspection.
    Deferred,
}

pub(crate) const NATIVE: [&str; 5] = ["postgres", "initdb", "pg_ctl", "psql", "createdb"];
pub(crate) const DOCKER: [&str; 4] = [
    "docker",
    "docker_compose",
    "docker_daemon",
    "postgres_image",
];
pub(crate) const EXTENSIONS: [(&str, &str); 3] = [
    ("ducklake", "ducklake_extension_file"),
    ("icu", "icu_extension_file"),
    ("postgres_scanner", "postgres_scanner_extension_file"),
];

/// All other observations are optional. Both the producer and consumers
/// derive these roles from the trusted plan, never from reported statuses.
pub(crate) fn requirements(plan: &Plan) -> BTreeMap<&'static str, Requirement> {
    use Requirement::{Deferred, Required};
    let experiment = plan.experiment();
    let mut checks = BTreeMap::from([
        ("platform", Required),
        ("output_disk", Required),
        ("git_checkout_marker", Required),
        ("git", Required),
        ("rustc", Required),
        ("cargo", Required),
        ("cc", Required),
        ("c++", Required),
        ("revision_build", Deferred),
        ("resource_budget", Deferred),
        ("postgres_runtime", Deferred),
    ]);
    let tools: &[&str] = match experiment.postgres {
        Postgres::Native { .. } => &NATIVE,
        Postgres::Docker { .. } => &DOCKER,
    };
    checks.extend(tools.iter().map(|&name| (name, Required)));
    if experiment.destinations.contains(&Destination::Ducklake) {
        checks.extend(EXTENSIONS.map(|(_, name)| (name, Required)));
        checks.insert("ducklake_runtime", Deferred);
    }
    if experiment.mode == Mode::Diagnostic {
        checks.insert("instrumentation", Deferred);
    }
    checks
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

// Positive free space is necessary. Parent access is checked separately by doctor.
pub(crate) fn check_output_space(
    bytes: Measurement<u64>,
) -> Result<(), (Availability, &'static str)> {
    match bytes {
        Measurement::Observed { value: 0 } => Err((
            Availability::Unavailable,
            "No available bytes. Choose another output_root.",
        )),
        Measurement::Observed { .. } => Ok(()),
        _ => Err((
            Availability::Unknown,
            "Cannot read free space on the output filesystem.",
        )),
    }
}

impl Environment {
    /// Validate local prerequisites after inspection or deserialization.
    /// No v1 plan has an empty set of required checks.
    pub fn required_checks_passed(&self, plan: &Plan) -> bool {
        if self.checks.is_empty()
            || self.plan_sha256 != *plan.digest()
            || self.mode != plan.experiment().mode
            || check_output_space(self.output_available_disk_bytes).is_err()
        {
            return false;
        }
        let mut expected = requirements(plan);
        if !expected.values().any(|role| *role == Requirement::Required) {
            return false;
        }
        let mut seen = BTreeSet::new();
        for check in &self.checks {
            let name = check.name.as_str();
            let role = expected.remove(name).unwrap_or(Requirement::Optional);
            if !seen.insert(name) || check.requirement != role {
                return false;
            }
            match role {
                Requirement::Required if check.status != Availability::Available => return false,
                Requirement::Deferred if check.status != Availability::Unknown => return false,
                _ => {}
            }
        }
        // Deferred checks may be reported, but cannot certify a local prerequisite.
        expected.values().all(|role| *role == Requirement::Deferred)
    }
}
