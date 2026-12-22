use crate::{Digest256, V1};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Stock,
    Diagnostic,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Destination {
    Null,
    Ducklake,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub enum Workload {
    Int4,
    Int4Array8,
    Int4Array32,
    Int4Array128,
}

impl TryFrom<u16> for Workload {
    type Error = &'static str;
    fn try_from(width: u16) -> Result<Self, Self::Error> {
        match width {
            0 => Ok(Self::Int4),
            8 => Ok(Self::Int4Array8),
            32 => Ok(Self::Int4Array32),
            128 => Ok(Self::Int4Array128),
            _ => Err("Use 0 for INT4 or 8, 32, 128 for INT4 arrays."),
        }
    }
}

impl From<Workload> for u16 {
    fn from(value: Workload) -> Self {
        match value {
            Workload::Int4 => 0,
            Workload::Int4Array8 => 8,
            Workload::Int4Array32 => 32,
            Workload::Int4Array128 => 128,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scale {
    Smoke,
    Reference,
    Exploratory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dataset {
    pub scale: Scale,
    pub rows: u32,
    pub widths: Vec<Workload>,
}

impl Dataset {
    pub(crate) fn validate_scale(&self, rows: u32) -> Result<(), &'static str> {
        match (self.scale, rows) {
            (Scale::Smoke, 1_000) | (Scale::Reference, 100_000) | (Scale::Exploratory, 1..) => {
                Ok(())
            }
            (_, 0) => Err("Rows must be positive."),
            _ => Err(
                "Use 1000 smoke or 100000 reference rows. Other positive sizes require exploratory = true.",
            ),
        }
    }

    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        self.validate_scale(self.rows)?;
        let max = self.widths.last().ok_or("Select at least one width.")?;
        if !self.widths.is_sorted_by(|a, b| a < b) {
            return Err("Use unique widths in ascending order.");
        }
        // The last element is (i + width - 1)::int4.
        let offset = u32::from(u16::from(*max)).saturating_sub(1);
        if self.rows > i32::MAX as u32 - offset {
            return Err("Reduce rows so the largest generated value fits INT4.");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case", deny_unknown_fields)]
pub enum Postgres {
    Native { bindir_sha256: Digest256 },
    Docker { image_sha256: Digest256 },
}

/// Even a 40-digit input is a request until Task 3 authenticates the local object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevisionRef {
    pub unresolved_ref_sha256: Digest256,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pairing {
    pub candidate: RevisionRef,
    pub pairs: NonZeroU32,
    pub order_seed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ownership {
    BorrowReadOnly,
    CreateFreshExclusive,
}

/// These are requirements on future setup and execution, never host observations.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    platform: String,
    toolchain: String,
    profile: String,
    locked: bool,
    ducklake_feature: bool,
    postgres_version: String,
    logical_wal: bool,
    fsync: bool,
    full_page_writes: bool,
    synchronous_commit: bool,
    jit: bool,
    locale: String,
    encoding: String,
    timezone: String,
    generator: String,
    table_sync_workers: u16,
    copy_connections_per_table: u16,
    ducklake_pool_size: u16,
    copy_buffer: bool,
    compaction: bool,
    settle_ms: u32,
    batch_fill_ms: u32,
    memory_budget_percent: u8,
    preferred_batch_bytes: u64,
    memory_backpressure: bool,
    checkout: Ownership,
    trial_resources: Ownership,
}

impl Settings {
    pub(crate) fn reference() -> Self {
        Self {
            platform: "linux".into(),
            toolchain: "1.95.0".into(),
            profile: "release".into(),
            locked: true,
            ducklake_feature: true,
            postgres_version: "18.7".into(),
            logical_wal: true,
            fsync: true,
            full_page_writes: true,
            synchronous_commit: true,
            jit: false,
            locale: "C".into(),
            encoding: "UTF8".into(),
            timezone: "UTC".into(),
            generator: "ordered_bigint_int4_v1".into(),
            table_sync_workers: 1,
            copy_connections_per_table: 1,
            ducklake_pool_size: 1,
            copy_buffer: false,
            compaction: false,
            settle_ms: 0,
            batch_fill_ms: 1000,
            memory_budget_percent: 20,
            preferred_batch_bytes: 32 * 1024 * 1024,
            memory_backpressure: true,
            checkout: Ownership::BorrowReadOnly,
            trial_resources: Ownership::CreateFreshExclusive,
        }
    }
    pub fn toolchain(&self) -> &str {
        &self.toolchain
    }
    pub fn postgres_version(&self) -> &str {
        &self.postgres_version
    }
}

/// The grid and treatments are planned. No trial IDs, schedule or verified builds exist yet.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Experiment {
    pub checkout_path_sha256: Digest256,
    pub revision: RevisionRef,
    pub postgres: Postgres,
    pub dataset: Dataset,
    pub destinations: Vec<Destination>,
    pub extension_root_sha256: Option<Digest256>,
    pub output_root_sha256: Digest256,
    pub mode: Mode,
    pub settings: Settings,
    pub child_timeout_s: NonZeroU32,
    pub setup_timeout_s: NonZeroU32,
    pub shutdown_grace_s: NonZeroU32,
    pub warmups: u32,
    pub pairing: Option<Pairing>,
}

impl Experiment {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        self.dataset.validate()?;
        if self.destinations.is_empty() || !self.destinations.is_sorted_by(|a, b| a < b) {
            return Err("Select nonempty unique destinations in canonical order.");
        }
        if self.destinations.contains(&Destination::Ducklake)
            != self.extension_root_sha256.is_some()
        {
            return Err("Set extension_root only for DuckLake.");
        }
        if self.settings != Settings::reference() {
            return Err("Unsupported v1 execution settings.");
        }
        if self.dataset.scale != Scale::Smoke && self.warmups == 0 {
            return Err("Include at least one warmup outside smoke experiments.");
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: V1,
    experiment: Experiment,
    plan_sha256: Digest256,
}

#[derive(Serialize, Deserialize)]
#[serde(transparent)]
pub struct Plan(#[serde(deserialize_with = "checked_manifest")] Manifest);

// Canonical v1 bytes are compact UTF-8 JSON of [1, experiment], in declaration
// order. All sets are sorted, numbers are integers, and there are no maps.
fn hash(experiment: &Experiment) -> Result<Digest256, &'static str> {
    serde_json::to_vec(&(V1, experiment))
        .map(|bytes| Digest256::of(&bytes))
        .map_err(|_| "Cannot encode the resolved experiment.")
}

fn checked_manifest<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Manifest, D::Error> {
    use serde::de::Error;
    let manifest = Manifest::deserialize(d)?;
    manifest.experiment.validate().map_err(D::Error::custom)?;
    if hash(&manifest.experiment).map_err(D::Error::custom)? != manifest.plan_sha256 {
        return Err(D::Error::custom("Plan digest mismatch."));
    }
    Ok(manifest)
}

impl Plan {
    pub(crate) fn new(experiment: Experiment) -> Result<Self, &'static str> {
        experiment.validate()?;
        Ok(Self(Manifest {
            schema_version: V1,
            plan_sha256: hash(&experiment)?,
            experiment,
        }))
    }
    pub fn experiment(&self) -> &Experiment {
        &self.0.experiment
    }
    pub fn digest(&self) -> &Digest256 {
        &self.0.plan_sha256
    }
}
