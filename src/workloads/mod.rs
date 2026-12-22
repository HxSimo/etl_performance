//! Offline source selection. A selection is returned only after every variant passes.
mod catalog;
pub mod logical;
mod matrix;
mod oracle;
mod preview;
mod recipe;
mod types;

pub use catalog::{Catalog, Entry, FileInfo, default_catalog};
pub use matrix::{Axis, Group, MAX_AXES, MAX_VALUES};
pub use oracle::{Cell, OracleError};
pub use preview::Projection;
pub use recipe::{
    Bounds, Column, Content, Distribution, Family, GENERATOR_VERSION, Parameter, Rule,
};
pub use types::DataType;

use crate::{
    Digest256,
    plan::{Plan, Workload},
};
use catalog::Base;
use matrix::Grid;
use serde::Serialize;
use std::{collections::BTreeMap, path::Path, sync::Arc};

type Result<T> = std::result::Result<T, String>;
pub const MAX_VARIANTS: usize = 512;
pub const MAX_SUITE: usize = 64;
pub const MAX_PREVIEW: usize = 8 << 20;

fn fingerprint(domain: &str, value: &impl Serialize) -> Digest256 {
    let bytes = serde_json::to_vec(&("etl-performance", domain, 1, value))
        .expect("canonical workload data");
    Digest256::of(&bytes)
}

pub enum Source<'a> {
    File(&'a Path),
    Family(&'a Catalog, Family),
    Named(&'a Catalog, &'a [String]),
    Width(Workload),
    PlanWidths,
}

#[derive(Serialize)]
pub struct Selection {
    #[serde(serialize_with = "serialize_groups")]
    groups: Vec<Arc<Group>>,
    variants: Vec<Variant>,
    summary: Projection,
    suite: Option<FileInfo>,
    selection: String,
}

fn serialize_groups<S: serde::Serializer>(
    groups: &[Arc<Group>],
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    s.collect_seq(groups.iter().map(Arc::as_ref))
}

/// Self-contained input for exactly one table. Clones share immutable provenance.
#[derive(Clone, Serialize)]
pub struct Variant {
    ordinal: usize,
    group: usize,
    variant_id: Digest256,
    input_sha256: Digest256,
    rows: u32,
    rows_source: &'static str,
    seed: Option<u64>,
    sort_key: String,
    coordinates: BTreeMap<String, Parameter>,
    schema_changed: bool,
    bounds: Bounds,
    columns: Vec<Column>,
    #[serde(skip)]
    origin: Arc<Group>,
}

impl Variant {
    pub fn origin(&self) -> &Group {
        &self.origin
    }
    pub fn rows_source(&self) -> &str {
        self.rows_source
    }
    pub fn input_sha256(&self) -> &Digest256 {
        &self.input_sha256
    }
    pub fn id(&self) -> &str {
        self.variant_id.hex()
    }
    pub fn columns(&self) -> &[Column] {
        &self.columns
    }
    pub fn rows(&self) -> u32 {
        self.rows
    }
    pub fn seed(&self) -> Option<u64> {
        self.seed
    }
    pub fn sort_key(&self) -> &str {
        &self.sort_key
    }
    pub fn name(&self) -> &str {
        &self.origin.base.recipe.name
    }
    pub fn version(&self) -> u32 {
        self.origin.base.recipe.version
    }
    pub fn family(&self) -> Family {
        self.origin.base.recipe.family
    }
    pub fn ordinal(&self) -> usize {
        self.ordinal
    }
    pub fn bounds(&self) -> Bounds {
        self.bounds
    }
    pub fn coordinates(&self) -> &BTreeMap<String, Parameter> {
        &self.coordinates
    }
}

impl Selection {
    pub fn resolve(source: Source<'_>, plan: Option<&Plan>) -> Result<Self> {
        let mut suite = None;
        let (grids, selection) = match source {
            Source::File(path) => {
                let (grids, info) = catalog::load(path)?;
                suite = info;
                (grids, if suite.is_some() { "suite" } else { "file" })
            }
            Source::Family(catalog, f) => (catalog.family(f)?, "family"),
            Source::Named(catalog, refs) => (catalog.named(refs)?, "references"),
            Source::Width(w) => (vec![Grid::legacy(w)?], "width"),
            Source::PlanWidths => {
                let widths = &plan
                    .ok_or("specify a file, family, versioned reference, width or plan")?
                    .experiment()
                    .dataset
                    .widths;
                (
                    widths
                        .iter()
                        .map(|&w| Grid::legacy(w))
                        .collect::<Result<_>>()?,
                    "plan_widths",
                )
            }
        };
        Self::expand(grids, plan, suite, selection, MAX_VARIANTS, MAX_PREVIEW)
    }

    fn expand(
        grids: Vec<Grid>,
        plan: Option<&Plan>,
        suite: Option<FileInfo>,
        selection: &str,
        limit: usize,
        output: usize,
    ) -> Result<Self> {
        let total = grids.iter().try_fold(0usize, |sum, g| {
            sum.checked_add(g.count).ok_or("selection size overflow")
        })?;
        if total == 0 || total > limit {
            return Err(format!(
                "selection has {total} variants, expected 1..={limit}"
            ));
        }
        let mut summary = Projection::new(total, plan)?;
        let mut groups = Vec::with_capacity(grids.len());
        let mut variants: Vec<Variant> = Vec::with_capacity(total);
        let mut definitions = BTreeMap::new();
        let mut ids = BTreeMap::new();
        // Charge each item once. The envelope includes the final scale histogram.
        let mut remaining = output;
        let separators = total.saturating_sub(1) + grids.len().saturating_sub(1);
        remaining = remaining
            .checked_sub(separators)
            .ok_or("preview exceeds output budget")?;
        for grid in grids {
            let group = Arc::new(grid.group());
            let base = &group.base;
            let name = (&base.recipe.name, base.recipe.version);
            if let Some(first) = definitions.insert((name.0.clone(), name.1), base.clone())
                && (first.recipe.recipe_sha256 != base.recipe.recipe_sha256
                    || first.recipe.family != base.recipe.family)
            {
                return Err(format!(
                    "conflicting definitions for {}@{} in {} and {}",
                    name.0,
                    name.1,
                    first.file.path.display(),
                    base.file.path.display()
                ));
            }
            budget(&mut remaining, group.as_ref())?;
            for index in 0..grid.count {
                let v = group.variant(index, variants.len() + 1, groups.len() + 1, plan)?;
                if let Some(first) = ids.insert(v.id().to_owned(), variants.len()) {
                    let describe = |v: &Variant| {
                        format!(
                            "{} #{} {:?}",
                            v.origin.path().display(),
                            v.ordinal,
                            v.coordinates
                        )
                    };
                    return Err(format!(
                        "duplicate effective variant {} from {} and {}",
                        v.id(),
                        describe(&variants[first]),
                        describe(&v)
                    ));
                }
                budget(&mut remaining, &v)?;
                *summary
                    .rows_by_source
                    .entry(v.rows_source)
                    .or_default()
                    .entry(v.rows)
                    .or_default() += 1;
                summary.total_dataset_bytes_bound = summary
                    .total_dataset_bytes_bound
                    .checked_add(v.bounds.dataset_bytes)
                    .ok_or("selection size estimate overflow")?;
                variants.push(v);
            }
            groups.push(group);
        }
        let envelope = Self {
            groups: Vec::new(),
            variants: Vec::new(),
            summary,
            suite,
            selection: selection.into(),
        };
        budget(&mut remaining, &envelope)?;
        Ok(Self {
            groups,
            variants,
            ..envelope
        })
    }

    pub fn suite(&self) -> Option<&FileInfo> {
        self.suite.as_ref()
    }

    pub fn selection_kind(&self) -> &str {
        &self.selection
    }

    /// Check the plan binding and explicit overrides before individual use.
    pub fn check_plan(&self, input: &crate::config::Resolved) -> Result<()> {
        if self.summary.plan_sha256.as_ref() != Some(input.plan().digest()) {
            return Err("resolve the selection against the requested plan".into());
        }
        if input.overrides().contains(&"widths")
            && (self.groups.len() != 1
                || self.groups[0].width != Some(input.plan().experiment().dataset.widths[0].into()))
        {
            return Err("--width conflicts with the selected workload".into());
        }
        if input.overrides().contains(&"rows")
            && self.groups.iter().any(|g| {
                g.overrides.contains_key("rows") || g.axes.iter().any(|a| a.path == "rows")
            })
        {
            return Err("--rows conflicts with matrix.rows or overrides.rows".into());
        }
        Ok(())
    }

    pub fn variants(&self) -> &[Variant] {
        &self.variants
    }
    pub fn groups(&self) -> &[Arc<Group>] {
        &self.groups
    }
    pub fn summary(&self) -> &Projection {
        &self.summary
    }

    /// No implicit positional choice. Duplicate identities fail during prevalidation.
    pub fn single(&self, id: Option<&str>) -> Result<&Variant> {
        match (id, self.variants.as_slice()) {
            (None, [v]) => Ok(v),
            (None, _) => Err("multiple variants: specify a full variant ID".into()),
            (Some(id), variants) => variants
                .iter()
                .find(|v| v.id() == id)
                .ok_or_else(|| "unknown variant ID in this selection".into()),
        }
    }
}

fn budget(remaining: &mut usize, value: &impl Serialize) -> Result<()> {
    let len = serde_json::to_vec(value)
        .map_err(|_| "cannot encode preview")?
        .len();
    *remaining = remaining
        .checked_sub(len)
        .ok_or("preview exceeds output budget")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_product_sum_and_encoded_output_limits() {
        let resolve = |limit, output| {
            let path = default_catalog().join("../suites/smoke.toml");
            let (grids, suite) = catalog::load(&path).unwrap();
            Selection::expand(grids, None, suite, "suite", limit, output)
        };
        let selection = resolve(5, MAX_PREVIEW).unwrap();
        let size = serde_json::to_vec(&selection).unwrap().len();
        assert!(resolve(4, MAX_PREVIEW).is_err());
        assert!(resolve(5, size).is_ok());
        assert!(resolve(5, size - 1).is_err());
    }
}
