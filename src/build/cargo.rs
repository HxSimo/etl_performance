//! Resolve workspace paths with metadata, then collect features from actual
//! compilation units. Workspace-wide metadata can unify unrelated features.
use super::{
    Error, Kind, Result, Supervisor,
    tools::{self, Tools},
};
use crate::{Digest256, local, probe};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};
use toml::Value;

const PACKAGE: &str = "etl-benchmarks";
const BENCH: &str = "crates/etl-benchmarks/Cargo.toml";
const DRIVER: &str = "crates/etl-benchmarks/src/bin/table_copy.rs";
const LIB: &str = "crates/etl-benchmarks/src/lib.rs";
const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";
const ALLOCATOR_FEATURES: [&str; 2] = [
    "background_threads_runtime_support",
    "unprefixed_malloc_on_supported_platforms",
];
// 2f8ea8a4: Tokio entry and macro call, unconditional module exports, and
// the entire macro (non-MSVC #[global_allocator] and Linux malloc_conf).
// Review changes to these boundaries explicitly, independently of ETL logic.
const DRIVER_SOURCES: &[(&str, &str)] = &[
    (
        DRIVER,
        "d9d04508b5763a381a15696d795e23a1e2cd0a25a84efabd6da1ace72929e44d",
    ),
    (
        LIB,
        "831c3d8b170bac4767b0e63b7881eb1416a46691b6d41bc7344646ed3340a351",
    ),
    (
        "crates/etl-benchmarks/src/allocator.rs",
        "f92164a64284cc674a0944f73f7de4aa6c274edfb00e95753aa85fbfdf095edd",
    ),
];
const ALLOCATOR_CRATES: &[(&str, &str, &str)] = &[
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
const DUCKDB: &str = "1.20001.0";
const FLAGS: &[&str] = &[
    "build",
    "--locked",
    "--release",
    "-p",
    PACKAGE,
    "--features",
    "ducklake",
    "--bin",
    "table_copy",
    "--offline",
    "--message-format=json",
];

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Recipe {
    args: Vec<String>,
    release: BTreeMap<String, String>,
    allocator_source: String,
    environment: BTreeMap<String, String>,
    patches: BTreeMap<String, String>,
    locked: Vec<Package>,
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    name: String,
    version: String,
    source_sha256: Option<Digest256>,
    git_revision: Option<String>,
    checksum: Option<Digest256>,
}

fn read(root: &Path, name: &str) -> Result<String> {
    let file = root.join(name);
    if !file
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() > 0)
    {
        return Err(Error::missing(name));
    }
    local::read_text(&file).map_err(|_| Error::missing(name))
}
fn parse(root: &Path, name: &str) -> Result<Value> {
    toml::from_str(&read(root, name)?)
        .map_err(|_| Error::unsupported("Malformed committed Cargo or toolchain TOML."))
}
fn at<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(value, |v, k| v.get(k))
}
fn string<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    at(v, key)?.as_str()
}
fn contains(v: &Value, key: &str, needle: &str) -> bool {
    at(v, key)
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|e| e.as_str() == Some(needle)))
}

fn locked(root: &Path) -> Result<Vec<Package>> {
    #[derive(Deserialize)]
    struct Lock {
        package: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        name: String,
        version: String,
        source: Option<String>,
        checksum: Option<Digest256>,
    }
    let invalid =
        || Error::unsupported("Invalid Cargo.lock or unrecognized locked dependency source.");
    let lock: Lock = toml::from_str(&read(root, "Cargo.lock")?).map_err(|_| invalid())?;
    lock.package
        .into_iter()
        .map(|p| {
            let mut git_revision = None;
            let mut source_sha256 = None;
            if let Some(s) = p.source {
                let origin = if s.starts_with("git+https://") {
                    let (url, rev) = s.rsplit_once('#').ok_or_else(invalid)?;
                    if rev.len() != 40 || !rev.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err(invalid());
                    }
                    git_revision = Some(rev.to_owned());
                    url
                } else if s.starts_with("registry+https://") && p.checksum.is_some() {
                    &s
                } else {
                    return Err(invalid());
                };
                source_sha256 = Some(Digest256::of(origin.as_bytes()));
            }
            Ok(Package {
                name: p.name,
                version: p.version,
                checksum: p.checksum,
                source_sha256,
                git_revision,
            })
        })
        .collect()
}

fn validate_paths(root: &Path, base: &Path, value: &Value) -> Result<()> {
    match value {
        Value::Table(t) => {
            for (k, v) in t {
                if k == "path"
                    && let Some(s) = v.as_str()
                    && (Path::new(s).is_absolute()
                        || !base
                            .join(s)
                            .canonicalize()
                            .is_ok_and(|p| p.starts_with(root)))
                {
                    return Err(Error::unsupported(
                        "A Cargo path is absent or escapes the private export.",
                    ));
                }
                validate_paths(root, base, v)?;
            }
        }
        Value::Array(a) => {
            for item in a {
                validate_paths(root, base, item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn inspect(root: &Path, pin: &str) -> Result<Recipe> {
    let ws = parse(root, "Cargo.toml")?;
    let bench = parse(root, BENCH)?;
    let etl = parse(root, "crates/etl/Cargo.toml")?;
    let dest = parse(root, "crates/etl-destinations/Cargo.toml")?;
    let toolchain = parse(root, "rust-toolchain.toml")?;
    if string(&toolchain, "toolchain.channel") != Some(pin)
        || string(&ws, "workspace.package.rust-version") != Some(pin)
        || root.join("rust-toolchain").try_exists()?
    {
        return Err(Error::new(
            Kind::IncompatibleToolchain,
            format!("The workspace and committed toolchain must request Rust {pin}."),
        ));
    }
    if string(&ws, "workspace.resolver") != Some("3")
        || string(&ws, "workspace.package.edition") != Some("2024")
        || string(&bench, "package.name") != Some(PACKAGE)
        || string(&etl, "package.name") != Some("etl")
        || string(&dest, "package.name") != Some("etl-destinations")
    {
        return Err(Error::unsupported(
            "Expected the edition 2024 ETL workspace, resolver 3 and etl-benchmarks package.",
        ));
    }
    if root.join(".cargo/config").try_exists()?
        || (root.join(".cargo/config.toml").try_exists()?
            && !parse(root, ".cargo/config.toml")?
                .as_table()
                .is_some_and(|t| t.keys().all(|k| k == "alias")))
    {
        return Err(Error::unsupported(
            "Only committed Cargo aliases are supported. Check for target, profile or compiler overrides.",
        ));
    }
    if root
        .join(".cargo")
        .symlink_metadata()
        .is_ok_and(|m| !m.is_dir())
    {
        return Err(Error::unsupported(
            "Expected a regular .cargo configuration directory.",
        ));
    }
    let release = at(&ws, "profile.release").and_then(Value::as_table);
    if release.is_none_or(|t| t.len() != 3)
        || string(&ws, "profile.release.lto") != Some("thin")
        || at(&ws, "profile.release.opt-level").and_then(Value::as_integer) != Some(3)
        || at(&ws, "profile.release.codegen-units").and_then(Value::as_integer) != Some(16)
    {
        return Err(Error::unsupported(
            "Expected release opt-level 3, thin LTO and 16 codegen units without overrides.",
        ));
    }
    if !contains(&bench, "features.ducklake", "etl-destinations/ducklake")
        || !contains(&dest, "features.ducklake", "dep:duckdb")
        || !["benchmarking", "test-utils", "tls-rustls-ring"]
            .iter()
            .all(|f| {
                contains(&bench, "dependencies.etl.features", f)
                    && at(&etl, &format!("features.{f}")).is_some()
            })
        || !["bundled", "appender-arrow", "json", "parquet"]
            .iter()
            .all(|f| contains(&dest, "dependencies.duckdb.features", f))
        || string(&ws, "workspace.dependencies.duckdb.version") != Some("=1.20001.0")
        || at(&dest, "dependencies.duckdb.workspace").and_then(Value::as_bool) != Some(true)
    {
        return Err(Error::unsupported(
            "Check ETL benchmark features, DuckLake forwarding and bundled DuckDB =1.20001.0.",
        ));
    }
    let config = read(root, "crates/etl-destinations/src/ducklake/config.rs")?;
    if !config.contains("DUCKDB_EXTENSION_VERSION: &str = \"2.0.1\"")
        || !crate::environment::EXTENSIONS
            .iter()
            .all(|(name, _)| config.contains(&format!("\"{name}.duckdb_extension\"")))
    {
        return Err(Error::unsupported(
            "DuckDB engine 2.0.1 and the local extension requirements disagree.",
        ));
    }
    for &(path, expected) in DRIVER_SOURCES {
        if Digest256::of(read(root, path)?.as_bytes()).hex() != expected {
            return Err(Error::unsupported(&format!(
                "Unrecognized driver or allocator source in {path}."
            )));
        }
    }
    if !read(root, "crates/etl-benchmarks/src/table_copy.rs")?
        .contains("TableStateType::FinishedCopy")
        || !read(root, "crates/etl-benchmarks/src/common.rs")?
            .contains("DuckLakeDestination::builder")
    {
        return Err(Error::unsupported(
            "Cannot identify FinishedCopy and DuckLake driver boundaries.",
        ));
    }
    validate_paths(root, root, &ws)?;
    let locked = locked(root)?;
    for &(name, version, checksum) in ALLOCATOR_CRATES {
        let mut entries = locked.iter().filter(|p| p.name == name);
        if !entries.next().is_some_and(|p| {
            p.version == version
                && p.source_sha256 == Some(Digest256::of(REGISTRY.as_bytes()))
                && p.checksum.as_ref().map(Digest256::hex) == Some(checksum)
        }) || entries.next().is_some()
        {
            return Err(Error::unsupported(
                "Expected the audited crates.io jemalloc packages in Cargo.lock.",
            ));
        }
    }
    for name in ["duckdb", "libduckdb-sys"] {
        if !locked.iter().any(|p| p.name == name && p.version == DUCKDB) {
            return Err(Error::unsupported(
                "Cargo.lock does not identify the required DuckDB engine and native bindings.",
            ));
        }
    }
    let mut patches = BTreeMap::new();
    if let Some(table) = ws.get("patch") {
        if table.as_table().is_none_or(|t| t.len() != 1) {
            return Err(Error::unsupported("Unsupported Cargo patch source."));
        }
        let entries = table
            .get("crates-io")
            .and_then(Value::as_table)
            .ok_or_else(|| Error::unsupported("Expected crates.io Git patches."))?;
        for (name, patch) in entries {
            let (Some(revision), Some(url)) = (string(patch, "rev"), string(patch, "git")) else {
                return Err(Error::unsupported(
                    "Workspace patches must use pinned Git sources.",
                ));
            };
            let origin = Digest256::of(format!("git+{url}?rev={revision}").as_bytes());
            if !locked.iter().any(|p| {
                p.name == *name
                    && p.git_revision.as_deref() == Some(revision)
                    && p.source_sha256.as_ref() == Some(&origin)
            }) {
                return Err(Error::unsupported(
                    "Workspace patch revision disagrees with Cargo.lock.",
                ));
            }
            patches.insert(name.clone(), revision.into());
        }
    }
    if at(&ws, "workspace.dependencies.sqlx").is_some()
        && (!patches.contains_key("sqlx-core") || !patches.contains_key("sqlx-postgres"))
    {
        return Err(Error::unsupported(
            "Missing locked SQLx core or PostgreSQL workspace patches.",
        ));
    }
    let map = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    Ok(Recipe {
        args: FLAGS.iter().map(|s| s.to_string()).collect(),
        release: map(&[
            ("opt-level", "3"),
            ("lto", "thin"),
            ("codegen-units", "16"),
            ("debug", "false"),
        ]),
        environment: map(&[
            (
                "CARGO_ENCODED_RUSTFLAGS",
                "--remap-path-prefix=<private-root>=/etl-lab",
            ),
            ("RUSTC", "verified absolute binary"),
            ("CARGO_BUILD_JOBS", "3"),
            ("CARGO_NET_OFFLINE", "true"),
            ("CC", "/usr/bin/cc"),
            ("CXX", "/usr/bin/c++"),
            ("PATH", "<private-root>/bin:/usr/bin:/bin"),
            ("LC_ALL", "C"),
        ]),
        allocator_source:
            "replicator_allocator! / tikv-jemallocator / Linux malloc_conf (2f8ea8a4)".into(),
        locked,
        patches,
    })
}

#[derive(Deserialize)]
struct Metadata {
    workspace_root: PathBuf,
    packages: Vec<Member>,
}
#[derive(Deserialize)]
struct Member {
    id: String,
    name: String,
    version: String,
    manifest_path: PathBuf,
    targets: Vec<Target>,
    dependencies: Vec<Dependency>,
    edition: String,
    rust_version: Option<String>,
}
#[derive(Deserialize)]
struct Dependency {
    name: String,
    rename: Option<String>,
    source: Option<String>,
    kind: Option<String>,
    target: Option<String>,
    optional: bool,
    uses_default_features: bool,
    features: BTreeSet<String>,
}

fn allocator_features(features: &BTreeSet<String>) -> bool {
    features.len() == ALLOCATOR_FEATURES.len()
        && ALLOCATOR_FEATURES.iter().all(|&f| features.contains(f))
}

// Cargo expands workspace inheritance and target selectors in metadata.
// Reject aliases and competing bindings for the macro's absolute crate path.
fn allocator_dependency(member: &Member) -> bool {
    let mut bindings = member
        .dependencies
        .iter()
        .filter(|d| d.rename.as_ref().unwrap_or(&d.name).replace('-', "_") == "tikv_jemallocator");
    bindings.next().is_some_and(|d| {
        d.name == "tikv-jemallocator"
            && d.rename.is_none()
            && d.source.as_deref() == Some(REGISTRY)
            && d.kind.is_none()
            && !d.optional
            && !d.uses_default_features
            && d.target.as_deref() == Some(r#"cfg(not(target_env = "msvc"))"#)
            && allocator_features(&d.features)
    }) && bindings.next().is_none()
}

#[derive(Deserialize)]
struct Target {
    name: String,
    kind: Vec<String>,
    src_path: PathBuf,
}

fn workspace(root: &Path, tools: &Tools<'_>, run: &Supervisor<'_>) -> Result<Metadata> {
    let raw = run.text(
        tools.cargo(root, run).args([
            "metadata",
            "--locked",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ]),
        Error::unsupported(
            "Cargo rejected the committed workspace metadata. Check workspace members and targets.",
        )
        .at("cargo"),
        8 * 1024 * 1024,
    )?;
    let error = || {
        Error::unsupported(
            "Expected the ETL workspace, audited allocator dependency, library and table_copy targets.",
        )
    };
    let info: Metadata = serde_json::from_str(&raw).map_err(|_| error())?;
    if info.workspace_root != root
        || !info.packages.iter().any(|p| {
            p.name == PACKAGE
                && p.manifest_path == root.join(BENCH)
                && allocator_dependency(p)
                && p.targets.iter().any(|t| {
                    t.name == "etl_benchmarks" && t.kind == ["lib"] && t.src_path == root.join(LIB)
                })
                && p.targets.iter().any(|t| {
                    t.name == "table_copy" && t.kind == ["bin"] && t.src_path == root.join(DRIVER)
                })
        })
    {
        return Err(error());
    }
    for p in &info.packages {
        let path = p.manifest_path.strip_prefix(root).map_err(|_| error())?;
        if matches!(p.name.as_str(), "etl" | "etl-destinations" | PACKAGE)
            && (p.edition != "2024" || p.rust_version.as_deref() != Some("1.95.0"))
        {
            return Err(error());
        }
        validate_paths(
            root,
            p.manifest_path.parent().ok_or_else(error)?,
            &parse(root, path.to_str().ok_or_else(error)?)?,
        )?;
    }
    Ok(info)
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Unit {
    lock_index: usize,
    target: String,
    kind: Vec<String>,
    features: BTreeSet<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Compilation {
    units: BTreeSet<Unit>,
}

impl Compilation {
    pub fn valid(&self, recipe: &Recipe) -> bool {
        if self
            .units
            .iter()
            .any(|u| u.lock_index >= recipe.locked.len())
        {
            return false;
        }
        let has = |name: &str, features: &[&str]| {
            self.units.iter().any(|u| {
                let p = &recipe.locked[u.lock_index];
                p.name == name
                    && recipe
                        .patches
                        .get(name)
                        .is_none_or(|rev| p.git_revision.as_ref() == Some(rev))
                    && (if name == PACKAGE {
                        u.target == "table_copy" && u.kind == ["bin"]
                    } else {
                        u.kind.iter().any(|k| matches!(k.as_str(), "lib" | "rlib"))
                    })
                    && (!matches!(name, "duckdb" | "libduckdb-sys") || p.version == DUCKDB)
                    && features.iter().all(|&f| u.features.contains(f))
            })
        };
        let library = |package: &str, target: &str, features: fn(&BTreeSet<String>) -> bool| {
            let mut libs = self
                .units
                .iter()
                .filter(|u| recipe.locked[u.lock_index].name == package && u.kind == ["lib"]);
            libs.next()
                .is_some_and(|u| u.target == target && features(&u.features))
                && libs.next().is_none()
        };
        has(PACKAGE, &["ducklake"])
            && library(PACKAGE, "etl_benchmarks", |f| f.contains("ducklake"))
            && library("tikv-jemallocator", "tikv_jemallocator", allocator_features)
            && library("tikv-jemalloc-sys", "tikv_jemalloc_sys", allocator_features)
            && has("etl-destinations", &["ducklake"])
            && has("etl", &["test-utils", "benchmarking", "tls-rustls-ring"])
            && has("duckdb", &["bundled", "json", "parquet", "appender-arrow"])
            && has("libduckdb-sys", &["bundled"])
            && recipe.patches.keys().all(|name| has(name, &[]))
    }
}

fn invalid() -> Error {
    Error::new(
        Kind::IncompatibleExecutable,
        "Expected Cargo release artifacts for table_copy, ETL, DuckLake, bundled DuckDB and jemalloc.",
    )
}

fn identify(id: &str, path: &Path, meta: &Metadata, recipe: &Recipe) -> Result<usize> {
    let package = meta
        .packages
        .iter()
        .find(|p| p.id == id && p.manifest_path == path);
    let (source, fragment) = id.rsplit_once('#').ok_or_else(invalid)?;
    let origin = Digest256::of(source.as_bytes());
    recipe
        .locked
        .iter()
        .position(|p| match package {
            Some(m) => p.source_sha256.is_none() && p.name == m.name && p.version == m.version,
            None => {
                p.source_sha256.as_ref() == Some(&origin)
                    && (fragment == format!("{}@{}", p.name, p.version)
                        || (fragment == p.version
                            && source
                                .split('?')
                                .next()
                                .is_some_and(|s| s.ends_with(&format!("/{}", p.name)))))
            }
        })
        .ok_or_else(invalid)
}

#[derive(Deserialize)]
struct Message {
    reason: String,
    success: Option<bool>,
    package_id: Option<String>,
    manifest_path: Option<PathBuf>,
    target: Option<Target>,
    profile: Option<Profile>,
    features: Option<BTreeSet<String>>,
    executable: Option<PathBuf>,
}
#[derive(Deserialize)]
struct Profile {
    opt_level: String,
    debug_assertions: bool,
    test: bool,
    overflow_checks: bool,
    debuginfo: Option<u32>,
}

fn evidence(
    reader: impl Read,
    meta: &Metadata,
    recipe: &Recipe,
    expected: &Path,
) -> Result<Compilation> {
    let mut output = Compilation {
        units: BTreeSet::new(),
    };
    let mut binary = false;
    let mut finished = false;
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader
            .by_ref()
            .take(2 * 1024 * 1024)
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        if finished || !line.ends_with(b"\n") {
            return Err(invalid());
        }
        let msg: Message = serde_json::from_slice(&line).map_err(|_| invalid())?;
        match msg.reason.as_str() {
            "build-finished" if msg.success == Some(true) => finished = true,
            "compiler-message" | "build-script-executed" => {}
            "compiler-artifact" => {
                let path = msg.manifest_path.ok_or_else(invalid)?;
                let index = identify(&msg.package_id.ok_or_else(invalid)?, &path, meta, recipe)?;
                let target = msg.target.ok_or_else(invalid)?;
                let profile = msg.profile.ok_or_else(invalid)?;
                let features = msg.features.ok_or_else(invalid)?;
                if recipe.locked[index].name == PACKAGE
                    && target.kind == ["lib"]
                    && (path != meta.workspace_root.join(BENCH)
                        || target.src_path != meta.workspace_root.join(LIB))
                {
                    return Err(invalid());
                }
                if target.kind == ["bin"] && msg.executable.is_none() {
                    return Err(invalid());
                }
                if let Some(executable) = msg.executable {
                    if binary
                        || !features.contains("ducklake")
                        || executable != expected
                        || path != meta.workspace_root.join(BENCH)
                        || target.src_path != meta.workspace_root.join(DRIVER)
                        || target.kind != ["bin"]
                        || target.name != "table_copy"
                        || profile.test
                        || profile.debug_assertions
                        || profile.overflow_checks
                        || profile.opt_level != "3"
                        || profile.debuginfo.unwrap_or(0) != 0
                    {
                        return Err(invalid());
                    }
                    binary = true;
                }
                output.units.insert(Unit {
                    lock_index: index,
                    target: target.name,
                    kind: target.kind,
                    features,
                });
            }
            _ => return Err(invalid()),
        }
    }
    if !finished || !binary || !output.valid(recipe) {
        return Err(invalid());
    }
    Ok(output)
}

pub(super) fn compile(
    root: &Path,
    tools: &Tools<'_>,
    recipe: &Recipe,
    run: &Supervisor<'_>,
    stage: &Path,
) -> Result<Compilation> {
    let meta = workspace(root, tools, run)?;
    tools::seed(run)?;
    let mut cmd = tools.cargo(root, run);
    cmd.args(FLAGS);
    let log = run.run(
        &mut cmd,
        Error::new(
            Kind::Compilation,
            "Locked release compilation failed. Check native prerequisites and committed source.",
        )
        .at("cargo"),
        128 * 1024 * 1024,
        run.deadline
            .saturating_duration_since(std::time::Instant::now()),
    )?;
    let exe = run.dir.join("target/release/table_copy");
    let compiled = evidence(log, &meta, recipe, &exe)?;
    if !probe::executable(&exe) || !exe.symlink_metadata()?.is_file() || exe.canonicalize()? != exe
    {
        return Err(invalid());
    }
    fs::copy(exe, stage.join("table_copy"))?;
    Ok(compiled)
}
