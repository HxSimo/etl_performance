//! Evidence about the upstream driver. Runtime observations cannot be
//! manufactured from an executable, an extension file or a CLI listing.
use crate::{
    Digest256,
    build::{
        Error, Kind, Result,
        process::{Supervisor, command},
    },
    environment::EXTENSIONS,
    plan::Mode,
    revision::{Source, digest_file},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, env, path::Path};

pub(crate) const BOUNDARIES: &[(&str, &str, &str)] = &[
    (
        "COPY reception, pending and text decode",
        "crates/etl/src/postgres/stream/table_copy.rs",
        "58b2b2b178156d0b3d1668dc6084bed2a6de87e5",
    ),
    (
        "text parser",
        "crates/etl/src/postgres/codec/table_row.rs",
        "991a16e9b73a17592845203c59f9af488a0145b2",
    ),
    (
        "accumulation and flush",
        "crates/etl/src/runtime/concurrency/stream.rs",
        "c9a8dd5e42ef032fc95c7419782746fe5a94c8b3",
    ),
    (
        "dispatch, write, completion and child commit",
        "crates/etl/src/replication/table_sync/copy.rs",
        "02bc573c42afb351140e7e3295a8a1d925f76481",
    ),
    (
        "parent commit and durable finish",
        "crates/etl/src/replication/table_sync/mod.rs",
        "11f4f00adf66f4dd813acaf03acd4383a332475f",
    ),
    (
        "batch identity",
        "crates/etl/src/destination/table_copy.rs",
        "e33dc96766199f418a56753782a739c1c1c85cd4",
    ),
    (
        "partition accumulator",
        "crates/etl/src/lib.rs",
        "c1fbeb8ebf1ef9a414e4f8a30eb8319e622857da",
    ),
    (
        "DuckLake table preparation",
        "crates/etl-destinations/src/ducklake/core.rs",
        "d44f63dea2d92cc37276747b26b4e8af4f19bd1c",
    ),
    (
        "DuckLake representation",
        "crates/etl-destinations/src/ducklake/encoding.rs",
        "7d66249c95fcdcf4e985d47d24b0bd91397224de",
    ),
    (
        "DuckLake encoding, staging, insert and commit",
        "crates/etl-destinations/src/ducklake/batches.rs",
        "7a9e16346073823eacc74c73a3b29c4926364e61",
    ),
    (
        "synchronization notification",
        "crates/etl/src/test_utils/store/test_store.rs",
        "e805d9426d18d84bb15519ff9e16ad581e608eb8",
    ),
    (
        "dispatch counters",
        "crates/etl-benchmarks/src/common.rs",
        "ac03f1f41b7ef50ea4cc2a4f72c9042872374ca5",
    ),
    (
        "FinishedCopy and synchronization observer",
        "crates/etl-benchmarks/src/table_copy.rs",
        "f4091dcfb7cc9d84ae8bd5b05a642bc3048544aa",
    ),
];
const OPTIONS: &[&str] = &[
    "--destination",
    "--publication-name",
    "--table-ids",
    "--expected-row-count",
    "--max-table-sync-workers",
    "--max-copy-connections-per-table",
    "--report-path",
    "--ducklake-catalog-url",
    "--ducklake-data-path",
    "--ducklake-pool-size",
];

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Boundary {
    Unrecognized,
    RequiresInstrumentation,
    PatchedUnverified,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compatibility {
    pub status: String,
    options: Vec<String>,
    duckdb_engine: String,
    required_extensions: Vec<String>,
    native_observations: Vec<String>,
    diagnostic_boundaries: BTreeMap<String, Boundary>,
    pub unverified: Vec<String>,
}

pub(crate) fn compatibility(source: &Source, mode: Mode) -> Compatibility {
    let diagnostic_boundaries = BOUNDARIES
        .iter()
        .map(|&(label, path, id)| {
            let status = if source.blobs.get(path).map(String::as_str) != Some(id) {
                Boundary::Unrecognized
            } else if mode == Mode::Diagnostic {
                Boundary::PatchedUnverified
            } else {
                Boundary::RequiresInstrumentation
            };
            (format!("{path} — {label}"), status)
        })
        .collect::<BTreeMap<_, _>>();
    let known = diagnostic_boundaries
        .values()
        .all(|s| *s != Boundary::Unrecognized);
    Compatibility {
        status: "release_and_help_verified".into(),
        duckdb_engine: "2.0.1".into(),
        options: OPTIONS.iter().map(|s| s.to_string()).collect(),
        required_extensions: EXTENSIONS.map(|(name, _)| name.to_owned()).into(),
        native_observations: if known {
            vec![
                "pipeline_start_ms and copy_wait_ms through FinishedCopy".into(),
                "dispatch counters and aggregate table timers".into(),
                "immediate commit trace".into(),
            ]
        } else {
            vec![]
        },
        diagnostic_boundaries,
        unverified: [
            "postgres",
            "ducklake_runtime",
            "extension_loading",
            "copy",
            "report_semantics",
            "persistence",
            "synchronization",
            "instrumentation_activation",
            "instrumentation_qualification",
            "retry_and_queue_correlation",
        ]
        .map(str::to_owned)
        .into(),
    }
}

pub(crate) fn verify_help(exe: &Path, run: &Supervisor<'_>) -> Result<()> {
    let help = |args: &[&str]| {
        run.text(
            command(exe, run.dir)
                .env("HOME", run.dir.join("home"))
                .args(args),
            Error::new(
                Kind::IncompatibleExecutable,
                "Cannot inspect table_copy help.",
            )
            .at("table_copy"),
            64 * 1024,
        )
    };
    let top = help(&["--help"])?;
    if !top
        .lines()
        .any(|l| l.split_whitespace().next() == Some("run"))
    {
        return Err(Error::new(
            Kind::IncompatibleExecutable,
            "Expected a table_copy run subcommand.",
        ));
    }
    // Clap's help subcommand inspects the nested parser without invoking run.
    let nested = help(&["help", "run"])?;
    if !nested
        .lines()
        .any(|l| l.starts_with("Usage: table_copy run "))
    {
        return Err(Error::new(
            Kind::IncompatibleExecutable,
            "Unexpected table_copy run command layout.",
        ));
    }
    for sink in ["null", "ducklake"] {
        if !nested
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .any(|word| word == sink)
        {
            return Err(Error::new(
                Kind::IncompatibleExecutable,
                format!("Required destination {sink} missing from help."),
            ));
        }
    }
    for option in OPTIONS {
        if !nested
            .lines()
            .any(|line| line.split_ascii_whitespace().next() == Some(*option))
        {
            return Err(Error::new(
                Kind::IncompatibleExecutable,
                format!("Required table_copy option {option} missing."),
            ));
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Extensions {
    expected_engine: String,
    platform: String,
    files: BTreeMap<String, Extension>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Extension {
    available: Option<bool>,
    sha256: Option<Digest256>,
    matches_audit_digest: Option<bool>,
    authenticity_verified: bool,
    loadability_verified: bool,
}

fn platform() -> &'static str {
    match env::consts::ARCH {
        "x86_64" => "linux_amd64",
        "aarch64" => "linux_arm64",
        _ => "unsupported",
    }
}

// Audit 09 recorded observations, not a trusted signature.
fn audit_match(name: &str, sha256: Option<&Digest256>) -> Option<bool> {
    let reference = match (platform(), name) {
        ("linux_amd64", "ducklake") => {
            "7a406c72e7783a1b862f7536b5553df978453bd5e2215274e0044ffcc2ca988d"
        }
        ("linux_amd64", "icu") => {
            "8cbc52e96677837aa91d014e4a5dd8de216ca374a3ac41c88c044b800ee6adf3"
        }
        ("linux_amd64", "postgres_scanner") => {
            "fc02378900c0a1bafcc6c4d4cf4ab59f0b7dcbe4c87022792dc8cde97a5256bf"
        }
        _ => return None,
    };
    Some(sha256?.hex() == reference)
}

impl Extensions {
    pub fn valid(&self) -> bool {
        self.expected_engine == "2.0.1"
            && self.platform == platform()
            && self.files.len() == EXTENSIONS.len()
            && EXTENSIONS.iter().all(|(name, _)| {
                self.files.get(*name).is_some_and(|file| {
                    !file.authenticity_verified
                        && !file.loadability_verified
                        && (file.available == Some(true)) == file.sha256.is_some()
                        && file.matches_audit_digest == audit_match(name, file.sha256.as_ref())
                })
            })
    }
}

pub(crate) fn extensions(root: Option<&Path>) -> Extensions {
    let platform = platform();
    let files = EXTENSIONS
        .into_iter()
        .map(|(name, _)| {
            let sha256 = root.and_then(|root| {
                let dir = root.join("2.0.1").join(platform);
                let path = dir.join(format!("{name}.duckdb_extension"));
                if dir.parent()?.symlink_metadata().ok()?.is_dir()
                    && dir.symlink_metadata().ok()?.is_dir()
                    && path
                        .symlink_metadata()
                        .is_ok_and(|m| m.is_file() && m.len() > 0)
                {
                    digest_file(&path).ok()
                } else {
                    None
                }
            });
            (
                name.to_owned(),
                Extension {
                    available: root.map(|_| sha256.is_some()),
                    matches_audit_digest: audit_match(name, sha256.as_ref()),
                    sha256,
                    authenticity_verified: false,
                    loadability_verified: false,
                },
            )
        })
        .collect();
    Extensions {
        expected_engine: "2.0.1".into(),
        platform: platform.into(),
        files,
    }
}
