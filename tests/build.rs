//! Offline fixtures use actual Cargo metadata and synthetic tool and artifact
//! messages. Two opt-in tests also exercise real pinned tools or an ETL export.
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
// Audited 2f8ea8a4. Keep these small source boundaries byte-exact.
const ENTRY: &str = r#"etl_benchmarks::replicator_allocator!();

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    etl_benchmarks::table_copy::main().await
}
"#;
const LIB: &str = r#"pub mod allocator;
pub mod common;
pub mod hot_paths;
#[cfg(feature = "lock-contention")]
pub mod lock_contention;
#[cfg(feature = "snowflake")]
pub mod snowflake_encoder;
pub mod table_copy;
pub mod table_streaming;
"#;
const ALLOCATOR: &str = r#"//! Global allocator setup shared by the end-to-end benchmark binaries.

/// Installs jemalloc as the global allocator with the replicator's tuning.
///
/// Call it once at the top of a benchmark binary so the benchmark allocates
/// the way `etl-replicator` does. Jemalloc reads its options from a
/// `malloc_conf` symbol in the final binary, so the items are emitted there
/// instead of living in this library. The option string must match
/// `crates/etl-replicator/src/main.rs`, where each option is explained.
#[macro_export]
macro_rules! replicator_allocator {
    () => {
        /// Jemalloc, as the replicator uses.
        #[cfg(not(target_env = "msvc"))]
        #[global_allocator]
        static GLOBAL: ::tikv_jemallocator::Jemalloc = ::tikv_jemallocator::Jemalloc;

        /// The replicator's jemalloc options.
        #[cfg(all(target_os = "linux", not(target_env = "msvc")))]
        #[unsafe(export_name = "malloc_conf")]
        static MALLOC_CONF: &[u8] = b"narenas:8,background_thread:true,metadata_thp:auto,dirty_decay_ms:10000,muzzy_decay_ms:10000,tcache_max:8192,abort_conf:true\0";

        /// The replicator's jemalloc options, under the prefixed symbol macOS
        /// uses.
        #[cfg(all(target_os = "macos", not(target_env = "msvc")))]
        #[unsafe(export_name = "_rjem_malloc_conf")]
        static MALLOC_CONF: &[u8] = b"narenas:8,background_thread:true,metadata_thp:auto,dirty_decay_ms:10000,muzzy_decay_ms:10000,tcache_max:8192,abort_conf:true\0";
    };
}
"#;
const ALLOC_PATH: &str = "crates/etl-benchmarks/src/allocator.rs";
const LIB_PATH: &str = "crates/etl-benchmarks/src/lib.rs";
const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";
const JEMALLOC: &[(&str, &str, &str)] = &[
    (
        "tikv-jemallocator",
        "0.6.1",
        "0359b4327f954e0567e69fb191cf1436617748813819c94b8cd4a431422d053a",
    ),
    (
        "tikv-jemalloc-sys",
        "0.6.1+5.3.0-1-ge13ca993e8ccb9ba9847cc330696e02839f328f7",
        "cd8aa5b2ab86a2cefa406d889139c162cbb230092f7d1d7cbc1716405d852a3b",
    ),
];
const CACHE: &str = ".etl-performance-builds";
const SECRET: &str = "must_not_survive_769";
const ROOT: &str = r#"[workspace]
members = ["crates/*"]
resolver = "3"
[workspace.package]
edition = "2024"
rust-version = "1.95.0"
[workspace.dependencies]
tikv-jemallocator = { version = "0.6.1", default-features = false, features = ["background_threads_runtime_support", "unprefixed_malloc_on_supported_platforms"] }
duckdb = { path = "crates/duckdb", version = "=1.20001.0" }
[profile.release]
opt-level = 3
lto = "thin"
codegen-units = 16
"#;
const HELP: &str = "Usage: table_copy run [OPTIONS]

Options:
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
'--help') echo 'Commands:
  run  Start' ;;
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
            if bin {
                let mut lib = unit;
                lib["target"] = json!({"kind":["lib"], "name":"etl_benchmarks", "src_path":format!("$PWD/{LIB_PATH}")});
                lib["executable"] = Value::Null;
                script.push_str(&format!("{lib}\n"));
            }
        }
        for &(name, version, _) in JEMALLOC {
            let unit = json!({
                "reason":"compiler-artifact",
                "package_id":format!("{REGISTRY}#{name}@{version}"),
                "manifest_path":format!("$CARGO_HOME/registry/{name}/Cargo.toml"),
                "target":{"name":name.replace('-', "_"),"kind":["lib"], "src_path":format!("$CARGO_HOME/registry/{name}/src/lib.rs")},
                "profile":{"opt_level":"3","debug_assertions":false,"overflow_checks":false,"test":false},
                "features":["background_threads_runtime_support","unprefixed_malloc_on_supported_platforms"]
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
anyhow="1"
tokio={version="1",features=["rt-multi-thread","macros"]}
[target.'cfg(not(target_env = "msvc"))'.dependencies]
tikv-jemallocator={workspace=true}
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
        lab.put(DRIVER, ENTRY);
        lab.put(LIB_PATH, LIB);
        lab.put(ALLOC_PATH, ALLOCATOR);
        for module in ["hot_paths", "table_streaming"] {
            lab.put(&format!("crates/etl-benchmarks/src/{module}.rs"), "");
        }
        lab.put(
            "crates/etl-benchmarks/src/common.rs",
            "struct DuckLakeDestination; impl DuckLakeDestination { fn builder() {} } pub fn init() { DuckLakeDestination::builder(); }",
        );
        lab.put(
            "crates/etl-destinations/src/ducklake/config.rs",
            r#"const DUCKDB_EXTENSION_VERSION: &str = "2.0.1";
const EXTENSIONS: [&str; 3] = ["icu.duckdb_extension", "ducklake.duckdb_extension", "postgres_scanner.duckdb_extension"];
"#,
        );
        lab.put(
            "crates/etl-benchmarks/src/table_copy.rs",
            &format!(
                r#"#[cfg(any(debug_assertions, bad, not(feature="ducklake")))]
compile_error!("wrong release settings");
enum TableStateType {{ FinishedCopy }}
pub async fn main() -> anyhow::Result<()> {{
    let _ = TableStateType::FinishedCopy;
    match std::env::args().skip(1).collect::<Vec<_>>().join(" ").as_str() {{
        "--help" => println!("Commands:\n  run  Start"),
        "help run" => println!("{HELP}"),
        _ => std::process::exit(11),
    }}
    Ok(())
}}"#
            ),
        );
        // Synthetic artifact messages use matching package IDs. The release
        // test below lets actual Cargo resolve and lock the complete graph.
        let mut lock = String::from("version = 4\n");
        for (name, version, _) in CRATES {
            lock += &format!("[[package]]\nname='{name}'\nversion='{version}'\n");
        }
        for (name, version, checksum) in JEMALLOC {
            lock += &format!(
                "[[package]]\nname='{name}'\nversion='{version}'\nsource='{REGISTRY}'\nchecksum='{checksum}'\n"
            );
        }
        lab.put("Cargo.lock", &lock);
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
fn build_from_isolated_committed_source() {
    check_isolated_build(Lab::new());
}

#[test]
#[ignore = "requires Rust 1.95.0 and ETL_FIXTURE_CARGO_HOME with anyhow 1, tokio 1 (macros, rt-multi-thread) and tikv-jemallocator 0.6.1"]
fn build_real_locked_release_from_isolated_committed_source() {
    let lab = Lab::new();
    let home = std::env::var_os("ETL_FIXTURE_CARGO_HOME").unwrap();
    let out = Command::new(tool("cargo"))
        .current_dir(lab.repo(""))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("RUSTC", tool("rustc"))
        .env("HOME", lab.path("home"))
        .env("CARGO_HOME", &home)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    lab.commit();
    fs::create_dir_all(lab.path("home")).unwrap();
    symlink(home, lab.path("home/.cargo")).unwrap();
    for name in ["cargo", "rustc"] {
        let path = lab.path("bin").join(name);
        fs::remove_file(&path).unwrap();
        symlink(tool(name), path).unwrap();
    }
    check_isolated_build(lab);
}

fn check_isolated_build(lab: Lab) {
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
    assert_eq!(
        build["compatibility"]["required_destination_values"],
        json!(["null", "ducklake"])
    );
    assert!(
        build["compatibility"]["unverified"]
            .as_array()
            .unwrap()
            .contains(&json!("allocator_runtime"))
    );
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

#[test]
fn rejects_system_despite_compiled_dependency_and_commented_markers() {
    let lab = Lab::new();
    lab.put(
        DRIVER,
        r#"// replicator_allocator!() table_copy::main()
#[global_allocator]
static ACTIVE: std::alloc::System = std::alloc::System;
fn main() {}"#,
    );
    lab.commit();
    lab.fail("unsupported_revision");
}

#[test]
fn rejects_partial_lab_treatment_before_compilation() {
    let lab = Lab::new();
    lab.cargo("exit 72");
    for probe in [
        r#"tracing::info!(target:"etl_lab", "dispatch");"#,
        "tracing::info!(\n target /* target */ :\n \"etl_lab\", \"dispatch\");",
        "pub(crate) struct LabBatch {}",
        "struct LabPartition {}",
        "struct LabWrite {}",
        "struct Completed { lab_sent: bool }",
        "tokio::task_local! { static LAB: u64; }",
        "crate::lab_update(|b| b.flush = \"pressure\");",
        "let lab_start = Instant::now();",
        r##"tracing::info!(target: r#"etl_lab"#, "completed");"##,
        r#"crate::lab_update(|_| tracing::info!(target: "changed", "completed"));"#,
    ] {
        lab.put("crates/etl/src/moved.rs", probe);
        lab.commit();
        lab.fail("unsupported_revision");
    }
}

#[test]
fn rejects_unadvertised_destination() {
    let lab = Lab::new();
    lab.synthetic(|s| s.replace("null, ducklake]", "null, csv]\n\nDisabled driver: ducklake"));
    lab.fail("incompatible_executable");
}

#[test]
fn rejects_pre_policy_cache_entry() {
    let lab = Lab::new();
    let v = lab.json(&[], 0);
    let path = lab.path(v["build"]["builds"][0]["manifest"].as_str().unwrap());
    let current = fs::read_to_string(&path).unwrap();
    let old = current.replace("\"verification_policy\":2,", "");
    assert_ne!(old, current);
    write(&path, &old);
    lab.fail("invalid_manifest");
    assert_eq!(fs::read_to_string(path).unwrap(), old);
}

#[test]
fn rejects_inactive_changed_or_misdirected_allocator_and_entry() {
    let lab = Lab::new();
    for (file, source, changed) in [
        (
            DRIVER,
            ENTRY,
            r#"const MARKERS: &str = "replicator_allocator!() table_copy::main()"; fn main() {}"#
                .into(),
        ),
        (
            DRIVER,
            ENTRY,
            ENTRY.replace("etl_benchmarks::replicator_allocator!();", ""),
        ),
        (
            DRIVER,
            ENTRY,
            ENTRY.replace(
                "table_copy::main()",
                "other::main() /* table_copy::main() */",
            ),
        ),
        (
            ALLOC_PATH,
            ALLOCATOR,
            ALLOCATOR.replace("#[global_allocator]", "#[cfg(any())]\n#[global_allocator]"),
        ),
        (
            ALLOC_PATH,
            ALLOCATOR,
            ALLOCATOR.replace("#[macro_export]", ""),
        ),
        (
            ALLOC_PATH,
            ALLOCATOR,
            ALLOCATOR.replace("narenas:8", "narenas:4"),
        ),
        (
            ALLOC_PATH,
            ALLOCATOR,
            ALLOCATOR.replace("= \"malloc_conf\"", "= \"other\""),
        ),
        (
            LIB_PATH,
            LIB,
            LIB.replace("pub mod allocator;", "#[cfg(any())] pub mod allocator;"),
        ),
        (
            "Cargo.toml",
            ROOT,
            ROOT.replace("background_threads_runtime_support", "profiling"),
        ),
    ] {
        assert_ne!(source, changed);
        lab.put(file, &changed);
        lab.commit();
        lab.fail("unsupported_revision");
        lab.put(file, source);
    }
    let lock = fs::read_to_string(lab.repo("Cargo.lock")).unwrap();
    lab.put("Cargo.lock", &lock.replace(JEMALLOC[0].2, &"0".repeat(64)));
    lab.commit();
    lab.fail("unsupported_revision");
    lab.put("Cargo.lock", &lock);
    lab.put("crates/etl-benchmarks/src/other.rs", LIB);
    let path = "crates/etl-benchmarks/Cargo.toml";
    let manifest = fs::read_to_string(lab.repo(path)).unwrap();
    lab.put(
        path,
        &manifest.replace("cfg(not(target_env = \"msvc\"))", "cfg(windows)"),
    );
    lab.commit();
    lab.fail("unsupported_revision");
    lab.put(path, &(manifest + "\n[lib]\npath='src/other.rs'\n"));
    lab.commit();
    lab.fail("unsupported_revision");
}

#[test]
fn requires_compiled_allocator_and_benchmark_library() {
    let lab = Lab::new();
    for (from, to) in [
        ("background_threads_runtime_support", "profiling"),
        ("tikv_jemalloc_sys", "wrong_sys"),
        ("etl_benchmarks", "other_lib"),
        (LIB_PATH, "src/other.rs"),
    ] {
        lab.synthetic(|s| {
            assert!(s.contains(from));
            s.replace(from, to)
        });
        lab.fail("incompatible_executable");
    }
}

#[test]
fn stock_accepts_unrelated_rust_and_documentation_changes() {
    let lab = Lab::new();
    lab.put(
        "crates/etl/src/lib.rs",
        r#"//! lab_update with LabBatch and LAB
// tracing::info!(target: "etl_lab", "dispatch");
/* lab_update */
pub fn unrelated() -> u32 { 42 }
"#,
    );
    lab.commit();
    lab.json(&[], 0);
}

#[test]
fn cache_rejects_rehashed_unsupported_evidence() {
    let lab = Lab::new();
    let v = lab.json(&[], 0);
    let build = &v["build"]["builds"][0];
    let path = lab.path(build["manifest"].as_str().unwrap());
    let original = fs::read_to_string(&path).unwrap();
    // Preserve struct order and refresh both digests. Integrity alone would
    // allow these records, so failure must come from semantic validation.
    for (from, to) in [
        ("no recognized lab probes", "verified lab patch postimages"),
        ("background_threads_runtime_support", "profiling"),
    ] {
        assert!(original.contains(from));
        let changed = original.replace(from, to);
        let artifact = changed
            .split_once("\"artifact\":")
            .unwrap()
            .1
            .split_once(",\"artifact_sha256\":")
            .unwrap()
            .0;
        let changed = changed.replace(
            build["artifact_sha256"].as_str().unwrap(),
            Digest256::of(artifact.as_bytes()).hex(),
        );
        let record = changed
            .strip_prefix("{\"record\":")
            .unwrap()
            .rsplit_once(",\"manifest_sha256\":")
            .unwrap()
            .0;
        let changed = changed.replace(
            build["manifest_sha256"].as_str().unwrap(),
            Digest256::of(record.as_bytes()).hex(),
        );
        write(&path, &changed);
        lab.fail("invalid_manifest");
        assert_eq!(fs::read_to_string(&path).unwrap(), changed);
    }
    write(&path, original);
    assert_eq!(lab.json(&[], 0)["build"]["builds"][0]["reused"], true);
}

#[test]
#[ignore = "requires ETL_FIXTURE_EXPORT pointing to a private git archive of 2f8ea8a4"]
fn audited_stock_and_diagnostic_postimages() {
    let lab = Lab(tempdir().unwrap());
    let export = PathBuf::from(std::env::var_os("ETL_FIXTURE_EXPORT").unwrap());
    assert!(!export.join(".git").exists());
    assert!(
        Command::new("cp")
            .arg("-a")
            .arg(export)
            .arg(lab.repo(""))
            .status()
            .unwrap()
            .success()
    );
    lab.git(&["init", "--template=", "-b", "main"]);
    lab.git(&["add", "-f", "."]);
    lab.commit();
    lab.plan("HEAD", "");
    lab.script("rustc", "exit 1");
    lab.cargo("exit 72");
    // Both reach the compile sentinel only after exact source, postimage
    // (diagnostic) and actual metadata checks.
    for mode in ["stock", "diagnostic"] {
        let v = lab.json(&["--mode", mode], 3);
        assert_eq!(v["error"]["exit_code"], 72, "{v}");
    }
    let completion = "crates/etl/src/destination/async_result.rs";
    let original = fs::read_to_string(lab.repo(completion)).unwrap();
    lab.put(completion, &format!("{original}\n// changed boundary\n"));
    lab.commit();
    let v = lab.json(&["--mode", "diagnostic"], 3);
    assert_eq!(v["error"]["kind"], "unsupported_diagnostic", "{v}");
    assert!(v["error"]["message"].as_str().unwrap().contains(completion));
    lab.put(completion, &original);
    lab.commit();
    let patch = concat!(env!("CARGO_MANIFEST_DIR"), "/src/build/diagnostic.patch");
    lab.git(&["apply", "--check", "--whitespace=error", patch]);
    lab.git(&["apply", "--whitespace=error", patch]);
    lab.git(&["apply", "--reverse", "--check", patch]);
    lab.git(&["apply", "--reverse", patch]);
    assert!(lab.git(&["status", "--porcelain"]).is_empty());
    lab.git(&["apply", patch]);
    lab.commit();
    let files = lab.git(&["diff", "--name-only", "HEAD^", "HEAD"]);
    let originals: Vec<_> = files
        .lines()
        .map(|p| (p, fs::read_to_string(lab.repo(p)).unwrap()))
        .collect();
    for replacement in [
        "target: \"etl_lab\"",
        "target:\"etl_lab\"",
        "target\n :\n \"etl_lab\"",
    ] {
        let mut count = 0;
        for (path, text) in &originals {
            count += text.matches("target: \"etl_lab\"").count();
            lab.put(path, &text.replace("target: \"etl_lab\"", replacement));
        }
        assert_eq!(count, 9);
        if replacement != "target: \"etl_lab\"" {
            lab.commit();
        }
        for mode in ["stock", "diagnostic"] {
            let v = lab.json(&["--mode", mode], 3);
            assert_eq!(v["error"]["kind"], "unsupported_revision", "{v}");
            assert!(v["error"]["build_log"].is_null());
        }
    }
}

#[test]
fn run_rejects_a_help_compatible_substitute_before_acquisition() {
    let lab = Lab::new();
    lab.plan("main", "widths=[8]");
    let build = lab.json(&[], 0);
    assert_eq!(build["build"]["builds"][0]["mode"], "stock");
    let output = Command::new(BIN)
        .current_dir(lab.0.path())
        .args(["run", "plan.toml", "--json"])
        .output()
        .unwrap();
    let trial = check(output, 3);
    assert_eq!(trial["stage"], "build");
    assert_eq!(trial["build_error"]["kind"], "unsupported_revision");
    assert_eq!(trial["observation"], "not_started");
    assert_eq!(trial["passed"], false);
    assert!(!lab.path(".etl-pg").exists());
}
