//! Offline checks for the selected local inputs. No Git revision operations,
//! extension loading, hardware sampling or server lifecycle commands.
use crate::{
    V1,
    config::{Issue, Resolved},
    environment::{Capability, Environment, Requirement, check_output_space, requirements},
    local::{check_paths, read_text},
    measurement::{Measurement, MemoryBytes, Missing},
    outcome::Availability::{self, *},
    plan::Mode,
    probe::{self, Failure},
};
use rustix::fs::{Access, access, statvfs};
use serde::Deserialize;
use std::{
    env, fs,
    path::{Path, PathBuf},
    thread,
};

mod ducklake;
pub(crate) mod postgres;

struct Finding {
    name: &'static str,
    status: Availability,
    detail: String,
}

type Checks = Vec<Finding>;

fn check(name: &'static str, status: Availability, detail: impl Into<String>) -> Finding {
    Finding {
        name,
        status,
        detail: detail.into(),
    }
}

fn deferred(name: &'static str, detail: &str) -> Finding {
    check(name, Unknown, detail)
}

fn skip(name: &'static str) -> Finding {
    check(name, NotApplicable, "Outside the selected plan.")
}

fn failed(name: &'static str, error: Failure) -> Finding {
    let status = match error {
        Failure::Missing | Failure::Failed => Unavailable,
        Failure::TimedOut | Failure::InvalidOutput => Unknown,
    };
    check(name, status, error.detail())
}

/// Only a bounded numeric version token may cross the subprocess boundary.
pub(crate) fn version(output: &str, prefix: &str) -> Option<String> {
    let number = output
        .strip_prefix(prefix)?
        .split_ascii_whitespace()
        .next()?
        .trim_end_matches(',');
    let fields = number.split('.').collect::<Vec<_>>();
    ((2..=4).contains(&fields.len())
        && fields
            .iter()
            .all(|n| !n.is_empty() && n.len() <= 5 && n.bytes().all(|b| b.is_ascii_digit())))
    .then(|| number.to_owned())
}

fn tool(name: &'static str, path: Option<PathBuf>, prefix: &str, pin: Option<&str>) -> Finding {
    let Some(path) = path else {
        return failed(name, Failure::Missing);
    };
    let output = match probe::run(&path, &["--version"]) {
        Ok(s) => s,
        Err(e) => return failed(name, e),
    };
    let Some(v) = version(&output, prefix) else {
        return failed(name, Failure::InvalidOutput);
    };
    if let Some(pin) = pin
        && v != pin
    {
        return check(
            name,
            Incompatible,
            format!("Found {v}. Select the pinned {pin} toolchain."),
        );
    }
    check(name, Available, format!("Reported version {v}."))
}

fn present(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() > 0)
        && fs::File::open(path).is_ok()
}

#[derive(Deserialize)]
struct ToolchainFile {
    toolchain: Toolchain,
}
#[derive(Deserialize)]
struct Toolchain {
    channel: String,
}

fn build(checks: &mut Checks, input: &Resolved) {
    let root = &input.checkout;
    let pin = input.plan().experiment().settings.toolchain();
    let git_marker = present(&root.join(".git/HEAD")) || present(&root.join(".git"));
    checks.push(if git_marker {
        check(
            "git_checkout_marker",
            Available,
            "Local Git checkout marker present. Requested refs remain unresolved.",
        )
    } else {
        check(
            "git_checkout_marker",
            Unavailable,
            "Set etl_path to a local Git checkout with a readable .git file or .git/HEAD.",
        )
    });

    // Even HEAD can have dirty, missing or untracked working-tree files.
    let files = [
        "Cargo.toml",
        "Cargo.lock",
        "crates/etl/Cargo.toml",
        "crates/etl-benchmarks/Cargo.toml",
        "crates/etl-benchmarks/src/bin/table_copy.rs",
    ];
    checks.push(if files.iter().all(|f| present(&root.join(f))) {
        check(
            "etl_checkout_layout",
            Available,
            "Working tree contains the ETL manifests, lockfile and table_copy source.",
        )
    } else {
        check(
            "etl_checkout_layout",
            Unavailable,
            "Working tree lacks readable ETL manifests, lockfile or table_copy source. Check etl_path.",
        )
    });

    let channel = read_text(&root.join("rust-toolchain.toml"))
        .ok()
        .and_then(|s| toml::from_str::<ToolchainFile>(&s).ok())
        .map(|file| file.toolchain.channel);
    checks.push(match channel.as_deref() {
        Some(found) if found == pin => check(
            "checkout_toolchain",
            Available,
            format!("Working tree requests Rust {pin}."),
        ),
        Some(_) => check(
            "checkout_toolchain",
            Incompatible,
            format!("Working tree differs from the planned Rust {pin} pin."),
        ),
        None => check(
            "checkout_toolchain",
            Unknown,
            "Cannot identify the working tree rust-toolchain.toml channel.",
        ),
    });
    checks.push(tool("git", probe::search("git"), "git version ", None));
    for name in ["rustc", "cargo"] {
        checks.push(tool(
            name,
            probe::rust_tool(name, pin),
            &format!("{name} "),
            Some(pin),
        ));
    }
    for name in ["cc", "c++"] {
        let version = probe::search(name)
            .ok_or(Failure::Missing)
            .and_then(|path| probe::run(&path, &["--version"]));
        checks.push(match version {
            Ok(out) if !out.trim().is_empty() => check(
                name,
                Available,
                "Version command succeeded. Compilation and linking remain unverified.",
            ),
            Ok(_) => failed(name, Failure::InvalidOutput),
            Err(error) => failed(name, error),
        });
    }
    checks.push(deferred(
        "revision_build",
        "Existence and compatibility of requested revisions remain unverified. \
         Working-tree files provide context only. Verify committed inputs and builds in Task 3.",
    ));
    checks.push(if input.plan().experiment().mode == Mode::Diagnostic {
        deferred("instrumentation","Per-batch diagnostics requested. Build compatibility, activation and qualification are unverified.")
    } else {skip("instrumentation")});
}

fn memory(input: &str) -> Option<MemoryBytes> {
    let mut fields = input
        .lines()
        .find_map(|s| s.strip_prefix("MemAvailable:"))?
        .split_whitespace();
    let kb: u64 = fields.next()?.parse().ok()?;
    if fields.next()? != "kB" {
        return None;
    }
    kb.checked_mul(1024).map(MemoryBytes)
}

fn reading<T>(value: Option<T>) -> Measurement<T> {
    value.map_or(
        Measurement::Unavailable {
            reason: Missing::LostObservation,
        },
        |value| Measurement::Observed { value },
    )
}

fn host(input: &Resolved, parent: &Path, checks: &mut Checks) -> Environment {
    let cpus = thread::available_parallelism().ok().map(|n| n.get() as u64);
    let mem = fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| memory(&s));
    let disk = reading(
        statvfs(parent)
            .ok()
            .and_then(|s| s.f_bavail.checked_mul(s.f_frsize)),
    );
    checks.push(if cfg!(target_os = "linux") {
        check("platform", Available, "Linux host.")
    } else {
        check("platform", Incompatible, "Select a Linux host.")
    });
    checks.push(match check_output_space(disk) {
        Err((status, detail)) => check("output_disk", status, detail),
        Ok(()) if access(parent, Access::WRITE_OK | Access::EXEC_OK).is_err() => check(
            "output_disk",
            Unavailable,
            "Choose a writable output parent.",
        ),
        Ok(()) => check(
            "output_disk",
            Available,
            "Free bytes on the nearest existing output parent. No writes tested.",
        ),
    });
    checks.push(deferred("resource_budget", "Verify space for builds, WAL and results, memory limits, affinity and isolation before execution."));
    Environment {
        schema_version: V1,
        plan_sha256: input.plan().digest().clone(),
        mode: input.plan().experiment().mode,
        os: env::consts::OS.into(),
        architecture: env::consts::ARCH.into(),
        available_logical_cpus: reading(cpus),
        host_available_memory_bytes: reading(mem),
        output_available_disk_bytes: disk,
        checks: Vec::new(),
    }
}

fn hardware_counters(devices: &Path) -> Finding {
    let cpu = fs::read_dir(devices).ok().and_then(|entries| {
        for entry in entries {
            let name = entry.ok()?.file_name();
            let name = name.to_string_lossy();
            if name == "cpu" || name.starts_with("cpu_") || name.starts_with("armv8_pmuv3") {
                return Some(true);
            }
        }
        Some(false)
    });
    if cpu == Some(false) && cfg!(target_arch = "x86_64") {
        check(
            "hardware_counters",
            Unavailable,
            "No CPU PMU exposed in sysfs. Hardware profiling is optional.",
        )
    } else {
        check(
            "hardware_counters",
            Unknown,
            "Event availability and access require a separate profiling probe.",
        )
    }
}

pub fn inspect(input: &Resolved) -> Result<Environment, Issue> {
    let ancestor = check_paths(input)?;
    let mut checks = Vec::new();
    let mut report = host(input, &ancestor, &mut checks);
    build(&mut checks, input);
    postgres::inspect(&mut checks, input);
    ducklake::inspect(&mut checks, input);
    checks.push(tool("perf", probe::search("perf"), "perf version ", None));
    checks.push(if probe::search("heaptrack").is_some() {
        check(
            "heaptrack_executable",
            Available,
            "Found on PATH. Allocator coverage unverified.",
        )
    } else {
        failed("heaptrack_executable", Failure::Missing)
    });
    checks.push(hardware_counters(Path::new(
        "/sys/bus/event_source/devices",
    )));
    let roles = requirements(input.plan());
    report.checks = checks
        .into_iter()
        .map(|finding| Capability {
            name: finding.name.into(),
            requirement: roles
                .get(finding.name)
                .copied()
                .unwrap_or(Requirement::Optional),
            status: finding.status,
            detail: finding.detail,
        })
        .collect();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_space_distinguishes_zero_from_unknown_before_access_checks() {
        for (bytes, expected) in [(None, Unknown), (Some(0), Unavailable)] {
            let (status, _) = check_output_space(reading(bytes)).unwrap_err();
            assert_eq!(status, expected);
        }
        check_output_space(reading(Some(1))).unwrap();
    }

    #[test]
    fn memory_requires_units_and_checked_conversion() {
        assert_eq!(memory("MemAvailable: 4 kB"), Some(MemoryBytes(4096)));
        assert_eq!(memory("MemAvailable: 4 MB"), None);
        assert_eq!(memory("MemAvailable: 18446744073709551615 kB"), None);
    }

    #[test]
    fn hardware_access_is_never_assumed() {
        let dir = tempfile::tempdir().unwrap();
        if cfg!(target_arch = "x86_64") {
            assert_eq!(hardware_counters(dir.path()).status, Unavailable);
        }
        fs::create_dir(dir.path().join("cpu")).unwrap();
        assert_eq!(hardware_counters(dir.path()).status, Unknown);
    }
}
