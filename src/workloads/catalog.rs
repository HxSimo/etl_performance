use super::{
    Family, Grid, MAX_SUITE, Result,
    matrix::Changes,
    recipe::{DatasetDoc, Recipe},
};
use crate::{Digest256, local};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};

pub const MAX_FILE: u64 = 64 << 10;
const MAX_INPUT: usize = 2 << 20;
const MAX_FILES: usize = 128;

pub fn default_catalog() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("workloads")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    format_version: u32,
    dataset: Option<DatasetDoc>,
    workload: Option<Link>,
    overrides: Option<Changes>,
    matrix: Option<Changes>,
    suite: Option<Suite>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    file: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Suite {
    files: Vec<String>,
}

#[derive(Clone, Serialize)]
pub struct FileInfo {
    pub path: PathBuf,
    pub file_sha256: Digest256,
}

pub(super) struct Base {
    pub recipe: Recipe,
    pub file: FileInfo,
}

impl Document {
    fn parse(path: &Path, text: &str) -> Result<(Self, FileInfo)> {
        let doc = toml::from_str::<Self>(text).map_err(|e| {
            let line = e
                .span()
                .map(|s| {
                    1 + text.as_bytes()[..s.start.min(text.len())]
                        .iter()
                        .filter(|&&b| b == b'\n')
                        .count()
                })
                .unwrap_or(1);
            let reason: String = e
                .message()
                .chars()
                .take(160)
                .flat_map(char::escape_default)
                .collect();
            format!("{}:{line}: {reason}", path.display())
        })?;
        if doc.format_version != 1 {
            return Err(format!("{}: format_version must be 1", path.display()));
        }
        if usize::from(doc.dataset.is_some())
            + usize::from(doc.workload.is_some())
            + usize::from(doc.suite.is_some())
            != 1
            || (doc.workload.is_some() != (doc.matrix.is_some() || doc.overrides.is_some()))
        {
            return Err(format!(
                "{}: expected one dataset, workload with matrix/overrides, or suite",
                path.display()
            ));
        }
        Ok((
            doc,
            FileInfo {
                path: path.to_owned(),
                file_sha256: Digest256::of(text.as_bytes()),
            },
        ))
    }

    fn recipe(self, file: FileInfo) -> Result<Arc<Base>> {
        let recipe = self
            .dataset
            .ok_or_else(|| format!("{}: expected a standalone recipe", file.path.display()))?
            .validate()
            .map_err(|e| format!("{}: dataset: {e}", file.path.display()))?;
        Ok(Arc::new(Base { recipe, file }))
    }
}

pub(super) fn alias(path: &str, text: &str) -> Result<Arc<Base>> {
    let (doc, file) = Document::parse(Path::new(path), text)?;
    doc.recipe(file)
}

// Cache parsed recipes only within one selection. Shared references see one snapshot.
struct Reader {
    remaining: usize,
    recipes: BTreeMap<PathBuf, Arc<Base>>,
}

fn canonical(path: &Path) -> Result<PathBuf> {
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    for parent in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        if parent.symlink_metadata().map_err(fail)?.is_symlink() {
            return Err(format!("{}: ambiguous symlink", parent.display()));
        }
    }
    let path = path.canonicalize().map_err(fail)?;
    if path
        .to_str()
        .is_none_or(|s| s.chars().any(char::is_control))
    {
        return Err("expected a UTF-8 path without controls".into());
    }
    Ok(path)
}

fn relative(from: &FileInfo, reference: &str) -> Result<PathBuf> {
    if reference.is_empty() || reference.chars().any(char::is_control) || reference.contains("://")
    {
        return Err(format!(
            "{}: invalid local file reference",
            from.path.display()
        ));
    }
    Ok(from.path.parent().unwrap().join(reference))
}

impl Reader {
    fn new() -> Self {
        Self {
            remaining: MAX_INPUT,
            recipes: BTreeMap::new(),
        }
    }

    fn open(&mut self, path: &Path) -> Result<(Document, FileInfo)> {
        let text = local::read_bounded(path, MAX_FILE).map_err(|e| {
            format!(
                "{}: expected a readable UTF-8 file up to {MAX_FILE} bytes: {e}",
                path.display()
            )
        })?;
        self.remaining = self
            .remaining
            .checked_sub(text.len())
            .ok_or("total input exceeds 2 MiB")?;
        Document::parse(path, &text)
    }

    fn recipe(&mut self, path: &Path) -> Result<Arc<Base>> {
        if let Some(base) = self.recipes.get(path) {
            return Ok(base.clone());
        }
        let (doc, file) = self.open(path)?;
        self.remember(doc, file)
    }

    fn remember(&mut self, doc: Document, file: FileInfo) -> Result<Arc<Base>> {
        let base = doc.recipe(file)?;
        self.recipes.insert(base.file.path.clone(), base.clone());
        Ok(base)
    }

    fn grid(&mut self, doc: Document, file: FileInfo) -> Result<Grid> {
        if let Some(link) = doc.workload {
            let target = canonical(&relative(&file, &link.file)?)?;
            let base = self.recipe(&target)?;
            let path = file.path.clone();
            Grid::matrix(base, file, doc.overrides, doc.matrix)
                .map_err(|e| format!("{}: {e}", path.display()))
        } else {
            Ok(Grid::simple(self.remember(doc, file)?))
        }
    }
}

pub(super) fn load(path: &Path) -> Result<(Vec<Grid>, Option<FileInfo>)> {
    let mut reader = Reader::new();
    let (doc, file) = reader.open(&canonical(path)?)?;
    if let Some(suite) = doc.suite {
        if !(1..=MAX_SUITE).contains(&suite.files.len()) {
            return Err(format!(
                "{}: suite.files requires 1..={MAX_SUITE} entries",
                file.path.display()
            ));
        }
        let mut grids = Vec::new();
        let mut seen = BTreeSet::new();
        for reference in suite.files {
            let path = canonical(&relative(&file, &reference)?)?;
            if !seen.insert(path.clone()) {
                return Err(format!(
                    "{}: duplicate suite entry {}",
                    file.path.display(),
                    path.display()
                ));
            }
            if let Some(base) = reader.recipes.get(&path) {
                grids.push(Grid::simple(base.clone()));
            } else {
                let (entry, info) = reader.open(&path)?;
                grids.push(reader.grid(entry, info)?);
            }
        }
        Ok((grids, Some(file)))
    } else {
        Ok((vec![reader.grid(doc, file)?], None))
    }
}

#[derive(Serialize)]
pub struct Entry {
    pub name: String,
    pub version: u32,
    pub family: Family,
    pub rows: u32,
    pub file: FileInfo,
    pub recipe_sha256: Digest256,
    #[serde(skip)]
    base: Arc<Base>,
}

#[derive(Serialize)]
pub struct Catalog {
    entries: Vec<Entry>,
}

impl Catalog {
    pub fn discover(root: &Path) -> Result<Self> {
        let mut paths = Vec::new();
        walk(&canonical(root)?, &mut paths, &mut BTreeSet::new(), 0)?;
        paths.sort();
        let mut reader = Reader::new();
        let mut entries = Vec::new();
        let mut seen = BTreeMap::new();
        for path in paths {
            let base = reader.recipe(&canonical(&path)?)?;
            let file = base.file.clone();
            let recipe = &base.recipe;
            if let Some(prev) = seen.insert((recipe.name.clone(), recipe.version), path.clone()) {
                return Err(format!(
                    "duplicate {}@{} in {} and {}",
                    recipe.name,
                    recipe.version,
                    prev.display(),
                    path.display()
                ));
            }
            entries.push(Entry {
                name: recipe.name.clone(),
                version: recipe.version,
                family: recipe.family,
                rows: recipe.rows,
                file,
                recipe_sha256: recipe.recipe_sha256.clone(),
                base,
            });
        }
        if entries.is_empty() {
            return Err(format!("{}: empty catalog", root.display()));
        }
        Ok(Self { entries })
    }
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
    pub(super) fn family(&self, f: Family) -> Result<Vec<Grid>> {
        let grids: Vec<_> = self
            .entries
            .iter()
            .filter(|e| e.family == f)
            .map(|e| Grid::simple(e.base.clone()))
            .collect();
        if grids.is_empty() {
            return Err(format!("empty family {f:?}"));
        }
        Ok(grids)
    }
    pub(super) fn named(&self, refs: &[String]) -> Result<Vec<Grid>> {
        if !(1..=MAX_SUITE).contains(&refs.len()) {
            return Err(format!("expected 1..={MAX_SUITE} references"));
        }
        refs.iter()
            .map(|r| {
                self.entries
                    .iter()
                    .find(|e| format!("{}@{}", e.name, e.version) == *r)
                    .map(|e| Grid::simple(e.base.clone()))
                    .ok_or_else(|| format!("unknown reference {r:?}, use name@version"))
            })
            .collect()
    }
}

fn walk(
    path: &Path,
    files: &mut Vec<PathBuf>,
    seen: &mut BTreeSet<(u64, u64)>,
    depth: usize,
) -> Result<()> {
    let error = |e: std::io::Error| format!("{}: {e}", path.display());
    let meta = path.symlink_metadata().map_err(error)?;
    if depth > 16
        || seen.len() >= 1024
        || !seen.insert((meta.dev(), meta.ino()))
        || meta.is_symlink()
    {
        return Err(format!(
            "{}: cycle, ambiguous path or catalog traversal limit",
            path.display()
        ));
    }
    if meta.is_dir() {
        for entry in fs::read_dir(path).map_err(error)? {
            walk(&entry.map_err(error)?.path(), files, seen, depth + 1)?;
        }
    } else if path.extension().is_some_and(|ext| ext == "toml") {
        if !meta.is_file() || files.len() >= MAX_FILES {
            return Err(format!(
                "{}: expected at most {MAX_FILES} regular TOML files",
                path.display()
            ));
        }
        files.push(path.to_owned());
    }
    Ok(())
}
