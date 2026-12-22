//! Contracts for Supabase ETL initial COPY experiments.
pub mod cluster;
pub mod config;
pub mod environment;
pub mod identity;
pub mod measurement;
pub mod outcome;
pub mod plan;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Artifact schema. The crate version is independent.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct V1;

impl From<V1> for u16 {
    fn from(_: V1) -> Self {
        1
    }
}

impl TryFrom<u16> for V1 {
    type Error = &'static str;
    fn try_from(value: u16) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self),
            _ => Err("Unsupported schema_version. Use 1."),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct Digest256(String);

impl Digest256 {
    pub fn of(bytes: &[u8]) -> Self {
        Self(format!("{:x}", Sha256::digest(bytes)))
    }

    pub fn hex(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Digest256 {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(Self(value.to_ascii_lowercase()))
        } else {
            Err("Expected 64 hexadecimal digits for SHA-256.")
        }
    }
}
pub mod build;
pub mod doctor;
mod etl;
pub mod local;
mod probe;
mod revision;
pub mod workloads;
