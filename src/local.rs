//! Read-only filesystem checks for local configuration and preflight.
use crate::config::{Config, ErrorKind, Issue, Overrides, Resolved};
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf},
};

pub(crate) fn read_text(path: &Path) -> io::Result<String> {
    read_bounded(path, 1024 * 1024)
}

pub(crate) fn read_bounded(path: &Path, limit: u64) -> io::Result<String> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(text)
}

pub fn load(path: &Path, overrides: Overrides) -> Result<Resolved, Issue> {
    if ["PGSERVICE", "PGSERVICEFILE"]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
    {
        return Err(Issue::invalid(
            "environment",
            "Unset PGSERVICE and PGSERVICEFILE for isolated experiments.",
        ));
    }
    load_isolated(path, overrides)
}

/// Cluster helpers clear their entire environment before execution, including
/// libpq service selectors. The observational commands retain the v1 check.
pub fn load_isolated(path: &Path, overrides: Overrides) -> Result<Resolved, Issue> {
    let input = resolve_file(path, overrides)?;
    check_paths(&input)?;
    Ok(input)
}

/// Recovery only needs an unambiguous output path. Never inspect its contents.
pub fn load_recovery(path: &Path, overrides: Overrides) -> Result<Resolved, Issue> {
    let input = resolve_file(path, overrides)?;
    recovery_parent(&input)?;
    Ok(input)
}

/// Read and validate plan inputs without checking resource availability.
pub fn resolve_file(path: &Path, overrides: Overrides) -> Result<Resolved, Issue> {
    let bad = |_| {
        Issue::new(
            ErrorKind::Io,
            "config",
            "Supply a readable UTF-8 TOML file up to 1 MiB.",
        )
    };
    let path = path.canonicalize().map_err(bad)?;
    let source = read_text(&path).map_err(bad)?;
    let base = path
        .parent()
        .ok_or(Issue::invalid("config", "Expected a TOML file."))?;
    Config::parse(&source)?.resolve(base, overrides)
}

/// Missing inputs are capabilities. Existing aliases and non-directories
/// invalidate the scope even before any external tool may be invoked.
fn directory(path: &Path, field: &'static str) -> Result<PathBuf, Issue> {
    let mut parent = PathBuf::new();
    for component in path.components() {
        let next = parent.join(component);
        match next.symlink_metadata() {
            Ok(m) if m.is_dir() => parent = next,
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            _ => {
                return Err(Issue::invalid(
                    field,
                    "Use accessible directories with no symlinks or file components.",
                ));
            }
        }
    }
    Ok(parent)
}

/// Walk the original path through its last '..' before normalization can
/// hide a symlink, file or traversal error. The suffix may still be missing.
pub(crate) fn check_traversal(
    path: &Path,
    field: &'static str,
    relative_base: Option<&Path>,
) -> Result<(), Issue> {
    let Some(prefix) = path.ancestors().find(|p| p.ends_with("..")) else {
        return Ok(());
    };
    // Offline plan construction can supply a virtual configuration base.
    // Only leading parents may walk up from that base without existing inputs.
    let leading_parents = relative_base
        .and_then(|base| prefix.strip_prefix(base).ok())
        .is_some_and(|suffix| suffix.components().all(|c| c == Component::ParentDir));
    if directory(prefix, field)? != prefix && !leading_parents {
        return Err(Issue::invalid(
            field,
            "A directory before '..' does not exist. Use an existing directory or simplify the path.",
        ));
    }
    Ok(())
}

fn check_inputs(resolved: &Resolved) -> Result<(), Issue> {
    directory(&resolved.checkout, "etl_path")?;
    if let Some(dir) = &resolved.bindir {
        directory(dir, "pg_bindir")?;
    }
    if let Some(dir) = &resolved.extensions {
        directory(dir, "extension_root")?;
    }
    Ok(())
}

pub(crate) fn recovery_parent(resolved: &Resolved) -> Result<PathBuf, Issue> {
    check_inputs(resolved)?;
    let bad = || {
        Issue::invalid(
            "output_root",
            "Use an unambiguous output path without symlinks.",
        )
    };
    let parent = directory(resolved.output.parent().ok_or_else(bad)?, "output_root")?;
    match resolved.output.symlink_metadata() {
        Ok(m) if m.is_dir() || m.is_file() => Ok(parent),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(parent),
        _ => Err(bad()),
    }
}

pub(crate) fn check_paths(resolved: &Resolved) -> Result<PathBuf, Issue> {
    check_inputs(resolved)?;
    let ancestor = directory(&resolved.output, "output_root")?;
    if ancestor == resolved.output {
        return Err(Issue::invalid(
            "output_root",
            "Choose a fresh path. Existing output paths cannot be reused.",
        ));
    }
    Ok(ancestor)
}
