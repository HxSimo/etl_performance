//! Filesystem validation is deliberately separate from pure configuration resolution.
use crate::config::{Config, ErrorKind, Issue, Overrides, Resolved};
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub(crate) fn read_text(path: &Path) -> io::Result<String> {
    const LIMIT: u64 = 1024 * 1024;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > LIMIT {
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
    let resolved = Config::parse(&source)?.resolve(base, overrides)?;
    check_paths(&resolved)?;
    Ok(resolved)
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

pub(crate) fn check_paths(resolved: &Resolved) -> Result<PathBuf, Issue> {
    directory(&resolved.checkout, "etl_path")?;
    if let Some(dir) = &resolved.bindir {
        directory(dir, "pg_bindir")?;
    }
    if let Some(dir) = &resolved.extensions {
        directory(dir, "extension_root")?;
    }
    let ancestor = directory(&resolved.output, "output_root")?;
    if ancestor == resolved.output {
        return Err(Issue::invalid(
            "output_root",
            "Choose a fresh path. Existing output paths cannot be reused.",
        ));
    }
    Ok(ancestor)
}
