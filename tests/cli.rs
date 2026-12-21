//! Offline process tests. PATH, checkout, toolchains and output are private fixtures.
use etl_performance::{
    config::{Config, Overrides},
    environment::{Environment, Requirement},
    measurement::{Formula, Measurement, Missing},
    outcome::Availability,
    plan::{Mode, Plan},
};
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

    fn extensions(&self) {
        let platform = match std::env::consts::ARCH {
            "x86_64" => "linux_amd64",
            "aarch64" => "linux_arm64",
            _ => panic!("unsupported extension platform"),
        };
        for name in ["ducklake", "icu", "postgres_scanner"] {
            self.write(
                &format!("extensions/2.0.1/{platform}/{name}.duckdb_extension"),
                "fake",
            );
        }
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(self.path("etl"))
            .env_clear()
            .env("HOME", self.path("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?} {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn committed_checkout(&self) -> String {
        self.native_tools();
        self.executable("git", r#"exec git "$@""#);
        self.git(&["init", "--template="]);
        self.git(&["add", "."]);
        self.git(&["commit", "-m", "Audited pins"]);
        self.git(&["rev-parse", "HEAD"])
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
    fn plan(&self) -> Plan {
        serde_json::from_value(self.json(&["plan", "test.toml"], 0)["plan"].clone()).unwrap()
    }

    fn doctor(&self, code: i32) -> Environment {
        let v = self.json(&["doctor", "test.toml"], code);
        assert_eq!(v["required_checks_passed"], code == 0);
        let mut data = v["environment"].clone();
        let info: Environment = serde_json::from_value(data.clone()).unwrap();
        assert_eq!(serde_json::to_value(&info).unwrap(), data);
        assert_eq!(info.required_checks_passed(&self.plan()), code == 0);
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
    let plan = lab.plan();
    for name in [
        "docker",
        "docker_compose",
        "docker_daemon",
        "postgres_image",
    ] {
        let mut partial = good.clone();
        partial.checks.retain(|c| c.name != name);
        assert!(!partial.required_checks_passed(&plan), "{name}");
    }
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
    if !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        return;
    }
    lab.extensions();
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

#[test]
fn doctor_keeps_checkout_observations_separate_from_requested_revisions() {
    let lab = Lab::new();
    let pinned = lab.committed_checkout();
    let inspect = |requested: &str, observed: &str| {
        lab.write("test.toml", &NATIVE.replace("HEAD", requested));
        let before = snapshot(&lab.path("etl"));
        let report = lab.doctor(0);
        assert_eq!(snapshot(&lab.path("etl")), before);
        assert_eq!(status(&report, "checkout_toolchain"), observed);
        assert_eq!(status(&report, "revision_build"), "unknown");
        for name in ["checkout_toolchain", "etl_checkout_layout"] {
            let check = report.checks.iter().find(|c| c.name == name).unwrap();
            assert_eq!(check.requirement, Requirement::Optional);
            assert!(check.detail.to_lowercase().contains("working tree"));
        }
        let revision = report
            .checks
            .iter()
            .find(|c| c.name == "revision_build")
            .unwrap();
        assert_eq!(revision.requirement, Requirement::Deferred);
        assert!(revision.detail.contains("unverified"));
    };
    assert!(lab.git(&["status", "--porcelain"]).is_empty());
    inspect(&pinned, "available");

    let new_pin = "[toolchain]\nchannel = '1.96.0'";
    lab.write("etl/rust-toolchain.toml", new_pin);
    inspect(&pinned, "incompatible");
    inspect("HEAD", "incompatible");
    lab.git(&["commit", "-am", "Different pin"]);
    let different = lab.git(&["rev-parse", "HEAD"]);
    assert_ne!(pinned, different);
    inspect(&pinned, "incompatible");

    lab.write("etl/rust-toolchain.toml", "[toolchain]\nchannel = '1.95.0'");
    lab.git(&["commit", "-am", "Restore audited pin"]);
    inspect(&different, "available");
    inspect("absent-branch", "available");

    for file in ["rust-toolchain.toml", "Cargo.toml", "Cargo.lock"] {
        fs::remove_file(lab.path(&format!("etl/{file}"))).unwrap();
    }
    inspect(&pinned, "unknown");
    let text = String::from_utf8(lab.run(&["doctor", "test.toml"], 0).stdout).unwrap();
    assert!(text.contains("Optional  checkout_toolchain  Unknown"));
    assert!(text.contains("Deferred  revision_build  Unknown"));
    assert!(text.contains("Required local checks passed"));
    fs::rename(lab.path("etl/.git"), lab.path("saved-git")).unwrap();
    assert_eq!(status(&lab.doctor(3), "git_checkout_marker"), "unavailable");
}

#[test]
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn ducklake_working_tree_dependency_is_context_for_both_requested_refs() {
    let lab = Lab::new();
    let pinned = lab.committed_checkout();
    lab.extensions();
    lab.write(
        "test.toml",
        &format!(
            "{}candidate = 'absent'\ndestinations = ['ducklake']",
            NATIVE.replace("HEAD", &pinned)
        ),
    );
    lab.write(
        "etl/Cargo.toml",
        "[workspace.dependencies]\nduckdb = { version = '=0.0.1' }",
    );
    let plan = lab.plan();
    for expected in ["incompatible", "unknown"] {
        let report = lab.doctor(0);
        assert_eq!(status(&report, "duckdb_dependency"), expected);
        let dependency = report
            .checks
            .iter()
            .find(|c| c.name == "duckdb_dependency")
            .unwrap();
        assert_eq!(dependency.requirement, Requirement::Optional);
        assert_eq!(status(&report, "revision_build"), "unknown");
        for name in [
            "ducklake_extension_file",
            "icu_extension_file",
            "postgres_scanner_extension_file",
        ] {
            let mut partial = report.clone();
            partial.checks.retain(|c| c.name != name);
            assert!(!partial.required_checks_passed(&plan), "{name}");
        }
        if expected == "incompatible" {
            fs::remove_file(lab.path("etl/Cargo.toml")).unwrap();
        }
    }
}

#[test]
fn path_validation_precedes_parent_component_removal() {
    let lab = Lab::new();
    for dir in ["local/etl", "other/child", "other/etl", "etl"] {
        fs::create_dir_all(lab.path(dir)).unwrap();
    }
    symlink("../other/child", lab.path("local/link")).unwrap();
    symlink("missing", lab.path("local/dangling")).unwrap();
    let ambiguous = "local/link/../etl";
    assert_eq!(
        lab.path(ambiguous).canonicalize().unwrap(),
        lab.path("other/etl")
    );
    assert_ne!(
        lab.path(ambiguous).canonicalize().unwrap(),
        lab.path("local/etl")
    );
    lab.write("local/file", "file");
    let absolute = lab.path(ambiguous);
    for path in [
        ambiguous,
        absolute.to_str().unwrap(),
        "local/link/../../etl",
        "local/dangling/../etl",
        "local/file/../etl",
        "local/absent/../etl",
    ] {
        let config = NATIVE.replace("'etl'", &format!("'{path}'"));
        lab.write("test.toml", &config);
        assert_eq!(
            lab.json(&["plan", "test.toml"], 2)["error"]["field"],
            "etl_path"
        );
        assert!(
            Config::parse(&config)
                .unwrap()
                .resolve(lab.0.path(), Overrides::default())
                .is_err()
        );
    }
    for path in ["local/link", "local/link/sub", "local/dangling"] {
        lab.write("test.toml", &NATIVE.replace("'etl'", &format!("'{path}'")));
        assert_eq!(
            lab.json(&["plan", "test.toml"], 2)["error"]["field"],
            "etl_path"
        );
    }

    lab.executable(
        "git",
        &format!("touch '{}'", lab.path("unexpected").display()),
    );
    for (field, text) in [
        ("pg_bindir", NATIVE.replace("'bin'", "'local/link/../bin'")),
        (
            "extension_root",
            format!("{NATIVE}destinations = ['ducklake']\nextension_root = 'local/link/../ext'"),
        ),
        (
            "output_root",
            NATIVE.replace("'out'", "'local/link/../new'"),
        ),
    ] {
        lab.write("test.toml", &text);
        assert_eq!(
            lab.json(&["doctor", "test.toml"], 2)["error"]["field"],
            field
        );
    }
    lab.write("test.toml", NATIVE);
    let rejected = lab.json(
        &["doctor", "test.toml", "--pg-bindir", "local/link/../bin"],
        2,
    );
    assert_eq!(rejected["error"]["field"], "pg_bindir");
    assert!(!lab.path("unexpected").exists());
}

#[test]
fn paths_keep_the_configuration_base_and_normalize_only_real_directories() {
    let lab = Lab::new();
    lab.native_tools();
    let original = lab.plan();
    let nested = "config/plans/test.toml";
    let absolute = lab.path("etl");
    for path in [
        "../../etl",
        "../plans/../../etl",
        absolute.to_str().unwrap(),
    ] {
        let text = NATIVE
            .replace("'etl'", &format!("'{path}'"))
            .replace("'bin'", "'../../bin'");
        lab.write(nested, &text);
        let value = lab.json(&["plan", nested], 0);
        let plan: Plan = serde_json::from_value(value["plan"].clone()).unwrap();
        assert_eq!(
            plan.experiment().checkout_path_sha256,
            original.experiment().checkout_path_sha256
        );
        assert_eq!(plan.experiment().postgres, original.experiment().postgres);
        let doctor = lab.json(&["doctor", nested], 0);
        assert_eq!(doctor["environment"]["plan_sha256"], plan.digest().hex());
        assert!(!lab.path("config/plans/out").exists());
    }
    lab.write(
        "test.toml",
        &NATIVE.replace("'etl'", "'config/plans/../../etl'"),
    );
    assert_eq!(lab.plan().digest(), original.digest());
    lab.write(
        "test.toml",
        &NATIVE
            .replace("'etl'", "'config/../etl'")
            .replace("'out'", "'etl/results'"),
    );
    assert_eq!(
        lab.json(&["plan", "test.toml"], 2)["error"]["field"],
        "output_root"
    );

    lab.write(
        "test.toml",
        &NATIVE
            .replace("'out'", "'new/nested/out'")
            .replace("'etl'", "'missing/checkout'"),
    );
    lab.plan();
    assert_eq!(status(&lab.doctor(3), "git_checkout_marker"), "unavailable");
    assert!(!lab.path("new").exists());
    assert!(!lab.path("missing").exists());
}

#[test]
fn output_disk_requires_positive_observed_bytes_after_round_trip() {
    use Availability::{Available, Unavailable, Unknown};
    use Measurement::{Approximate, Derived, NotApplicable, Observed};

    let lab = Lab::new();
    lab.native_tools();
    let plan = lab.plan();
    let mut report = lab.doctor(0);
    let missing = Measurement::Unavailable {
        reason: Missing::LostObservation,
    };
    let formula = Formula::SampledPeak;
    for (bytes, status, passes) in [
        (Observed { value: 1 }, Available, true),
        (Observed { value: u64::MAX }, Available, true),
        // Coherent failures, including a parent without write access.
        (Observed { value: 0 }, Unavailable, false),
        (Observed { value: 1 }, Unavailable, false),
        (missing, Unknown, false),
        // Unsupported claims of availability.
        (Observed { value: 0 }, Available, false),
        (missing, Available, false),
        (NotApplicable, Available, false),
        (Derived { value: 1, formula }, Available, false),
        (Approximate { value: 1, formula }, Available, false),
    ] {
        report.output_available_disk_bytes = bytes;
        report
            .checks
            .iter_mut()
            .find(|c| c.name == "output_disk")
            .unwrap()
            .status = status;
        let json = serde_json::to_vec(&report).unwrap();
        let decoded: Environment = serde_json::from_slice(&json).unwrap();
        assert_eq!(decoded, report);
        assert_eq!(
            decoded.required_checks_passed(&plan),
            passes,
            "{bytes:?}, {status:?}"
        );
    }
}

#[test]
fn partial_report_cannot_certify_preflight() {
    let lab = Lab::new();
    lab.native_tools();
    let plan = lab.plan();
    let complete = lab.doctor(0);
    assert_eq!(status(&complete, "perf"), "unavailable");
    let mut report = complete.clone();
    report.checks.retain(|c| c.name == "platform");
    assert_eq!(report.checks[0].requirement, Requirement::Required);
    assert!(!report.required_checks_passed(&plan));
    report.checks.clear();
    assert!(!report.required_checks_passed(&plan));

    let mut required_only = complete.clone();
    required_only
        .checks
        .retain(|c| c.requirement == Requirement::Required);
    let mut names: Vec<_> = required_only
        .checks
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "c++",
            "cargo",
            "cc",
            "createdb",
            "git",
            "git_checkout_marker",
            "initdb",
            "output_disk",
            "pg_ctl",
            "platform",
            "postgres",
            "psql",
            "rustc",
        ]
    );
    required_only.checks.reverse();
    assert!(required_only.required_checks_passed(&plan));
    for (index, check) in complete.checks.iter().enumerate() {
        if check.requirement == Requirement::Required {
            let mut missing = complete.clone();
            missing.checks.remove(index);
            assert!(!missing.required_checks_passed(&plan), "{}", check.name);
            for downgrade in [Requirement::Optional, Requirement::Deferred] {
                let mut changed = complete.clone();
                changed.checks[index].requirement = downgrade;
                assert!(!changed.required_checks_passed(&plan), "{}", check.name);
            }
            for status in [
                Availability::Unavailable,
                Availability::Incompatible,
                Availability::Unknown,
                Availability::NotApplicable,
            ] {
                let mut changed = complete.clone();
                changed.checks[index].status = status;
                assert!(!changed.required_checks_passed(&plan), "{}", check.name);
            }
        }
        let mut duplicate = complete.clone();
        duplicate.checks.push(check.clone());
        assert!(!duplicate.required_checks_passed(&plan));
        duplicate.checks[index].status = Availability::Incompatible;
        let json = serde_json::to_vec(&duplicate).unwrap();
        let decoded: Environment = serde_json::from_slice(&json).unwrap();
        assert!(!decoded.required_checks_passed(&plan));
    }
}

#[test]
fn plan_identity_backend_destination_and_mode_define_the_report_requirements() {
    let lab = Lab::new();
    lab.native_tools();
    let native = lab.doctor(0);
    let mut wrong_mode = native.clone();
    wrong_mode.mode = Mode::Diagnostic;
    assert!(!wrong_mode.required_checks_passed(&lab.plan()));
    lab.write("test.toml", &NATIVE.replace("1000", "100000"));
    assert!(!native.required_checks_passed(&lab.plan()));

    for config in [
        NATIVE.replace(
            "pg_bindir = 'bin'",
            &format!(
                "backend = 'docker'\nimage_digest = 'sha256:{}'",
                "a".repeat(64)
            ),
        ),
        format!("{NATIVE}destinations = ['null', 'ducklake']"),
        format!("{NATIVE}mode = 'diagnostic'"),
    ] {
        lab.write("test.toml", &config);
        let other = lab.plan();
        assert!(!native.required_checks_passed(&other));
        // Even a relabeled report is missing the selected checks or has stale roles.
        let mut relabeled = native.clone();
        relabeled.mode = other.experiment().mode;
        relabeled.plan_sha256 = other.digest().clone();
        assert!(!relabeled.required_checks_passed(&other));
    }
}
