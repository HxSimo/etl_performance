//! Offline preparation only. A trusted local revision can run arbitrary Cargo
//! build scripts. The private export and environment are not a security sandbox.
mod cargo;
mod diagnostic;
pub(crate) mod process;
pub(crate) mod stock;
mod tools;

use crate::{
    Digest256, V1,
    config::Resolved,
    etl::{self, Compatibility, Extensions},
    local,
    outcome::RevisionRole,
    plan::{Mode, Settings},
    revision::{self, Request, Source, digest_file},
};
use cargo::{Compilation, Recipe};
use diagnostic::Treatment;
use process::Supervisor;
use rustix::fs::{CWD, RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};
use tools::Toolchain;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Io,
    MissingTool,
    MissingRevision,
    AmbiguousRevision,
    NotCommit,
    MissingObject,
    MissingSource,
    Materialization,
    UnsupportedRevision,
    IncompatibleToolchain,
    MissingDependency,
    Compilation,
    Timeout,
    Interrupted,
    ExcessiveOutput,
    IncompatibleExecutable,
    InvalidManifest,
    InvalidCache,
    UnsupportedDiagnostic,
    Cleanup,
}

#[derive(Clone, Debug, Serialize)]
pub struct Error {
    pub kind: Kind,
    pub field: &'static str,
    pub message: String,
    pub role: Option<RevisionRole>,
    pub exit_code: Option<i32>,
    pub cleanup_failed: bool,
    pub build_log: Option<String>,
}

pub(crate) type Result<T> = std::result::Result<T, Error>;
impl Error {
    pub(crate) fn new(kind: Kind, message: impl Into<String>) -> Self {
        Self {
            kind,
            field: "build",
            message: message.into(),
            role: None,
            exit_code: None,
            cleanup_failed: false,
            build_log: None,
        }
    }
    pub(crate) fn at(mut self, field: &'static str) -> Self {
        self.field = field;
        self
    }
    pub(crate) fn unsupported(reason: &str) -> Self {
        Self::new(Kind::UnsupportedRevision, reason)
    }
    pub(crate) fn missing(name: &str) -> Self {
        Self::new(
            Kind::MissingSource,
            format!("Required committed file missing or unreadable: {name}."),
        )
    }
    fn cleanup() -> Self {
        let mut error = Self::new(
            Kind::Cleanup,
            "Could not confirm cleanup of owned build resources.",
        );
        error.cleanup_failed = true;
        error
    }
    fn cache() -> Self {
        Self::new(
            Kind::InvalidCache,
            "Invalid or incomplete private cache entry. Inspect the cache or choose a new output parent.",
        )
    }
    fn manifest() -> Self {
        Self::new(
            Kind::InvalidManifest,
            "Build manifest failed schema, integrity or compatibility checks.",
        )
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::new(
            Kind::Io,
            format!(
                "Build filesystem operation failed ({:?}). Check access and free space.",
                error.kind()
            ),
        )
    }
}

pub(crate) fn hash(value: &impl Serialize) -> Result<Digest256> {
    serde_json::to_vec(value)
        .map(|b| Digest256::of(&b))
        .map_err(|_| Error::manifest())
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    verification_policy: u32,
    schema_version: V1,
    source: Source,
    toolchain: Toolchain,
    recipe: Recipe,
    treatment: Treatment,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    input_sha256: Digest256,
    executable: String,
    executable_sha256: Digest256,
    size_bytes: u64,
    compilation: Compilation,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema_version: V1,
    built_for: Request,
    settings: Settings,
    extensions_at_build: Extensions,
    inputs: Inputs,
    artifact: Artifact,
    artifact_sha256: Digest256,
    compatibility: Compatibility,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    record: Record,
    manifest_sha256: Digest256,
}

#[derive(Serialize)]
pub struct Prepared {
    pub request: Request,
    pub commit: String,
    pub tree: String,
    pub mode: Mode,
    pub rust: String,
    pub reused: bool,
    pub input_sha256: Digest256,
    pub artifact_sha256: Digest256,
    pub manifest_sha256: Digest256,
    pub executable_sha256: Digest256,
    pub manifest: String,
    pub build_log: Option<String>,
    pub compatibility: Compatibility,
}

#[derive(Serialize)]
pub struct Report<'a> {
    schema_version: V1,
    plan_sha256: &'a Digest256,
    settings: &'a Settings,
    extensions: Extensions,
    pub builds: Vec<Prepared>,
}

const BIN: &str = "table_copy";
const MANIFEST: &str = "manifest.json";
const CACHE: &str = ".etl-performance-builds";
const MARKER: &[u8] = b"etl-performance private build cache v1\n";

fn publish(from: &Path, to: &Path) -> Result<()> {
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(io::Error::from)?;
    File::open(to.parent().ok_or_else(Error::cache)?)?.sync_all()?;
    Ok(())
}

fn private_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| {
        m.is_dir() && m.uid() == rustix::process::geteuid().as_raw() && m.mode() & 0o077 == 0
    })
}

fn cache(input: &Resolved) -> Result<PathBuf> {
    let parent = local::check_paths(input).map_err(|_| Error::cache())?;
    if !input
        .checkout()
        .join(".git")
        .symlink_metadata()
        .is_ok_and(|m| m.is_dir())
    {
        return Err(Error::unsupported(
            "Use the root of a local Git checkout with its own .git directory.",
        ));
    }
    if parent.ancestors().any(|path| path.ends_with(CACHE))
        || parent
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .any(|b| matches!(*b, b':' | 0x1f))
    {
        return Err(Error::cache());
    }
    let root = parent.join(CACHE);
    for other in [
        Some(input.output()),
        Some(input.checkout()),
        input.extensions.as_deref(),
        input.bindir.as_deref(),
        tools::cargo_home().as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if root.starts_with(other) || other.starts_with(&root) {
            return Err(Error::cache());
        }
    }
    if root.symlink_metadata().is_ok() && !private_dir(&root) {
        return Err(Error::cache());
    }
    // Cargo walks to filesystem root even with an explicit CARGO_HOME.
    for dir in root.ancestors() {
        for name in [".cargo/config.toml", ".cargo/config"] {
            if dir.join(name).try_exists()? {
                return Err(Error::unsupported(
                    "Choose a build parent without ancestor Cargo configuration.",
                ));
            }
        }
    }
    if !root.try_exists()? {
        let new = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&parent)?;
        fs::write(new.path().join("owner"), MARKER)?;
        if let Err(e) = publish(new.path(), &root)
            && !root.try_exists()?
        {
            return Err(e);
        }
    }
    if !private_dir(&root)
        || !root
            .join("owner")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() == MARKER.len() as u64)
        || fs::read(root.join("owner"))? != MARKER
    {
        return Err(Error::cache());
    }
    Ok(root)
}

fn binary(path: &Path) -> Result<(Digest256, u64)> {
    let m = path.symlink_metadata().map_err(|_| Error::cache())?;
    if !m.is_file() || m.len() == 0 || m.mode() & 0o100 == 0 {
        return Err(Error::cache());
    }
    Ok((digest_file(path)?, m.len()))
}

fn verify(
    dir: &Path,
    inputs: &Inputs,
    key: &Digest256,
    request: Request,
    reused: bool,
) -> Result<Prepared> {
    let file = dir.join(MANIFEST);
    if !private_dir(dir)
        || !file
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 16 * 1024 * 1024)
    {
        return Err(Error::cache());
    }
    let bytes = fs::read(file)?;
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| Error::manifest())?;
    let record = &manifest.record;
    let artifact = &record.artifact;
    if serde_json::to_vec(&manifest).map_err(|_| Error::manifest())? != bytes
        || &record.inputs != inputs
        || record.settings != Settings::reference()
        || !record.extensions_at_build.valid()
        || &artifact.input_sha256 != key
        || hash(inputs)? != *key
        || artifact.executable != BIN
        || hash(artifact)? != record.artifact_sha256
        || hash(record)? != manifest.manifest_sha256
        || record.compatibility != etl::compatibility(&inputs.source, inputs.treatment.mode)
        || !artifact.compilation.valid(&inputs.recipe)
    {
        return Err(Error::manifest());
    }
    let (digest, size) = binary(&dir.join(BIN))?;
    if digest != artifact.executable_sha256 || size != artifact.size_bytes {
        return Err(Error::cache());
    }
    if let Some(sha) = &inputs.treatment.patch_sha256
        && !dir
            .join("diagnostic.patch")
            .symlink_metadata()
            .is_ok_and(|m| {
                m.is_file() && digest_file(&dir.join("diagnostic.patch")).as_ref().ok() == Some(sha)
            })
    {
        return Err(Error::cache());
    }
    Ok(Prepared {
        request,
        commit: inputs.source.commit.clone(),
        tree: inputs.source.tree.clone(),
        mode: inputs.treatment.mode,
        rust: inputs.toolchain.release.clone(),
        reused,
        input_sha256: key.clone(),
        artifact_sha256: record.artifact_sha256.clone(),
        manifest_sha256: manifest.manifest_sha256,
        executable_sha256: digest,
        build_log: None,
        manifest: format!("{CACHE}/{}/{MANIFEST}", key.hex()),
        compatibility: manifest.record.compatibility,
    })
}

fn prepare_one(
    input: &Resolved,
    rev: revision::Revision,
    cache: &Path,
    run: &Supervisor<'_>,
) -> Result<Prepared> {
    let stock = run.dir.join("stock");
    let source = rev.export(input.checkout(), &stock, run)?;
    let settings = &input.plan().experiment().settings;
    let recipe = cargo::inspect(&stock, settings.toolchain())?;
    let mode = input.plan().experiment().mode;
    let (root, treatment) = diagnostic::prepare(mode, &source, &stock, run)?;
    let tools = tools::Tools::discover(settings.toolchain(), run)?;
    let inputs = Inputs {
        verification_policy: 2,
        schema_version: V1,
        source,
        recipe,
        toolchain: tools.identity(run)?,
        treatment,
    };
    let key = hash(&inputs)?;
    let dest = cache.join(key.hex());
    run.check()?;
    if dest.symlink_metadata().is_ok() {
        let prepared = verify(&dest, &inputs, &key, rev.request, true)?;
        run.check()?;
        return Ok(prepared);
    }
    let stage = run.dir.join("publish");
    fs::create_dir(&stage)?;
    fs::set_permissions(&stage, fs::Permissions::from_mode(0o700))?;
    let compilation = cargo::compile(&root, &tools, &inputs.recipe, run, &stage)?;
    let executable = stage.join(BIN);
    let (executable_sha256, size_bytes) = binary(&executable)?;
    etl::verify_help(&executable, run)?;
    if tools.identity(run)? != inputs.toolchain {
        return Err(Error::new(
            Kind::IncompatibleToolchain,
            "Toolchain changed during compilation.",
        ));
    }
    if revision::snapshot(&root)? != inputs.treatment.build_source_sha256
        || (mode == Mode::Diagnostic
            && revision::snapshot(&stock)? != inputs.source.materialized_sha256)
    {
        return Err(Error::new(
            Kind::Materialization,
            "Source or Cargo.lock changed during compilation.",
        ));
    }
    if mode == Mode::Diagnostic {
        fs::write(stage.join("diagnostic.patch"), diagnostic::PATCH)?;
    }
    let artifact = Artifact {
        input_sha256: key.clone(),
        executable: BIN.into(),
        executable_sha256,
        size_bytes,
        compilation,
    };
    let record = Record {
        schema_version: V1,
        built_for: rev.request.clone(),
        settings: settings.clone(),
        extensions_at_build: etl::extensions(input.extensions.as_deref()),
        compatibility: etl::compatibility(&inputs.source, mode),
        inputs,
        artifact_sha256: hash(&artifact)?,
        artifact,
    };
    let manifest = Manifest {
        manifest_sha256: hash(&record)?,
        record,
    };
    let mut file = File::create_new(stage.join(MANIFEST))?;
    file.write_all(&serde_json::to_vec(&manifest).map_err(|_| Error::manifest())?)?;
    file.sync_all()?;
    File::open(executable)?.sync_all()?;
    File::open(&stage)?.sync_all()?;
    let prepared = verify(&stage, &manifest.record.inputs, &key, rev.request, false)?;
    run.check()?;
    publish(&stage, &dest)?;
    Ok(prepared)
}

fn with_workspace<T>(
    cache: &Path,
    cancel: &AtomicBool,
    deadline: Instant,
    f: impl FnOnce(&Supervisor<'_>) -> Result<T>,
) -> Result<T> {
    let dir = tempfile::Builder::new()
        .prefix(".staging-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(cache)?;
    let result = f(&Supervisor {
        dir: dir.path(),
        cancel,
        deadline,
    });
    match (result, dir.close()) {
        (Ok(v), Ok(())) => Ok(v),
        (Ok(_), Err(_)) => Err(Error::cleanup()),
        (Err(mut e), closed) => {
            e.cleanup_failed |= closed.is_err();
            Err(e)
        }
    }
}

pub fn prepare<'a>(
    input: &'a Resolved,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<Report<'a>> {
    prepare_inner(input, cancel, timeout, None)
}

fn prepare_inner<'a>(
    input: &'a Resolved,
    cancel: &AtomicBool,
    timeout: Duration,
    required: Option<&str>,
) -> Result<Report<'a>> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| Error::new(Kind::Timeout, "Invalid build deadline."))?;
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(Error::new(
            Kind::Interrupted,
            "Build preparation cancelled.",
        ));
    }
    let cache = cache(input)?;
    let revisions = with_workspace(&cache, cancel, deadline, |run| {
        revision::resolve(input, run)
    })?;
    if let Some(commit) = required
        && !matches!(revisions.as_slice(), [rev] if rev.commit == commit && rev.request.role == RevisionRole::Primary)
    {
        return Err(Error::unsupported(
            "Unsupported stock table_copy report contract.",
        ));
    }
    // Serialize local publishers, including two independent A/A preparations.
    let lock = File::open(&cache)?;
    loop {
        Supervisor {
            dir: &cache,
            cancel,
            deadline,
        }
        .check()?;
        match lock.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(50)),
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    let mut builds = Vec::new();
    for rev in revisions {
        let role = rev.request.role;
        let result = with_workspace(&cache, cancel, deadline, |run| {
            let mut result = prepare_one(input, rev, &cache, run);
            let name = run.log_name();
            if cache.join(&name).is_file() {
                let log = Some(format!("{CACHE}/{name}"));
                match &mut result {
                    Ok(prepared) => prepared.build_log = log,
                    Err(error) => error.build_log = log,
                }
            }
            result
        });
        builds.push(result.map_err(|mut e| {
            e.role = Some(role);
            e
        })?);
    }
    Supervisor {
        dir: &cache,
        cancel,
        deadline,
    }
    .check()?;
    Ok(Report {
        schema_version: V1,
        plan_sha256: input.plan().digest(),
        settings: &input.plan().experiment().settings,
        extensions: etl::extensions(input.extensions.as_deref()),
        builds,
    })
}
