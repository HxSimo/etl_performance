use super::{
    Error, Kind, Result,
    process::{Supervisor, command},
};
use crate::{Digest256, probe, revision::digest_file};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tool {
    executable_sha256: Digest256,
    version_sha256: Digest256,
    version: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Toolchain {
    pub release: String,
    host: String,
    target: String,
    binaries: BTreeMap<String, Tool>,
    bundled_linker_sha256: Option<Digest256>,
    rustc_commit: String,
    cargo_commit: String,
    llvm: String,
}

pub(super) struct Tools<'a> {
    pin: &'a str,
    rustc: PathBuf,
    cargo: PathBuf,
}

pub(super) fn cargo_home() -> Option<PathBuf> {
    env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|d| PathBuf::from(d).join(".cargo")))
        .filter(|p| p.is_absolute())
}

fn incompatible(pin: &str) -> Error {
    Error::new(
        Kind::IncompatibleToolchain,
        format!(
            "Select installed rustc and Cargo {pin} for the Linux host. Automatic installation and substitution are disabled."
        ),
    )
}

fn field(text: &str, prefix: &str) -> Option<String> {
    let s = text.lines().find_map(|l| l.strip_prefix(prefix))?;
    (s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)))
    .then(|| s.to_owned())
}

impl<'a> Tools<'a> {
    pub fn discover(pin: &'a str, run: &Supervisor<'_>) -> Result<Self> {
        let find = |name| {
            probe::rust_tool(name, pin).ok_or_else(|| {
                Error::new(
                    Kind::MissingTool,
                    format!("Provide installed {name} {pin} on PATH or in rustup."),
                )
                .at(name)
            })
        };
        for dir in ["home", "cargo", "tmp", "extensions", "target", "bin"] {
            fs::create_dir(run.dir.join(dir))?;
        }
        let rustc = find("rustc")?;
        let cargo = find("cargo")?;
        std::os::unix::fs::symlink(&rustc, run.dir.join("bin/rustc"))?;
        std::os::unix::fs::symlink(&cargo, run.dir.join("bin/cargo"))?;
        Ok(Self { pin, rustc, cargo })
    }

    pub fn identity(&self, run: &Supervisor<'_>) -> Result<Toolchain> {
        let mut binaries = BTreeMap::new();
        let mut commits = BTreeMap::new();
        let mut llvm = String::new();
        let host = format!(
            "{}-unknown-linux-{}",
            env::consts::ARCH,
            if cfg!(target_env = "musl") {
                "musl"
            } else {
                "gnu"
            }
        );
        for (name, path) in [
            ("rustc", self.rustc.as_path()),
            ("cargo", &self.cargo),
            ("cc", Path::new("/usr/bin/cc")),
            ("c++", Path::new("/usr/bin/c++")),
            ("ld", Path::new("/usr/bin/ld")),
            ("ar", Path::new("/usr/bin/ar")),
            ("make", Path::new("/usr/bin/make")),
        ] {
            let rust = matches!(name, "rustc" | "cargo");
            let info = run.text(
                command(path, run.dir).arg(if rust { "-vV" } else { "--version" }),
                Error::new(Kind::MissingTool, format!("Cannot verify {name}.")).at(name),
                16384,
            )?;
            let version = if rust {
                let err = || incompatible(self.pin);
                if !info.starts_with(&format!("{name} {} ", self.pin))
                    || field(&info, "release: ").as_deref() != Some(self.pin)
                    || field(&info, "host: ").as_ref() != Some(&host)
                {
                    let mut issue = err().at(name);
                    if let Some(version) = field(&info, "release: ")
                        .filter(|s| s.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
                    {
                        issue.message = format!("Found {name} {version}. {}", issue.message);
                    }
                    return Err(issue);
                }
                let commit = field(&info, "commit-hash: ")
                    .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                    .ok_or_else(err)?;
                commits.insert(name, commit);
                if name == "rustc" {
                    llvm = field(&info, "LLVM version: ").ok_or_else(err)?;
                }
                self.pin.to_owned()
            } else {
                info.lines()
                    .next()
                    .and_then(|s| {
                        s.split_ascii_whitespace().rev().find(|t| {
                            t.len() < 32
                                && t.contains('.')
                                && t.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                        })
                    })
                    .ok_or_else(|| {
                        Error::new(
                            Kind::MissingTool,
                            format!("Cannot identify native tool {name}."),
                        )
                    })?
                    .into()
            };
            binaries.insert(
                name.into(),
                Tool {
                    version,
                    executable_sha256: digest_file(path)?,
                    version_sha256: Digest256::of(info.as_bytes()),
                },
            );
        }
        let sysroot = run.text(
            command(&self.rustc, run.dir).args(["--print", "sysroot"]),
            incompatible(self.pin).at("rustc"),
            4096,
        )?;
        let linker = Path::new(sysroot.trim())
            .join("lib/rustlib")
            .join(&host)
            .join("bin/rust-lld");
        let bundled_linker_sha256 = if linker.is_absolute() && linker.is_file() {
            Some(digest_file(&linker)?)
        } else {
            None
        };
        Ok(Toolchain {
            bundled_linker_sha256,
            release: self.pin.into(),
            target: host.clone(),
            host,
            binaries,
            llvm,
            rustc_commit: commits
                .remove("rustc")
                .ok_or_else(|| incompatible(self.pin))?,
            cargo_commit: commits
                .remove("cargo")
                .ok_or_else(|| incompatible(self.pin))?,
        })
    }

    pub fn cargo(&self, root: &Path, run: &Supervisor<'_>) -> Command {
        let mut cmd = command(&self.cargo, root);
        cmd.env("HOME", run.dir.join("home"))
            .env("PATH", format!("{}/bin:/usr/bin:/bin", run.dir.display()))
            .env("CARGO_HOME", run.dir.join("cargo"))
            .env("TMPDIR", run.dir.join("tmp"))
            .env("CARGO_TARGET_DIR", run.dir.join("target"))
            .env("ETL_DUCKDB_EXTENSION_ROOT", run.dir.join("extensions"))
            .env("GIT_CEILING_DIRECTORIES", run.dir)
            .env("RUSTC", &self.rustc)
            .env("CC", "/usr/bin/cc")
            .env("CXX", "/usr/bin/c++")
            .env("CARGO_BUILD_JOBS", "3")
            .env(
                "CARGO_ENCODED_RUSTFLAGS",
                format!("--remap-path-prefix={}=/etl-lab", run.dir.display()),
            );
        cmd
    }
}

// Seed only packed registry crates, indexes and Git object databases. Never
// share mutable source checkouts, locks, credentials or user Cargo config.
pub(super) fn seed(run: &Supervisor<'_>) -> Result<()> {
    fn copy(from: &Path, to: &Path, run: &Supervisor<'_>) -> Result<()> {
        run.check()?;
        let meta = from.symlink_metadata()?;
        if meta.is_dir() {
            fs::create_dir_all(to)?;
            for e in fs::read_dir(from)? {
                let e = e?;
                // Repo-local user configuration and hooks do not belong to
                // the locked source. Do not copy credential-bearing reflogs.
                if (to.starts_with(run.dir.join("cargo/git/db")) || from.ends_with(".git"))
                    && matches!(
                        e.file_name().to_str(),
                        Some(
                            "config"
                                | "hooks"
                                | "logs"
                                | "FETCH_HEAD"
                                | "alternates"
                                | "http-alternates"
                        )
                    )
                {
                    continue;
                }
                copy(&e.path(), &to.join(e.file_name()), run)?;
            }
        } else if meta.is_file() {
            fs::copy(from, to)?;
        } else {
            return Err(Error::new(
                Kind::MissingDependency,
                "Use a local Cargo cache without links or special files.",
            ));
        }
        Ok(())
    }
    if let Some(home) = cargo_home() {
        for dir in ["registry/index", "registry/cache", "git/db"] {
            let path = home.join(dir);
            if path.try_exists()? {
                if run.dir.starts_with(path.canonicalize()?) {
                    return Err(Error::cache());
                }
                copy(&path, &run.dir.join("cargo").join(dir), run)?;
            }
        }
    }
    Ok(())
}
