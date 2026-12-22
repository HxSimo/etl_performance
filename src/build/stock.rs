//! A launch capability can only come from revalidating the stock 1B build.
use super::*;
use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};

const AUDITED: &str = "2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f";

#[derive(Serialize)]
pub(crate) struct Stock {
    pub build: Prepared,
    pub lab_commit: String,
    pub lab_dirty: bool,
    #[serde(skip)]
    dir: PathBuf,
}

impl Stock {
    pub fn prepare(input: &Resolved, cancel: &AtomicBool, timeout: Duration) -> Result<Self> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(Error::cache)?;
        let plan = input.plan().experiment();
        if plan.mode != Mode::Stock || plan.pairing.is_some() {
            return Err(Error::manifest());
        }
        let cache = cache(input)?;
        let mut builds = prepare_inner(input, cancel, timeout, Some(AUDITED))?.builds;
        let build = builds.pop().ok_or_else(Error::manifest)?;
        if build.request.requested_ref_sha256 != plan.revision.unresolved_ref_sha256 {
            return Err(Error::manifest());
        }
        with_workspace(&cache, cancel, deadline, |run| {
            let git = |args: &[&str]| {
                run.text(
                    process::command("git", env!("CARGO_MANIFEST_DIR").as_ref())
                        .args(["-c", "core.fsmonitor=false"])
                        .args(args),
                    Error::new(Kind::Io, "Cannot identify Lab source."),
                    1024 * 1024,
                )
            };
            let lab_commit = git(&["rev-parse", "HEAD"])?.trim().to_owned();
            if lab_commit.len() != 40 || !lab_commit.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Error::manifest());
            }
            let lab_dirty =
                !git(&["status", "--porcelain", "--untracked-files=normal"])?.is_empty();
            let dir = cache.join(build.input_sha256.hex());
            let stock = Self {
                build,
                lab_commit,
                lab_dirty,
                dir,
            };
            let pinned = stock.pin()?;
            let exe = pinned.path();
            etl::verify_help(&exe, run)?;
            let help = run.text(
                process::command(&exe, run.dir).args(["help", "run"]),
                Error::new(
                    Kind::IncompatibleExecutable,
                    "Cannot inspect stock run options.",
                ),
                65536,
            )?;
            for flag in [
                "--host",
                "--port",
                "--database",
                "--username",
                "--password",
                "--pipeline-id",
                "--batch-max-fill-ms",
                "--memory-budget-ratio",
                "--destination-settle-ms",
            ] {
                if !help.lines().any(|line| {
                    let mut words = line.split_whitespace();
                    words.next() == Some(flag)
                        && words
                            .next()
                            .is_some_and(|s| s.starts_with('<') && s.ends_with('>'))
                }) {
                    return Err(Error::new(
                        Kind::IncompatibleExecutable,
                        "Unsupported connection or tuning options.",
                    ));
                }
            }
            Ok(stock)
        })
    }

    pub fn pin(&self) -> Result<Pinned> {
        let b = &self.build;
        let path = self.dir.join(MANIFEST);
        let m = path.symlink_metadata()?;
        if b.mode != Mode::Stock
            || b.commit != AUDITED
            || b.request.role != RevisionRole::Primary
            || !m.is_file()
            || m.nlink() != 1
            || m.len() > 16 * 1024 * 1024
        {
            return Err(Error::manifest());
        }
        let manifest: Manifest =
            serde_json::from_slice(&fs::read(path)?).map_err(|_| Error::manifest())?;
        let verified = verify(
            &self.dir,
            &manifest.record.inputs,
            &b.input_sha256,
            b.request.clone(),
            true,
        )?;
        if verified.manifest_sha256 != b.manifest_sha256
            || verified.artifact_sha256 != b.artifact_sha256
            || verified.executable_sha256 != b.executable_sha256
            || verified.mode != Mode::Stock
            || verified.commit != AUDITED
            || manifest.record.inputs.treatment.patch_sha256.is_some()
        {
            return Err(Error::manifest());
        }
        let file = File::options()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(self.dir.join(BIN))?;
        let pinned = Pinned(file);
        if pinned.0.metadata()?.nlink() != 1 || digest_file(&pinned.path())? != b.executable_sha256
        {
            return Err(Error::cache());
        }
        Ok(pinned)
    }
}

// Keep the checked inode open through exec, including across cache renames.
pub(crate) struct Pinned(File);
impl Pinned {
    pub fn path(&self) -> PathBuf {
        format!("/proc/self/fd/{}", self.0.as_raw_fd()).into()
    }
}
