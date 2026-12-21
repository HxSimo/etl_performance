//! Resolve names once. After resolution every Git operation uses an object ID.
use crate::{
    Digest256,
    build::{
        Error, Kind, Result,
        process::{Supervisor, command},
    },
    config::Resolved,
    outcome::RevisionRole,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Seek, Write},
    os::unix::fs::PermissionsExt,
    path::{Component, Path},
    process::Command,
    time::Duration,
};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub role: RevisionRole,
    pub requested_ref_sha256: Digest256,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub commit: String,
    pub tree: String,
    pub materialized_sha256: Digest256,
    pub blobs: BTreeMap<String, String>,
    pub manifest_sha256: Digest256,
    pub lock_sha256: Digest256,
    pub configuration: BTreeMap<String, Digest256>,
}

#[derive(Clone)]
pub(crate) struct Revision {
    pub request: Request,
    pub commit: String,
    tree: String,
}

fn git(path: &Path) -> Command {
    let mut cmd = command("git", path);
    if let Some(parent) = path.parent() {
        cmd.env("GIT_CEILING_DIRECTORIES", parent);
    }
    cmd.args([
        "-c",
        "core.warnAmbiguousRefs=true",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "tar.umask=0022",
    ]);
    cmd
}

fn valid_id(id: &str) -> bool {
    id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn missing_object() -> Error {
    Error::new(
        Kind::MissingObject,
        "Cannot read a required commit, tree or blob. Verify local object completeness.",
    )
    .at("git")
}

pub(crate) fn resolve(input: &Resolved, run: &Supervisor<'_>) -> Result<Vec<Revision>> {
    let path = input.checkout();
    let query = |args: &[&str], error: Error| {
        run.text(git(path).args(args), error.at("git"), 4096)
            .map(|s| s.trim().to_owned())
    };
    if query(&["rev-parse", "--show-object-format"], missing_object())? != "sha1" {
        return Err(Error::unsupported(
            "Select a SHA-1 Git repository. Other object formats are unsupported.",
        ));
    }
    let (primary, candidate) = input.local_refs();
    let mut result: Vec<Revision> = Vec::new();
    for (role, name) in [
        (RevisionRole::Primary, Some(primary)),
        (RevisionRole::Candidate, candidate),
    ] {
        let Some(name) = name else { continue };
        if role == RevisionRole::Candidate && name == primary {
            let mut same = result[0].clone();
            same.request.role = role;
            result.push(same);
            continue;
        }
        let resolve_one = || {
            if matches!(
                name,
                "FETCH_HEAD"
                    | "MERGE_HEAD"
                    | "ORIG_HEAD"
                    | "CHERRY_PICK_HEAD"
                    | "REBASE_HEAD"
                    | "BISECT_HEAD"
                    | "AUTO_MERGE"
            ) {
                return Err(Error::unsupported(
                    "Select HEAD, a local ref or an object name instead of a Git pseudo-ref.",
                ));
            }
            let oid = query(
                &["rev-parse", "--verify", "--end-of-options", name],
                Error::new(
                    Kind::MissingRevision,
                    "Cannot resolve the requested local ref.",
                ),
            )?;
            if !valid_id(&oid) {
                return Err(missing_object());
            }
            let kind = query(&["cat-file", "-t", &oid], missing_object())?;
            if !matches!(kind.as_str(), "commit" | "tag") {
                return Err(Error::new(
                    Kind::NotCommit,
                    "The requested object is not a commit.",
                ));
            }
            let commit = query(
                &["rev-parse", "--verify", &format!("{oid}^{{commit}}")],
                Error::new(
                    Kind::NotCommit,
                    "Tag does not resolve to an available commit.",
                ),
            )?;
            let tree = query(
                &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
                missing_object(),
            )?;
            if !valid_id(&commit) || !valid_id(&tree) {
                return Err(missing_object());
            }
            Ok(Revision {
                request: Request {
                    role,
                    requested_ref_sha256: Digest256::of(name.as_bytes()),
                },
                commit,
                tree,
            })
        };
        result.push(resolve_one().map_err(|mut e| {
            e.role = Some(role);
            e
        })?);
    }
    Ok(result)
}

fn export_error() -> Error {
    Error::new(
        Kind::Materialization,
        "Export differs from committed blobs or modes. Check archive attributes, symlinks and generated inputs.",
    )
}

pub(crate) fn digest_file(path: &Path) -> Result<Digest256> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    io::copy(&mut f, &mut h)?;
    Ok(Digest256(format!("{:x}", h.finalize())))
}

// Only ordinary files and intra-directory links to ordinary files are supported.
// In particular an exported link cannot reach a developer file outside the tree.
pub(crate) fn inventory(root: &Path) -> Result<BTreeMap<String, (u32, Digest256)>> {
    fn visit(
        root: &Path,
        dir: &Path,
        files: &mut BTreeMap<String, (u32, Digest256)>,
    ) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                visit(root, &path, files)?;
                continue;
            }
            let key = path
                .strip_prefix(root)
                .map_err(|_| export_error())?
                .to_str()
                .ok_or_else(export_error)?;
            let info = if kind.is_symlink() {
                let target = fs::read_link(&path)?;
                if target.components().count() != 1
                    || !matches!(target.components().next(), Some(Component::Normal(_)))
                    || !dir
                        .join(&target)
                        .symlink_metadata()
                        .is_ok_and(|m| m.is_file())
                {
                    return Err(export_error());
                }
                (
                    0o120000,
                    Digest256::of(target.as_os_str().as_encoded_bytes()),
                )
            } else if kind.is_file() {
                let exec = entry.metadata()?.permissions().mode() & 0o111 != 0;
                (if exec { 0o100755 } else { 0o100644 }, digest_file(&path)?)
            } else {
                return Err(export_error());
            };
            files.insert(key.to_owned(), info);
        }
        Ok(())
    }
    let mut files = BTreeMap::new();
    visit(root, root, &mut files)?;
    Ok(files)
}

pub(crate) fn snapshot(root: &Path) -> Result<Digest256> {
    crate::build::hash(&inventory(root)?)
}

impl Revision {
    pub fn export(&self, repo: &Path, root: &Path, run: &Supervisor<'_>) -> Result<Source> {
        let listing = run.text(
            git(repo).args(["ls-tree", "-rz", &self.tree]),
            missing_object(),
            8 * 1024 * 1024,
        )?;
        let mut entries = BTreeMap::new();
        for row in listing.split_terminator('\0') {
            let (header, name) = row.split_once('\t').ok_or_else(export_error)?;
            let mut fields = header.split_whitespace();
            let mode = u32::from_str_radix(fields.next().ok_or_else(export_error)?, 8)
                .map_err(|_| export_error())?;
            if fields.next() != Some("blob") || !matches!(mode, 0o100644 | 0o100755 | 0o120000) {
                return Err(Error::unsupported(
                    "Gitlinks and submodule inputs are unsupported.",
                ));
            }
            let id = fields
                .next()
                .filter(|s| valid_id(s))
                .ok_or_else(export_error)?;
            if name.contains(['\n', '\r', '"'])
                || Path::new(name)
                    .components()
                    .any(|c| !matches!(c,Component::Normal(p) if p != ".git"))
            {
                return Err(export_error());
            }
            entries.insert(name, (mode, id));
        }
        fs::create_dir(root)?;
        let archive = run.run(
            git(repo).args(["archive", "--format=tar", &self.commit]),
            missing_object(),
            512 * 1024 * 1024,
            Duration::from_secs(120),
        )?;
        run.text(
            command("tar", root)
                .args([
                    "--extract",
                    "--no-same-owner",
                    "--no-same-permissions",
                    "--file=-",
                ])
                .stdin(archive),
            export_error().at("tar"),
            4096,
        )?;
        let materialized = inventory(root)?;
        if entries.len() != materialized.len() {
            return Err(export_error());
        }
        // git archive can silently omit or rewrite bytes. Hash the extracted
        // regular files in one batch without filters or writes to any object DB.
        let mut names = tempfile::tempfile_in(run.dir)?;
        let mut expected = String::new();
        let mut blobs = BTreeMap::new();
        let mut configuration = BTreeMap::new();
        for (&name, &(mode, id)) in &entries {
            let (actual, digest) = materialized.get(name).ok_or_else(export_error)?;
            if *actual != mode {
                return Err(export_error());
            }
            if mode == 0o120000 {
                let link = fs::read_link(root.join(name))?;
                let mut bytes = tempfile::tempfile_in(run.dir)?;
                bytes.write_all(link.as_os_str().as_encoded_bytes())?;
                bytes.rewind()?;
                if run
                    .text(
                        git(root).args(["hash-object", "--stdin"]).stdin(bytes),
                        export_error(),
                        128,
                    )?
                    .trim()
                    != id
                {
                    return Err(export_error());
                }
            } else {
                writeln!(names, "{name}")?;
                expected.push_str(id);
                expected.push('\n');
            }
            if name.ends_with("Cargo.toml")
                || name.ends_with("build.rs")
                || matches!(
                    name,
                    "Cargo.lock" | "rust-toolchain.toml" | ".cargo/config.toml" | ".cargo/config"
                )
            {
                configuration.insert(name.to_owned(), digest.clone());
            }
            if configuration.contains_key(name)
                || name.starts_with("crates/") && name.ends_with(".rs")
            {
                blobs.insert(name.to_owned(), id.to_owned());
            }
        }
        names.rewind()?;
        if run.text(
            git(root)
                .args(["hash-object", "--no-filters", "--stdin-paths"])
                .stdin(names),
            export_error().at("git"),
            8 * 1024 * 1024,
        )? != expected
        {
            return Err(export_error());
        }
        let required = |name: &str| {
            configuration
                .get(name)
                .cloned()
                .ok_or_else(|| Error::missing(name))
        };
        Ok(Source {
            commit: self.commit.clone(),
            tree: self.tree.clone(),
            materialized_sha256: crate::build::hash(&materialized)?,
            blobs,
            manifest_sha256: required("Cargo.toml")?,
            lock_sha256: required("Cargo.lock")?,
            configuration,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::atomic::AtomicBool, time::Instant};

    #[test]
    fn interrupted_export_has_no_source_identity_or_published_output() {
        let dir = tempfile::tempdir().unwrap();
        let run = Supervisor {
            dir: dir.path(),
            cancel: &AtomicBool::new(true),
            deadline: Instant::now() + Duration::from_secs(30),
        };
        let rev = Revision {
            request: Request {
                role: RevisionRole::Primary,
                requested_ref_sha256: Digest256::of(b"HEAD"),
            },
            commit: "a".repeat(40),
            tree: "b".repeat(40),
        };
        let dest = dir.path().join("export");
        assert_eq!(
            rev.export(dir.path(), &dest, &run).unwrap_err().kind,
            Kind::Interrupted
        );
        assert!(!dest.exists());
    }
}
