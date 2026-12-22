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
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    os::unix::process::CommandExt,
    path::Path,
};

const BOUNDARIES: &[(&str, &str, &str)] = &[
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

// Keep stock compatibility records stable. Only tracing v2 reads the
// distinction between a sender timestamp and the closed-channel fallback.
pub(crate) fn boundaries(
    mode: Mode,
) -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    BOUNDARIES
        .iter()
        .copied()
        .chain((mode == Mode::Diagnostic).then_some((
            "completion signal and receiver fallback",
            "crates/etl/src/destination/async_result.rs",
            "a5f05c631ccbd515604ccc443d6c392c31bd12e2",
        )))
}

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
    allocator_evidence: String,
    treatment_evidence: String,
    required_destination_values: Vec<String>,
    options: Vec<String>,
    duckdb_engine: String,
    required_extensions: Vec<String>,
    native_observations: Vec<String>,
    diagnostic_boundaries: BTreeMap<String, Boundary>,
    pub unverified: Vec<String>,
}

pub(crate) fn compatibility(source: &Source, mode: Mode) -> Compatibility {
    let diagnostic_boundaries = boundaries(mode)
        .map(|(label, path, id)| {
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
        allocator_evidence: "audited Linux jemalloc selection and compiled dependencies".into(),
        treatment_evidence: match mode {
            Mode::Stock => "no recognized lab probes",
            Mode::Diagnostic => "verified lab patch postimages",
        }
        .into(),
        required_destination_values: DESTINATIONS.map(str::to_owned).into(),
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
            "allocator_runtime",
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

const DESTINATIONS: [&str; 2] = ["null", "ducklake"];

fn section<'a>(help: &'a str, heading: &str) -> Option<Vec<&'a str>> {
    let mut headers = help
        .lines()
        .enumerate()
        .filter(|(_, l)| l.trim() == heading);
    let (index, _) = headers.next()?;
    if headers.next().is_some() {
        return None;
    }
    Some(
        help.lines()
            .skip(index + 1)
            .filter(|l| !l.trim().is_empty())
            .take_while(|l| l.starts_with(char::is_whitespace))
            .collect(),
    )
}

// Short Clap help ends the description with a bracketed CSV. Long help
// for documented ValueEnum variants uses one bullet per name, followed by
// optional prose. Accept one representation, never merge separate lists.
fn destination_values(block: &[&str]) -> bool {
    let mut names = BTreeSet::new();
    let mut insert = |s: &str| {
        let name = s.trim();
        !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            && names.insert(name.to_owned())
    };
    let normalize = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let is_default =
        |s: &str| s.starts_with("[default: ") && s.ends_with(']') && s.matches('[').count() == 1;
    if let Some(i) = block
        .iter()
        .position(|l| normalize(l).eq_ignore_ascii_case("possible values:"))
    {
        if block[..i]
            .iter()
            .any(|l| l.contains([':', '[']) && !is_default(l.trim()))
        {
            return false;
        }
        let mut bullets = &block[i + 1..];
        if bullets.last().is_some_and(|l| is_default(l.trim())) {
            bullets = &bullets[..bullets.len() - 1];
        }
        let mut column = None;
        for line in bullets {
            let text = line.trim_start();
            let indent = line.len() - text.len();
            if column.is_some_and(|c| indent > c)
                && !text.starts_with(['-', '['])
                && !text.contains(':')
            {
                continue; // wrapped value description
            }
            let Some(rest) = text
                .strip_prefix('-')
                .and_then(|s| s.strip_prefix(char::is_whitespace))
            else {
                return false;
            };
            let name = match rest.split_once(':') {
                Some((_, desc)) if desc.trim().is_empty() => return false,
                Some((name, _)) => name,
                None => rest,
            };
            if *column.get_or_insert(indent) != indent || !insert(name) {
                return false;
            }
        }
    } else {
        let joined = normalize(&block.join(" "));
        let Some((prefix, csv)) = joined.split_once("[possible values:") else {
            return false;
        };
        let Some(csv) = csv.strip_suffix(']') else {
            return false;
        };
        // A description and optional default can precede the list. Reject
        // labeled prose (examples and warnings) and competing metadata.
        let (description, metadata) = prefix.split_at(prefix.find('[').unwrap_or(prefix.len()));
        if description.contains(':')
            || !metadata.is_empty() && !is_default(metadata.trim())
            || !csv.split(',').all(&mut insert)
        {
            return false;
        }
    }
    DESTINATIONS.iter().all(|&d| names.contains(d))
}

fn valid_run_help(help: &str) -> bool {
    let mut usages = help.lines().filter(|l| l.starts_with("Usage:"));
    if !help.ends_with('\n')
        || !usages
            .next()
            .is_some_and(|l| l.starts_with("Usage: table_copy run "))
        || usages.next().is_some()
    {
        return false;
    }
    let Some(lines) = section(help, "Options:") else {
        return false;
    };
    // Clap aligns the long names. A more deeply indented spelling may be
    // part of another option's description or example.
    let mut column = None;
    let mut required = OPTIONS.iter().copied().collect::<BTreeSet<_>>();
    for (i, line) in lines.iter().enumerate() {
        let mut words = line.split_whitespace();
        let Some(name) = words.next() else { continue };
        if !OPTIONS.contains(&name) {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if *column.get_or_insert(indent) != indent
            || !required.remove(name)
            || !words
                .next()
                .is_some_and(|s| s.len() > 2 && s.starts_with('<') && s.ends_with('>'))
        {
            return false;
        }
        if name == "--destination" {
            let mut block = vec![line.split_once('>').unwrap().1];
            block.extend(lines[i + 1..].iter().copied().take_while(|l| {
                let t = l.trim_start();
                !matches!(t.as_bytes(), [b'-', b'-' | b'a'..=b'z' | b'A'..=b'Z', ..])
            }));
            if !destination_values(&block) {
                return false;
            }
        }
    }
    required.is_empty()
}

pub(crate) fn verify_help(exe: &Path, run: &Supervisor<'_>) -> Result<()> {
    let help = |args: &[&str]| {
        run.text(
            command(exe, run.dir)
                .arg0("table_copy")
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
    if !section(&top, "Commands:").is_some_and(|lines| {
        lines
            .iter()
            .any(|l| l.split_whitespace().next() == Some("run"))
    }) {
        return Err(Error::new(
            Kind::IncompatibleExecutable,
            "Expected a table_copy run subcommand.",
        ));
    }
    // Clap's help subcommand inspects the nested parser without invoking run.
    let nested = help(&["help", "run"])?;
    if !valid_run_help(&nested) {
        return Err(Error::new(
            Kind::IncompatibleExecutable,
            "Expected complete table_copy run options with null and ducklake destination values.",
        ));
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

#[cfg(test)]
mod tests {
    #[test]
    fn destination_values_are_scoped_complete_and_exact() {
        use super::{OPTIONS, valid_run_help};
        let help = |values: &str| {
            let mut text = format!(
                "Usage: table_copy run [OPTIONS]\n\nOptions:\n  --destination <DESTINATION> {values}\n"
            );
            for name in &OPTIONS[1..] {
                text.push_str(&format!("  {name} <ARG>\n"));
            }
            text
        };
        for bad in [
            "[possible values: null, csv]\n  -d, --other <X> [possible values: ducklake]",
            "\n      Examples\n          --destination <DESTINATION> [possible values: null, ducklake]",
            "[possible values: null, csv]\n  --other <X> [possible values: ducklake]",
            "[possible values: ducklake, nullish] null",
            "[possible values: null, my-ducklake] ducklake",
            "[possible values: null, ducklake_test] ducklake",
            "[possible values: null, ducklake",
            "[possible values: null, ducklake,]",
            "[possible values: null, ducklake]\n      [possible values: csv]",
            "[possible values: null, csv]\n  --destination <DESTINATION> [possible values: null, ducklake]",
            "\n      Possible values:\n      - null: ducklake is disabled",
            "\n      Possible values:\n      - null: ok\n      - ducklake: ok\n      -",
            "\n      Examples:\n      [possible values: null, ducklake]",
            "\n      Warning: [possible values: null, ducklake]",
        ] {
            assert!(!valid_run_help(&help(bad)), "{bad}");
        }
        let complete = help("[possible values: null, ducklake]");
        assert!(!valid_run_help(complete.trim_end()));
        assert!(!valid_run_help(&complete.replace(
            "  --destination",
            "  --other <X>\n      Example:\n          --destination"
        )));
        assert!(!valid_run_help(
            &complete.replace("  --destination", "  --destination-new")
        ));
        assert!(!valid_run_help(&format!(
            "{complete}\nOptions:\n  --destination <X> [possible values: csv]\n"
        )));
        for good in [
            "Destination type to use [default: null] [possible values: null, ducklake]",
            "\n      [possible   values: \n        null, ducklake]",
            "[possible values: csv, null, ducklake]",
            "\n      [possible values: null,\n          ducklake, snowflake]",
            "\n      Destination type to use\n\n      Possible values:\n      - null:       Use a null destination\n      - bigquery:   Use BigQuery\n      - ducklake:   Use DuckLake\n      - snowflake:  Use Snowflake\n\n      [default: null]",
            "\n      Possible values:\n        - ducklake\n        - null",
        ] {
            assert!(valid_run_help(&help(good)), "{good}");
        }
    }
}
