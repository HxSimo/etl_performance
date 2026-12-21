//! Offline laboratory tests. The tool probes are synthetic. One test delegates
//! the actual locked compile to the installed Cargo and rustc on a tiny workspace.
use etl_performance::Digest256;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::{TempDir, tempdir};

const BIN: &str = env!("CARGO_BIN_EXE_etl-performance");
const DRIVER: &str = "crates/etl-benchmarks/src/bin/table_copy.rs";
const CACHE: &str = ".etl-performance-builds";
const SECRET: &str = "must_not_survive_769";
const ROOT: &str = r#"[workspace]
members = ["crates/*"]
resolver = "3"
[workspace.package]
edition = "2024"
rust-version = "1.95.0"
[workspace.dependencies]
duckdb = { path = "crates/duckdb", version = "=1.20001.0" }
[profile.release]
opt-level = 3
lto = "thin"
codegen-units = 16
"#;
const HELP: &str = "Usage: table_copy run [OPTIONS]
  --destination <DESTINATION> [possible values: null, ducklake]
  --publication-name <NAME>
  --table-ids <IDS>
  --expected-row-count <ROWS>
  --max-table-sync-workers <COUNT>
  --max-copy-connections-per-table <COUNT>
  --report-path <FILE>
  --ducklake-catalog-url <URL>
  --ducklake-data-path <DIR>
  --ducklake-pool-size <COUNT>";
const CRATES: &[(&str, &str, &[&str])] = &[
    ("etl-benchmarks", "0.1.0", &["ducklake"]),
    (
        "etl",
        "0.1.0",
        &["benchmarking", "test-utils", "tls-rustls-ring"],
    ),
    ("etl-destinations", "0.1.0", &["ducklake"]),
    (
        "duckdb",
        "1.20001.0",
        &["appender-arrow", "bundled", "json", "parquet"],
    ),
    ("libduckdb-sys", "1.20001.0", &["bundled"]),
    ("tikv-jemallocator", "0.1.0", &[]),
];
fn write(path: &Path, bytes: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}
fn snapshot(path: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut result = BTreeMap::new();
    for entry in fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            result.extend(snapshot(&path));
        } else {
            result.insert(path.clone(), fs::read(path).unwrap());
        }
    }
    result
}
fn tool(name: &str) -> PathBuf {
    let cargo = Path::new(env!("CARGO"));
    let sibling = cargo.with_file_name(name);
    if sibling.is_file() && !sibling.canonicalize().unwrap().ends_with("rustup") {
        return sibling;
    }
    let out = Command::new("rustup")
        .args(["which", name])
        .output()
        .unwrap();
    assert!(out.status.success());
    PathBuf::from(String::from_utf8(out.stdout).unwrap().trim())
}
struct Lab(TempDir);
impl Lab {
    fn path(&self, p: &str) -> PathBuf {
        self.0.path().join(p)
    }
    fn repo(&self, p: &str) -> PathBuf {
        self.path("etl").join(p)
    }
    fn put(&self, p: &str, s: &str) {
        write(&self.repo(p), s);
    }
    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(self.repo(""))
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=Lab",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().into()
    }
    fn commit(&self) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-m", "fixture"]);
        self.git(&["rev-parse", "HEAD"])
    }
    fn plan(&self, name: &str, extra: &str) {
        write(
            &self.path("plan.toml"),
            format!(
                "schema_version=1\netl_path='etl'\nrevision='{name}'\noutput_root='out'\nrows=1000\n{extra}\n"
            ),
        );
    }
    fn cmd(&self) -> Command {
        let mut c = Command::new(BIN);
        c.current_dir(self.0.path())
            .args(["build", "plan.toml"])
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("RUSTFLAGS", "--cfg bad")
            .env("CARGO_ENCODED_RUSTFLAGS", "bad")
            .env("CARGO_PROFILE_RELEASE_OPT_LEVEL", "0")
            .env("CARGO_TARGET_DIR", self.repo("target"))
            .env("RUSTC_WRAPPER", "missing")
            .env("RUSTUP_TOOLCHAIN", "missing")
            .env("CARGO_REGISTRY_TOKEN", SECRET)
            .env("GIT_DIR", self.path("bad"));
        c
    }
    fn json(&self, args: &[&str], code: i32) -> Value {
        check(self.cmd().args(args).arg("--json").output().unwrap(), code)
    }
    fn fail(&self, kind: &str) {
        let v = self.json(&[], 3);
        assert_eq!(v["error"]["kind"], kind, "{v}");
    }
    fn script(&self, name: &str, body: &str) {
        let path = self.path("bin").join(name);
        let s = format!(
            r#"#!/bin/sh
set -eu
if [ "$*" = "--print sysroot" ] && [ -z "${{CARGO_HOME-}}" ]; then echo /nonexistent; exit; fi
if [ "$*" = "-vV" ] && [ -z "${{CARGO_HOME-}}" ]; then
cat <<'EOF_VERSION'
{name} 1.95.0 (fixture)
release: 1.95.0
host: {}-unknown-linux-{}
commit-hash: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
LLVM version: 22.0.0
EOF_VERSION
exit
fi
{body}
"#,
            std::env::consts::ARCH,
            if cfg!(target_env = "musl") {
                "musl"
            } else {
                "gnu"
            }
        );
        write(&path, s);
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fn cargo(&self, build: &str) {
        self.script("cargo",&format!(r#"
test -z "${{CARGO_REGISTRY_TOKEN-}}${{RUSTC_WRAPPER-}}${{CARGO_PROFILE_RELEASE_OPT_LEVEL-}}${{RUSTFLAGS-}}${{RUSTUP_TOOLCHAIN-}}"
test "$CARGO_NET_OFFLINE" = true
test "$GIT_OPTIONAL_LOCKS" = 0
test "$CARGO_ENCODED_RUSTFLAGS" = "--remap-path-prefix=$(dirname "$PWD")=/etl-lab"
if [ "$1" = metadata ]; then exec '{}' "$@"; fi
test "$*" = 'build --locked --release -p etl-benchmarks --features ducklake --bin table_copy --offline --message-format=json'
{build}
"#,tool("cargo").display()));
    }
    fn synthetic(&self, edit: impl FnOnce(String) -> String) {
        let mut script = format!(
            r#"
mkdir -p "$CARGO_TARGET_DIR/release"
cat > "$CARGO_TARGET_DIR/release/table_copy" <<'DRIVER'
#!/bin/sh
case "$*" in
'--help') echo '  run  Start' ;;
'help run') echo '{HELP}' ;;
*) exit 12 ;;
esac
DRIVER
chmod 700 "$CARGO_TARGET_DIR/release/table_copy"
cat <<MESSAGES
"#
        );
        for &(name, version, features) in CRATES {
            let bin = name == "etl-benchmarks";
            let unit = json!({
                "reason":"compiler-artifact",
                "package_id":format!("path+file://$PWD/crates/{name}#{version}"),
                "manifest_path":format!("$PWD/crates/{name}/Cargo.toml"),
                "target":{"name":if bin {"table_copy"}else{name},"kind":[if bin {"bin"}else{"lib"}],
                    "src_path":if bin {format!("$PWD/{DRIVER}")}else{format!("$PWD/crates/{name}/src/lib.rs")}},
                "profile":{"opt_level":"3","debug_assertions":false,"overflow_checks":false,"test":false},
                "features":features,"executable":bin.then_some("$CARGO_TARGET_DIR/release/table_copy")
            });
            script.push_str(&format!("{unit}\n"));
        }
        script.push_str("{\"reason\":\"build-finished\",\"success\":true}\nMESSAGES\n");
        self.cargo(&edit(script));
    }
    fn new() -> Self {
        let lab = Self(tempdir().unwrap());
        lab.plan("HEAD", "");
        lab.put("Cargo.toml", ROOT);
        lab.put("rust-toolchain.toml", "[toolchain]\nchannel='1.95.0'");
        lab.put(".cargo/config.toml", "[alias]\nx='check'");
        lab.put(".gitignore", "ignored\n");
        for (name, version, _) in CRATES {
            let config = match *name {
                "etl-benchmarks" => {
                    r#"[features]
ducklake=["dep:etl-destinations","etl-destinations/ducklake"]
[dependencies]
etl={path="../etl",features=["benchmarking","test-utils","tls-rustls-ring"]}
etl-destinations={path="../etl-destinations",optional=true}
tikv-jemallocator={path="../tikv-jemallocator"}
"#
                }
                "etl" => "[features]\nbenchmarking=[]\ntest-utils=[]\ntls-rustls-ring=[]",
                "etl-destinations" => {
                    r#"[features]
ducklake=["dep:duckdb"]
[dependencies]
duckdb={workspace=true,optional=true,features=["appender-arrow","json","parquet","bundled"]}
"#
                }
                "duckdb" => {
                    r#"[features]
appender-arrow=[]
json=[]
parquet=[]
bundled=["libduckdb-sys/bundled"]
[dependencies]
libduckdb-sys={path="../libduckdb-sys"}
"#
                }
                "libduckdb-sys" => "[features]\nbundled=[]",
                _ => "",
            };
            lab.put(&format!("crates/{name}/Cargo.toml"),&format!("[package]\nname='{name}'\nversion='{version}'\nedition.workspace=true\nrust-version.workspace=true\n{config}\n"));
            lab.put(&format!("crates/{name}/src/lib.rs"), "// fixture\n");
        }
        lab.put(
            "crates/etl-benchmarks/src/allocator.rs",
            "// tikv_jemallocator::Jemalloc",
        );
        lab.put(
            "crates/etl-benchmarks/src/common.rs",
            "// DuckLakeDestination::builder",
        );
        lab.put(
            "crates/etl-benchmarks/src/table_copy.rs",
            "// TableStateType::FinishedCopy",
        );
        lab.put(
            "crates/etl-destinations/src/ducklake/config.rs",
            r#"const DUCKDB_EXTENSION_VERSION: &str = "2.0.1";
// "icu.duckdb_extension" "ducklake.duckdb_extension" "postgres_scanner.duckdb_extension"
"#,
        );
        lab.put(
            DRIVER,
            &format!(
                r#"// replicator_allocator!() table_copy::main()
#[cfg(any(debug_assertions, bad, not(feature="ducklake")))]
compile_error!("wrong release settings");
fn main() {{
    match std::env::args().skip(1).collect::<Vec<_>>().join(" ").as_str() {{
        "--help" => println!("  run  Start"),
        "help run" => println!("{HELP}"),
        _ => std::process::exit(11),
    }}
}}"#
            ),
        );
        let out = Command::new(tool("cargo"))
            .current_dir(lab.repo(""))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("RUSTC", tool("rustc"))
            .env("HOME", lab.path("home"))
            .args(["generate-lockfile", "--offline"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        lab.git(&["init", "--template=", "-b", "main"]);
        lab.commit();
        lab.script(
            "rustc",
            &format!("exec '{}' \"$@\"", tool("rustc").display()),
        );
        lab.synthetic(|s| s);
        lab
    }
}
fn check(output: Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let s = String::from_utf8(output.stdout).unwrap();
    assert!(!s.contains(SECRET), "{s}");
    serde_json::from_str(&s).unwrap()
}

#[test]
fn build_real_locked_release_from_isolated_committed_source() {
    let lab = Lab::new();
    lab.cargo(&format!("exec '{}' \"$@\"", tool("cargo").display()));
    lab.put(DRIVER, "compile_error!(\"staged\");");
    lab.git(&["add", DRIVER]);
    lab.put(DRIVER, "compile_error!(\"dirty\");");
    lab.put("ignored", "private");
    lab.put("untracked", "private");
    fs::remove_file(lab.repo("Cargo.lock")).unwrap();
    let before = snapshot(&lab.repo(""));
    let report = lab.json(&[], 0);
    assert_eq!(snapshot(&lab.repo("")), before);
    assert!(!lab.path("out").exists());
    let build = &report["build"]["builds"][0];
    assert_eq!(build["reused"], false);
    assert_eq!(build["commit"], lab.git(&["rev-parse", "HEAD"]));
    let manifest = lab.path(build["manifest"].as_str().unwrap());
    let record: Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    assert_eq!(
        record["record"]["artifact"]["executable_sha256"],
        build["executable_sha256"]
    );
    assert_eq!(lab.json(&[], 0)["build"]["builds"][0]["reused"], true);
}
#[test]
fn build_cache_same_commit_roles_and_both_sinks() {
    let lab = Lab::new();
    lab.git(&["tag", "-a", "release", "-m", "test"]);
    lab.plan("main", "candidate='release'");
    let v = lab.json(&[], 0);
    let list = &v["build"]["builds"];
    assert_eq!(list[0]["request"]["role"], "primary");
    assert_eq!(list[1]["request"]["role"], "candidate");
    assert_ne!(list[0]["request"], list[1]["request"]);
    assert_eq!(list[0]["artifact_sha256"], list[1]["artifact_sha256"]);
    assert_eq!(list[1]["reused"], true);
    lab.plan(
        list[0]["commit"].as_str().unwrap(),
        "destinations=['null','ducklake']",
    );
    let v = lab.json(&[], 0);
    let build = &v["build"]["builds"][0];
    assert_eq!(build["input_sha256"], list[0]["input_sha256"]);
    assert_eq!(build["reused"], true);
    assert_eq!(v["build"]["extensions"]["files"]["icu"]["available"], false);
    assert!(
        build["compatibility"]["unverified"]
            .as_array()
            .unwrap()
            .contains(&json!("copy"))
    );
    let out = lab.cmd().output().unwrap();
    assert!(out.status.success() && String::from_utf8(out.stdout).unwrap().contains("reused"));
}

#[test]
fn revision_rejects_missing_ambiguous_noncommit_and_incomplete_objects() {
    let lab = Lab::new();
    lab.plan("missing-ref", "");
    lab.fail("missing_revision");
    lab.plan("HEAD", "candidate='absent'");
    assert_eq!(lab.json(&[], 3)["error"]["role"], "candidate");
    let blob = lab.git(&["rev-parse", "HEAD:Cargo.toml"]);
    lab.plan(&blob, "");
    lab.fail("not_commit");
    lab.git(&["tag", "main"]);
    lab.plan("main", "");
    lab.fail("ambiguous_revision");
    lab.plan("refs/heads/main", "");
    let path = lab.repo(".git/objects").join(&blob[..2]).join(&blob[2..]);
    fs::remove_file(path).unwrap();
    lab.fail("missing_object");
}

#[test]
fn revision_branch_motion_after_resolution_keeps_both_selected_commits() {
    let lab = Lab::new();
    let a = lab.git(&["rev-parse", "HEAD"]);
    lab.git(&["branch", "moving"]);
    lab.put("extra", "revision B");
    let b = lab.commit();
    // Simulate an independent branch update after resolution at the first
    // compiler probe. Preparations still use the original candidate ID.
    lab.plan("HEAD", "candidate='moving'");
    let tool = lab.path("bin/rustc");
    let script = fs::read_to_string(&tool).unwrap().replace(
        "set -eu",
        &format!(
            "set -eu\ngit -C '{}' branch -f moving {b}",
            lab.repo("").display()
        ),
    );
    write(&tool, script);
    let v = lab.json(&[], 0);
    let builds = &v["build"]["builds"];
    assert_eq!(lab.git(&["rev-parse", "moving"]), b);
    assert_eq!(builds[0]["commit"], b);
    assert_eq!(builds[1]["commit"], a);
    assert_ne!(builds[0]["input_sha256"], builds[1]["input_sha256"]);
}

#[test]
fn source_isolation_rejects_export_attributes_gitlinks_and_escaping_symlinks() {
    let lab = Lab::new();
    lab.put(".gitattributes", "Cargo.lock export-ignore\n");
    lab.commit();
    lab.fail("materialization");
    lab.put(".gitattributes", "file export-subst\n");
    lab.put("file", "$Format:%H$");
    lab.commit();
    lab.fail("materialization");
    lab.put(".gitattributes", "");
    symlink("../unowned", lab.repo("escape")).unwrap();
    lab.commit();
    lab.fail("materialization");
    let sha = lab.git(&["rev-parse", "HEAD"]);
    lab.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{sha},external"),
    ]);
    lab.git(&["commit", "-m", "submodule"]);
    lab.fail("unsupported_revision");
}

#[test]
fn source_isolation_rejects_cache_aliases_and_ancestor_configuration() {
    let lab = Lab::new();
    symlink(lab.repo(""), lab.path(CACHE)).unwrap();
    lab.fail("invalid_cache");
    fs::remove_file(lab.path(CACHE)).unwrap();
    fs::create_dir(lab.path(CACHE)).unwrap();
    lab.fail("invalid_cache");
    fs::remove_dir(lab.path(CACHE)).unwrap();
    write(
        &lab.path(".cargo/config.toml"),
        "[build]\nrustflags=['--cfg','bad']",
    );
    lab.fail("unsupported_revision");
}

#[test]
fn build_compatibility_checks_committed_configuration() {
    let lab = Lab::new();
    let lock = fs::read(lab.repo("Cargo.lock")).unwrap();
    fs::remove_file(lab.repo("Cargo.lock")).unwrap();
    lab.commit();
    lab.fail("missing_source");
    write(&lab.repo("Cargo.lock"), lock);
    for (file, from, to, kind) in [
        (
            "Cargo.toml",
            "opt-level = 3",
            "opt-level = 1",
            "unsupported_revision",
        ),
        (
            "Cargo.toml",
            "=1.20001.0",
            "=1.10000.0",
            "unsupported_revision",
        ),
        (
            "rust-toolchain.toml",
            "1.95.0",
            "stable",
            "incompatible_toolchain",
        ),
        (
            "crates/etl-benchmarks/Cargo.toml",
            "etl-destinations/ducklake",
            "etl-destinations/other",
            "unsupported_revision",
        ),
        (
            "crates/etl-benchmarks/Cargo.toml",
            "etl-benchmarks",
            "other",
            "unsupported_revision",
        ),
        (
            "crates/etl-benchmarks/Cargo.toml",
            "[package]",
            "[package]\nautobins=false",
            "unsupported_revision",
        ),
        (
            ".cargo/config.toml",
            "[alias]",
            "[env]",
            "unsupported_revision",
        ),
    ] {
        let s = fs::read_to_string(lab.repo(file)).unwrap();
        lab.put(file, &s.replace(from, to));
        lab.commit();
        lab.fail(kind);
        lab.put(file, &s);
    }
    lab.commit();
    let rustc = lab.path("bin/rustc");
    let body = fs::read_to_string(&rustc).unwrap();
    write(&rustc, body.replace("1.95.0", "1.96.0"));
    lab.fail("incompatible_toolchain");
    fs::remove_file(rustc).unwrap();
    lab.fail("missing_tool");
}

#[test]
fn cache_identity_includes_lockfile_compiler_and_features() {
    let lab = Lab::new();
    let build = || lab.json(&[], 0)["build"]["builds"][0].clone();
    let a = build();
    let rustc = lab.path("bin/rustc");
    let body = fs::read_to_string(&rustc).unwrap();
    write(&rustc, body.replace("22.0.0", "22.0.1"));
    let b = build();
    assert_ne!(a["input_sha256"], b["input_sha256"]);
    let lock = fs::read_to_string(lab.repo("Cargo.lock")).unwrap() + "\n# amended\n";
    lab.put("Cargo.lock", &lock);
    lab.commit();
    let c = build();
    assert_ne!(b["input_sha256"], c["input_sha256"]);
    let manifest: Value =
        serde_json::from_slice(&fs::read(lab.path(c["manifest"].as_str().unwrap())).unwrap())
            .unwrap();
    assert_eq!(
        manifest["record"]["inputs"]["source"]["lock_sha256"],
        Digest256::of(lock.as_bytes()).hex()
    );
    let path = "crates/etl-benchmarks/Cargo.toml";
    lab.put(
        path,
        &fs::read_to_string(lab.repo(path))
            .unwrap()
            .replace("[features]", "[features]\ndefault=['another']\nanother=[]"),
    );
    lab.commit();
    lab.synthetic(|s| s.replacen("[\"ducklake\"]", "[\"ducklake\",\"another\"]", 1));
    let d = build();
    assert_ne!(d["input_sha256"], c["input_sha256"]);
}

#[test]
fn cache_rejects_manifest_corruption_missing_modified_and_partial_artifacts() {
    let lab = Lab::new();
    let v = lab.json(&[], 0);
    let manifest = lab.path(v["build"]["builds"][0]["manifest"].as_str().unwrap());
    let exe = manifest.with_file_name("table_copy");
    let original = fs::read(&manifest).unwrap();
    let mut broken: Value = serde_json::from_slice(&original).unwrap();
    broken["record"]["compatibility"]["status"] = json!("qualified");
    write(&manifest, broken.to_string());
    lab.fail("invalid_manifest");
    write(&manifest, &original);
    write(&exe, "corrupt");
    lab.fail("invalid_cache");
    fs::remove_file(&exe).unwrap();
    lab.fail("invalid_cache");
    fs::remove_file(&manifest).unwrap();
    lab.fail("invalid_cache");
}

#[test]
fn cache_atomic_publication_and_concurrent_builds() {
    let lab = Lab::new();
    lab.cargo("exit 72");
    lab.fail("compilation");
    let stale = lab
        .path(CACHE)
        .join(".staging-abandoned/publish/table_copy");
    write(&stale, "partial");
    lab.synthetic(|s| s);
    let first = lab
        .cmd()
        .arg("--json")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let b = lab.json(&[], 0);
    let a = check(first.wait_with_output().unwrap(), 0);
    let (a, b) = (&a["build"]["builds"][0], &b["build"]["builds"][0]);
    assert_eq!(a["manifest_sha256"], b["manifest_sha256"]);
    assert_ne!(a["reused"], b["reused"]);
    assert_eq!(fs::read_to_string(stale).unwrap(), "partial");
}

#[test]
fn compatibility_requires_cargo_evidence_and_complete_help() {
    let lab = Lab::new();
    for (from, to) in [
        ("[\"ducklake\"]", "[]"),
        ("--report-path", "--report-path-new"),
        ("  run  Start", "  execute  Start"),
        ("Usage: table_copy run", "Usage: table_copy wrong"),
        ("\"opt_level\":\"3\"", "\"opt_level\":\"0\""),
        ("\"success\":true", "\"success\":false"),
        ("\"name\":\"table_copy\"", "\"name\":\"other\""),
        ("/etl-benchmarks#", "/other#"),
    ] {
        lab.synthetic(|s| {
            assert!(s.contains(from));
            s.replace(from, to)
        });
        lab.fail("incompatible_executable");
    }
    lab.synthetic(|s| s + "unlink \"$CARGO_TARGET_DIR/release/table_copy\"\n");
    lab.fail("incompatible_executable");
    lab.synthetic(|s| s + "echo '# modified' >> Cargo.lock\n");
    lab.fail("materialization");
}

#[test]
fn compatibility_diagnostic_mismatch_never_reuses_stock() {
    let lab = Lab::new();
    lab.json(&[], 0);
    let v = lab.json(&["--mode", "diagnostic"], 3);
    assert_eq!(v["error"]["kind"], "unsupported_diagnostic");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("COPY reception")
    );
}

#[test]
fn build_failure_timeout_and_dependency_diagnostics_are_sanitized() {
    let lab = Lab::new();
    lab.cargo(&format!("echo {SECRET} >&2; exit 42"));
    let v = lab.json(&[], 3);
    assert_eq!(v["error"]["exit_code"], 42);
    let log = fs::read_to_string(lab.path(v["error"]["build_log"].as_str().unwrap())).unwrap();
    assert!(!log.contains(SECRET));
    assert_eq!(
        serde_json::from_str::<Value>(&log).unwrap()["exit_code"],
        42
    );
    assert_eq!(v["error"]["kind"], "compilation");
    lab.cargo("echo 'no matching package named example' >&2; exit 101");
    lab.fail("missing_dependency");
    lab.cargo("sleep 30");
    let v = lab.json(&["--build-timeout-s", "1"], 3);
    assert_eq!(v["error"]["kind"], "timeout");
    lab.cargo("yes private | head -c 35000000 >&2");
    lab.fail("excessive_output");
    lab.synthetic(|s| s);
    assert_eq!(lab.json(&[], 0)["build"]["builds"][0]["reused"], false);
}

#[test]
fn build_interrupt_terminates_group_and_blocks_publication() {
    let lab = Lab::new();
    let started = lab.path("started");
    let escaped = lab.path("escaped");
    lab.cargo(&format!(
        "(sleep 1; touch '{}') &\ntouch '{}'\nsleep 30",
        escaped.display(),
        started.display()
    ));
    let child = lab
        .cmd()
        .arg("--json")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !started.exists() {
        assert!(start.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(10));
    }
    use rustix::process::{Pid, Signal, kill_process};
    kill_process(Pid::from_child(&child), Signal::TERM).unwrap();
    let v = check(child.wait_with_output().unwrap(), 3);
    assert_eq!(v["error"]["kind"], "interrupted");
    thread::sleep(Duration::from_millis(1050));
    assert!(!escaped.exists());
    assert!(
        fs::read_dir(lab.path(CACHE))
            .unwrap()
            .all(|e| e.unwrap().path().is_file())
    );
}

#[test]
fn build_inputs_are_path_independent_but_binary_equality_is_separate() {
    let lab = Lab::new();
    // Simulate an output affected by the build location, without changing
    // either the source or the compiler used by the fixture.
    lab.synthetic(|s| {
        s + r#"case "$PWD" in
    */varied/*) echo '# different link' >> "$CARGO_TARGET_DIR/release/table_copy" ;;
esac
"#
    });
    let first = lab.json(&[], 0)["build"]["builds"][0].clone();
    fs::create_dir(lab.path("other")).unwrap();
    let plan = fs::read_to_string(lab.path("plan.toml"))
        .unwrap()
        .replace("'out'", "'other/out'");
    write(&lab.path("plan.toml"), &plan);
    let other = lab.json(&[], 0)["build"]["builds"][0].clone();
    assert_eq!(first["input_sha256"], other["input_sha256"]);
    assert_eq!(first["artifact_sha256"], other["artifact_sha256"]);
    assert_eq!(first["manifest_sha256"], other["manifest_sha256"]);
    fs::create_dir(lab.path("varied")).unwrap();
    write(
        &lab.path("plan.toml"),
        plan.replace("other/out", "varied/out"),
    );
    let varied = lab.json(&[], 0)["build"]["builds"][0].clone();
    assert_eq!(first["input_sha256"], varied["input_sha256"]);
    assert_ne!(first["artifact_sha256"], varied["artifact_sha256"]);
    assert_ne!(first["executable_sha256"], varied["executable_sha256"]);
}

#[test]
fn compatibility_extension_observations_do_not_qualify_or_invalidate_the_binary() {
    let lab = Lab::new();
    lab.plan("HEAD", "destinations=['ducklake']");
    let platform = if cfg!(target_arch = "aarch64") {
        "linux_arm64"
    } else {
        "linux_amd64"
    };
    let icu = lab.path(&format!("extensions/2.0.1/{platform}/icu.duckdb_extension"));
    write(&icu, "fixture");
    let a = lab.json(&[], 0);
    let ext = &a["build"]["extensions"]["files"]["icu"];
    assert_eq!(ext["sha256"], Digest256::of(b"fixture").hex());
    assert_eq!(ext["available"], true);
    assert_eq!(ext["loadability_verified"], false);
    assert_eq!(ext["authenticity_verified"], false);
    if cfg!(target_arch = "x86_64") {
        assert_eq!(ext["matches_audit_digest"], false);
    }
    write(&icu, "different");
    let b = lab.json(&[], 0);
    assert_ne!(
        b["build"]["extensions"]["files"]["icu"]["sha256"],
        ext["sha256"]
    );
    assert_eq!(b["build"]["builds"][0]["reused"], true);
}

#[test]
fn build_cache_seed_preserves_registry_and_excludes_user_configuration() {
    let lab = Lab::new();
    let home = lab.path("home/.cargo");
    write(
        &home.join("registry/index/fixture/.cache/co/nf/config"),
        "index",
    );
    write(&home.join("registry/cache/fixture/packed.crate"), "crate");
    write(&home.join("registry/src/unpacked"), SECRET);
    write(&home.join("git/db/fixture/config"), SECRET);
    write(&home.join("git/db/fixture/objects/pack/test"), "objects");
    write(&home.join("git/checkouts/edited"), SECRET);
    write(&home.join("credentials.toml"), SECRET);
    write(&home.join("config.toml"), SECRET);
    let initial = snapshot(&home);
    lab.synthetic(|s| {
        format!(
            r#"
test -f "$CARGO_HOME/registry/index/fixture/.cache/co/nf/config"
test -f "$CARGO_HOME/registry/cache/fixture/packed.crate"
test -f "$CARGO_HOME/git/db/fixture/objects/pack/test"
test ! -e "$CARGO_HOME/config.toml"
test ! -e "$CARGO_HOME/credentials.toml"
test ! -e "$CARGO_HOME/git/db/fixture/config"
test ! -e "$CARGO_HOME/git/checkouts/edited"
test ! -e "$CARGO_HOME/registry/src/unpacked"
{s}"#
        )
    });
    lab.json(&[], 0);
    assert_eq!(snapshot(&home), initial);
}

#[test]
fn build_cancelled_during_final_help_never_publishes() {
    let lab = Lab::new();
    lab.synthetic(|s| s.replace("'help run') echo", "'help run') kill -INT \"$PPID\"; echo"));
    lab.fail("interrupted");
    assert!(
        fs::read_dir(lab.path(CACHE))
            .unwrap()
            .all(|e| e.unwrap().path().is_file())
    );
}
