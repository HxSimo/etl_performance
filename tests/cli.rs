//! Offline process tests. PATH, checkout, toolchains and output are private fixtures.
use etl_performance::{environment::Environment, plan::Plan};
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::{TempDir, tempdir};

const NATIVE: &str = "schema_version = 1
etl_path = 'etl'
revision = 'HEAD'
output_root = 'out'
pg_bindir = 'bin'
rows = 1000
";
const SECRET: &str = "sensitive_value_731";
const BIN: &str = env!("CARGO_BIN_EXE_etl-performance");

struct Lab(TempDir);

impl Lab {
    fn new() -> Self {
        let lab = Self(tempdir().unwrap());
        lab.write("test.toml", NATIVE);
        fs::create_dir(lab.path("bin")).unwrap();
        lab
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn write(&self, name: &str, body: &str) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap()
    }

    fn executable(&self, name: &str, body: &str) {
        let file = format!("bin/{name}");
        self.write(&file, &format!("#!/bin/sh\nset -eu\n{body}\n"));
        fs::set_permissions(self.path(&file), fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn build_tools(&self) {
        self.write("etl/.git/HEAD", "ref: refs/heads/main");
        self.write(
            "etl/Cargo.toml",
            "[workspace.dependencies]\nduckdb = { version = '=1.20001.0' }",
        );
        self.write("etl/rust-toolchain.toml", "[toolchain]\nchannel = '1.95.0'");
        for file in [
            "Cargo.lock",
            "crates/etl/Cargo.toml",
            "crates/etl-benchmarks/Cargo.toml",
            "crates/etl-benchmarks/src/bin/table_copy.rs",
        ] {
            self.write(&format!("etl/{file}"), "fixture");
        }
        for (name, version) in [
            ("git", "git version 2.43.0"),
            ("cargo", "cargo 1.95.0"),
            ("rustc", "rustc 1.95.0"),
            ("cc", "cc"),
            ("c++", "c++"),
        ] {
            self.executable(
                name,
                &format!(
                    r#"
test "$*" = "--version"
test "$PWD" = /
test "$CARGO_NET_OFFLINE" = true
test "$RUSTUP_AUTO_INSTALL" = 0
test "$GIT_OPTIONAL_LOCKS" = 0
test -z "${{PGPASSWORD-}}${{DOCKER_HOST-}}${{RUSTUP_TOOLCHAIN-}}"
echo "{version} {SECRET}"
echo "{SECRET}" >&2"#
                ),
            );
        }
    }

    fn native_tools(&self) {
        self.build_tools();
        for name in ["postgres", "initdb", "pg_ctl", "psql", "createdb"] {
            self.executable(
                name,
                &format!("test \"$*\" = --version\necho '{name} (PostgreSQL) 18.7'"),
            );
        }
    }

    fn command(&self) -> Command {
        let mut c = Command::new(BIN);
        c.current_dir(self.0.path())
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("PGPASSWORD", SECRET)
            .env("DOCKER_HOST", "tcp://invalid:9000")
            .env("RUSTUP_TOOLCHAIN", "missing");
        c
    }

    fn run(&self, args: &[&str], code: i32) -> Output {
        let result = self.command().args(args).output().unwrap();
        for bytes in [&result.stdout, &result.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains(SECRET));
        }
        assert_eq!(result.status.code(), Some(code), "{result:?}");
        result
    }

    fn json(&self, args: &[&str], code: i32) -> Value {
        let mut flags = args.to_vec();
        flags.push("--json");
        let out = self.run(&flags, code);
        assert!(out.stderr.is_empty());
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn doctor(&self, code: i32) -> Environment {
        let v = self.json(&["doctor", "test.toml"], code);
        assert_eq!(v["required_checks_passed"], code == 0);
        let mut data = v["environment"].clone();
        let info: Environment = serde_json::from_value(data.clone()).unwrap();
        assert_eq!(serde_json::to_value(&info).unwrap(), data);
        data["schema_version"] = 2.into();
        assert!(serde_json::from_value::<Environment>(data).is_err());
        info
    }
}

fn status(report: &Environment, name: &str) -> String {
    let check = report.checks.iter().find(|c| c.name == name).unwrap();
    serde_json::to_value(check.status)
        .unwrap()
        .as_str()
        .unwrap()
        .into()
}

#[test]
fn command_surface_help_and_errors() {
    let lab = Lab::new();
    let help = String::from_utf8(lab.run(&["--help"], 0).stdout).unwrap();
    assert!(help.contains("doctor") && help.contains("plan"));
    let version = String::from_utf8(lab.run(&["--version"], 0).stdout).unwrap();
    assert!(version.contains(env!("CARGO_PKG_VERSION")));
    let out = lab.run(&["plan", "test.toml"], 0);
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("unresolved")
    );
    assert!(out.stderr.is_empty());
    assert_eq!(
        lab.json(&["plan", "missing.toml"], 1)["error"]["kind"],
        "io"
    );
    for cmd in ["run", "compare", "report"] {
        assert_eq!(lab.json(&[cmd], 2)["error"]["kind"], "invalid_arguments");
    }
    let out = lab.run(&["plan", "test.toml", "--width", "7"], 2);
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8(out.stderr).unwrap().contains("widths"));
}

#[test]
fn precedence_and_conflicts() {
    let lab = Lab::new();
    lab.write(
        "test.toml",
        &format!("{NATIVE}mode = 'diagnostic'\nwidths = [128]"),
    );
    let file = lab.json(&["plan", "test.toml"], 0);
    assert_eq!(file["plan"]["experiment"]["mode"], "diagnostic");
    let cli = lab.json(
        &[
            "plan",
            "test.toml",
            "--mode",
            "stock",
            "--width",
            "8",
            "--rows",
            "100000",
        ],
        0,
    );
    let p: Plan = serde_json::from_value(cli["plan"].clone()).unwrap();
    assert_eq!(p.experiment().dataset.rows, 100000);
    assert_eq!(cli["plan"]["experiment"]["mode"], "stock");
    assert_eq!(
        cli["plan"]["experiment"]["dataset"]["widths"],
        serde_json::json!([8])
    );
    assert_eq!(
        cli["overrides"],
        serde_json::json!(["mode", "rows", "widths"])
    );
    assert_ne!(cli["plan"]["plan_sha256"], file["plan"]["plan_sha256"]);
    lab.json(
        &[
            "plan",
            "test.toml",
            "--mode",
            "stock",
            "--mode",
            "diagnostic",
        ],
        2,
    );
    lab.json(&["plan", "test.toml", "--backend", "docker"], 2);
    lab.json(&["plan", "test.toml", "--rows", "4294967296"], 2);
}

#[test]
fn secrets_never_reach_errors_or_reports() {
    let lab = Lab::new();
    for arg in ["--mode", "--rows", "--destination", "--width", "--backend"] {
        lab.json(&["plan", "test.toml", arg, SECRET], 2);
        lab.run(&["plan", "test.toml", arg, SECRET], 2);
    }
    lab.json(&["plan", SECRET], 1);
    lab.json(&["plan", "test.toml", &format!("--{SECRET}")], 2);
    for text in [
        format!("{NATIVE}password = '{SECRET}'"),
        format!("{NATIVE}mode = '{SECRET}'"),
        format!("{NATIVE}bad = '{SECRET}"),
        NATIVE.replace("HEAD", &format!("postgres://user:{SECRET}@host")),
        NATIVE.replace("'etl'", &format!("'postgres://user:{SECRET}@host'")),
    ] {
        lab.write("test.toml", &text);
        lab.json(&["plan", "test.toml"], 2);
        lab.run(&["doctor", "test.toml"], 2);
    }
    lab.write(
        "test.toml",
        &NATIVE
            .replace("HEAD", SECRET)
            .replace("'out'", &format!("'{SECRET}'")),
    );
    lab.json(&["plan", "test.toml"], 0);
    lab.run(&["doctor", "test.toml"], 3);
    let output = lab
        .command()
        .env("PGSERVICE", SECRET)
        .args(["doctor", "test.toml"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(SECRET));
}

#[test]
fn output_ownership_and_symlink_checks_precede_probes() {
    let lab = Lab::new();
    lab.executable(
        "git",
        &format!("touch '{}'", lab.path("unexpected").display()),
    );
    lab.write("used/keep", "sentinel");
    symlink(lab.path("used"), lab.path("alias")).unwrap();
    symlink(lab.path("missing"), lab.path("dangling")).unwrap();
    for output in [
        "used",
        "used/keep/file",
        "alias/new",
        "dangling",
        "etl/results",
        "bin/results",
        "/",
        ".",
        "",
    ] {
        lab.write(
            "test.toml",
            &NATIVE.replace("'out'", &format!("'{output}'")),
        );
        lab.json(&["doctor", "test.toml"], 2);
    }
    assert!(!lab.path("unexpected").exists());
    assert_eq!(
        fs::read_to_string(lab.path("used/keep")).unwrap(),
        "sentinel"
    );
}

fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            entries.push((path.clone(), vec![]));
            entries.extend(snapshot(&path));
        } else {
            entries.push((path.clone(), fs::read(path).unwrap()));
        }
    }
    entries.sort();
    entries
}

#[test]
fn offline_native_success_needs_no_profilers_and_makes_no_files() {
    let lab = Lab::new();
    lab.native_tools();
    let before = snapshot(lab.0.path());
    let info = lab.doctor(0);
    assert_eq!(status(&info, "postgres"), "available");
    assert_eq!(status(&info, "docker"), "not_applicable");
    assert_eq!(status(&info, "perf"), "unavailable");
    assert_eq!(status(&info, "heaptrack_executable"), "unavailable");
    assert_eq!(status(&info, "revision_build"), "unknown");
    assert_eq!(status(&info, "instrumentation"), "not_applicable");
    lab.run(&["doctor", "test.toml"], 0);
    assert_eq!(snapshot(lab.0.path()), before);
}

#[test]
fn missing_incompatible_and_failed_tools() {
    let lab = Lab::new();
    let missing = lab.doctor(3);
    for name in ["git", "rustc", "cargo", "etl_checkout_layout", "pg_ctl"] {
        assert_eq!(status(&missing, name), "unavailable");
    }
    lab.native_tools();
    lab.executable("rustc", "echo 'rustc 1.94.0'");
    lab.executable("cargo", &format!("echo {SECRET}; exit 1"));
    lab.executable("git", &format!("echo {SECRET}"));
    lab.executable("postgres", "echo 'postgres (PostgreSQL) 19.0'");
    lab.executable("initdb", "echo 'initdb (PostgreSQL) 18.6'");
    let info = lab.doctor(3);
    for name in ["rustc", "postgres", "initdb"] {
        assert_eq!(status(&info, name), "incompatible");
    }
    assert_eq!(status(&info, "cargo"), "unavailable");
    assert_eq!(status(&info, "git"), "unknown");
}

#[test]
fn rustup_proxies_are_not_invoked() {
    let lab = Lab::new();
    lab.executable(
        "rustup",
        &format!("touch '{}'", lab.path("invoked").display()),
    );
    symlink(lab.path("bin/rustup"), lab.path("bin/rustc")).unwrap();
    fs::hard_link(lab.path("bin/rustup"), lab.path("bin/cargo")).unwrap();
    let info = lab.doctor(3);
    assert_eq!(status(&info, "rustc"), "unavailable");
    assert_eq!(status(&info, "cargo"), "unavailable");
    assert!(!lab.path("invoked").exists());
}

#[test]
fn docker_cli_daemon_and_pinned_local_image_are_independent() {
    let lab = Lab::new();
    lab.build_tools();
    let digest = "a".repeat(64);
    lab.write(
        "test.toml",
        &NATIVE.replace(
            "pg_bindir = 'bin'",
            &format!("backend = 'docker'\nimage_digest = 'sha256:{digest}'"),
        ),
    );
    let missing = lab.doctor(3);
    assert_eq!(status(&missing, "docker"), "unavailable");
    assert_eq!(status(&missing, "docker_daemon"), "unknown");
    assert_eq!(status(&missing, "postgres"), "not_applicable");
    let script = |daemon: &str| {
        format!(
            r#"
test -z "${{DOCKER_HOST-}}"
case "$*" in
  "--version") echo "Docker version 29.0.0, build {SECRET}" ;;
  "compose version --short") echo "v2.23.1" ;;
  "--host unix:///var/run/docker.sock version --format {{{{.Server.Version}}}}") {daemon} ;;
  "--host unix:///var/run/docker.sock image inspect --format {{{{.Id}}}} postgres@sha256:{digest}") echo sha256:{digest} ;;
  *) touch '{}'; exit 2 ;;
esac"#,
            lab.path("unexpected").display()
        )
    };
    lab.executable("docker", &script("exit 1"));
    let blocked = lab.doctor(3);
    assert_eq!(status(&blocked, "docker"), "available");
    assert_eq!(status(&blocked, "docker_daemon"), "unavailable");
    assert_eq!(status(&blocked, "postgres_image"), "unknown");
    lab.executable("docker", &script("echo 29.0.0"));
    let good = lab.doctor(0);
    assert_eq!(status(&good, "postgres_image"), "available");
    assert_eq!(status(&good, "postgres_runtime"), "unknown");
    assert!(!lab.path("unexpected").exists());
}

#[test]
fn ducklake_presence_is_distinct_from_loadability() {
    let lab = Lab::new();
    lab.native_tools();
    lab.write(
        "test.toml",
        &format!("{NATIVE}mode = 'diagnostic'\ndestinations = ['ducklake']"),
    );
    let report = lab.doctor(3);
    assert_eq!(status(&report, "duckdb_dependency"), "available");
    assert_eq!(status(&report, "ducklake_extension_file"), "unavailable");
    let platform = match std::env::consts::ARCH {
        "x86_64" => "linux_amd64",
        "aarch64" => "linux_arm64",
        _ => return,
    };
    for name in ["ducklake", "icu", "postgres_scanner"] {
        lab.write(
            &format!("extensions/2.0.1/{platform}/{name}.duckdb_extension"),
            "fake",
        );
    }
    let report = lab.doctor(0);
    assert_eq!(status(&report, "ducklake_extension_file"), "available");
    assert_eq!(status(&report, "ducklake_runtime"), "unknown");
    assert_eq!(status(&report, "instrumentation"), "unknown");
}

#[test]
fn custom_pg_directory_does_not_authorize_execution() {
    let lab = Lab::new();
    lab.build_tools();
    lab.executable(
        "postgres",
        &format!("touch '{}'", lab.path("unexpected").display()),
    );
    fs::create_dir(lab.path("other")).unwrap();
    fs::rename(lab.path("bin/postgres"), lab.path("other/postgres")).unwrap();
    lab.write("test.toml", &NATIVE.replace("'bin'", "'other'"));
    let info = lab.doctor(3);
    assert_eq!(status(&info, "postgres"), "unknown");
    assert!(!lab.path("unexpected").exists());
}

#[test]
fn tool_timeout_has_a_reason_and_preserves_partial_report() {
    let lab = Lab::new();
    lab.native_tools();
    lab.executable("git", "sleep 30");
    let start = std::time::Instant::now();
    let report = lab.doctor(3);
    assert!(start.elapsed() < std::time::Duration::from_secs(15));
    let git = report.checks.iter().find(|c| c.name == "git").unwrap();
    assert!(git.detail.contains("deadline"));
    assert_eq!(status(&report, "postgres"), "available");
}
