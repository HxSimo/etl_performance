use super::{
    Base, FileInfo, GENERATOR_VERSION, Parameter, Plan, Result, Variant, Workload, catalog,
    fingerprint,
    recipe::{self, Parameters, Recipe, Spec},
};
use crate::Digest256;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, sync::Arc};
use toml::Value;

pub const MAX_AXES: usize = 12;
pub const MAX_VALUES: usize = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Changes {
    rows: Option<Value>,
    columns: Option<BTreeMap<String, BTreeMap<String, Value>>>,
}

#[derive(Clone, Serialize)]
pub struct Axis {
    pub path: String,
    pub values: Vec<Parameter>,
}

#[derive(Serialize)]
pub struct Group {
    pub format_version: u32,
    pub generator_version: u32,
    pub recipe_file: FileInfo,
    pub matrix_file: Option<FileInfo>,
    pub matrix_sha256: Option<Digest256>,
    pub width: Option<u16>,
    pub overrides: Parameters,
    pub axes: Vec<Axis>,
    pub count: usize,
    #[serde(serialize_with = "serialize_base")]
    pub(super) base: Arc<Base>,
}

fn serialize_base<S: serde::Serializer>(base: &Base, s: S) -> std::result::Result<S::Ok, S::Error> {
    base.recipe.serialize(s)
}

pub(super) struct Grid {
    base: Arc<Base>,
    file: Option<FileInfo>,
    width: Option<u16>,
    fixed: Parameters,
    axes: Vec<Axis>,
    pub count: usize,
}

impl Grid {
    pub fn simple(base: Arc<Base>) -> Self {
        Self {
            base,
            file: None,
            width: None,
            fixed: Parameters::new(),
            axes: Vec::new(),
            count: 1,
        }
    }

    /// The only legacy adapter. Both pinned documents follow the ordinary recipe contract.
    pub fn legacy(width: Workload) -> Result<Self> {
        let width = u16::from(width);
        let mut grid = Self::simple(if width == 0 {
            catalog::alias(
                "reference/narrow.toml",
                include_str!("../../workloads/reference/narrow.toml"),
            )?
        } else {
            catalog::alias(
                "historical/int4-array.toml",
                include_str!("../../workloads/historical/int4-array.toml"),
            )?
        });
        grid.width = Some(width);
        if width != 0 {
            grid.fixed.insert(
                "columns.payload.length".into(),
                Parameter::Integer(width.into()),
            );
        }
        Ok(grid)
    }

    pub fn matrix(
        base: Arc<Base>,
        file: FileInfo,
        fixed: Option<Changes>,
        matrix: Option<Changes>,
    ) -> Result<Self> {
        let mut grid = Self::simple(base);
        grid.file = Some(file);
        if let Some(changes) = fixed {
            for axis in changes.normalize(&grid.base.recipe, false)? {
                grid.fixed
                    .insert(axis.path, axis.values.into_iter().next().unwrap());
            }
        }
        if let Some(changes) = matrix {
            grid.axes = changes.normalize(&grid.base.recipe, true)?;
            for axis in &grid.axes {
                if grid.fixed.contains_key(&axis.path) {
                    return Err(format!("{} occurs in both overrides and matrix", axis.path));
                }
                grid.count = grid
                    .count
                    .checked_mul(axis.values.len())
                    .ok_or("matrix product overflow")?;
            }
        }
        Ok(grid)
    }

    pub fn group(&self) -> Group {
        let r = &self.base.recipe;
        Group {
            format_version: 1,
            generator_version: GENERATOR_VERSION,
            recipe_file: self.base.file.clone(),
            matrix_file: self.file.clone(),
            matrix_sha256: self
                .file
                .as_ref()
                .map(|_| fingerprint("matrix", &(&r.recipe_sha256, &self.fixed, &self.axes))),
            width: self.width,
            overrides: self.fixed.clone(),
            axes: self.axes.clone(),
            count: self.count,
            base: self.base.clone(),
        }
    }
}

impl Group {
    pub fn path(&self) -> &Path {
        &self.matrix_file.as_ref().unwrap_or(&self.recipe_file).path
    }
    pub fn recipe_sha256(&self) -> &Digest256 {
        &self.base.recipe.recipe_sha256
    }
    pub fn declared_rows(&self) -> u32 {
        self.base.recipe.rows
    }

    pub(super) fn variant(
        self: &Arc<Self>,
        mut index: usize,
        ordinal: usize,
        group: usize,
        plan: Option<&Plan>,
    ) -> Result<Variant> {
        let mut coordinates = Parameters::new();
        // Mixed radix, with the final axis as the least significant digit.
        for axis in self.axes.iter().rev() {
            let size = axis.values.len();
            coordinates.insert(axis.path.clone(), axis.values[index % size].clone());
            index /= size;
        }
        let context = |e: String| {
            format!(
                "{} variant {ordinal} coordinates {} overrides {}: {e}",
                self.path().display(),
                serde_json::to_string(&coordinates).unwrap(),
                serde_json::to_string(&self.overrides).unwrap()
            )
        };
        let r = &self.base.recipe;
        let dataset = plan.map(|p| &p.experiment().dataset);
        let (rows, rows_source) = if let Some(Parameter::Integer(n)) = coordinates.get("rows") {
            (*n as u32, "matrix.rows")
        } else if let Some(Parameter::Integer(n)) = self.overrides.get("rows") {
            (*n as u32, "overrides.rows")
        } else if let Some(d) = dataset {
            (d.rows, "plan.rows")
        } else {
            (r.rows, "dataset.rows")
        };
        if let Some(d) = dataset
            && d.validate_scale(rows).is_err()
        {
            return Err(context(format!(
                "{rows_source}={rows} conflicts with {:?} plan requiring {} rows",
                d.scale, d.rows
            )));
        }
        let mut specs = r.specs.clone();
        for (path, value) in self.overrides.iter().chain(&coordinates) {
            if path == "rows" {
                continue;
            }
            let (name, key) = path
                .strip_prefix("columns.")
                .unwrap()
                .split_once('.')
                .unwrap();
            let spec = specs
                .iter_mut()
                .find(|s| s.name == name)
                .expect("validated column");
            spec.params.insert(key.into(), value.clone());
        }
        let (columns, bounds) = recipe::compile(&specs, rows).map_err(context)?;
        let schema_changed = r
            .columns
            .iter()
            .zip(&columns)
            .any(|(a, b)| a.nullable != b.nullable);
        let sort_key = columns.iter().find(|c| c.primary_key).unwrap().name.clone();
        let (input_sha256, variant_id) = identities(r, &columns, rows);
        Ok(Variant {
            ordinal,
            group,
            variant_id,
            input_sha256,
            rows,
            rows_source,
            seed: r.seed,
            sort_key,
            coordinates,
            schema_changed,
            bounds,
            columns,
            origin: self.clone(),
        })
    }
}

fn identities(r: &Recipe, columns: &[super::Column], rows: u32) -> (Digest256, Digest256) {
    let input = (GENERATOR_VERSION, columns, rows, r.seed);
    (
        fingerprint("input", &input),
        fingerprint("variant", &(&r.name, r.version, input)),
    )
}

impl Variant {
    pub(crate) fn verified_identity(&self) -> bool {
        let r = &self.origin.base.recipe;
        let (input, id) = identities(r, &self.columns, self.rows);
        self.origin.generator_version == GENERATOR_VERSION
            && self.origin.format_version == 1
            && self.seed == r.seed
            && self
                .columns
                .iter()
                .any(|c| c.primary_key && c.name == self.sort_key)
            && input == self.input_sha256
            && id == self.variant_id
    }
}

impl Changes {
    fn normalize(self, recipe: &Recipe, variable: bool) -> Result<Vec<Axis>> {
        let label = if variable { "matrix" } else { "overrides" };
        let mut axes = Vec::new();
        if let Some(v) = self.rows {
            axes.push(axis("rows".into(), None, v, variable)?)
        }
        let mut params = BTreeMap::new();
        if let Some(columns) = self.columns {
            if columns.is_empty() {
                return Err(format!("{label}.columns cannot be empty"));
            }
            for (name, fields) in columns {
                let name = recipe::identifier(&name)?;
                let spec = recipe
                    .specs
                    .iter()
                    .find(|s| s.name == name)
                    .ok_or_else(|| format!("{label}.columns.{name}: unknown column"))?;
                if fields.is_empty() {
                    return Err(format!("{label}.columns.{name} cannot be empty"));
                }
                for (key, value) in fields {
                    let path = format!("columns.{name}.{key}");
                    if params.insert(path.clone(), (spec, value)).is_some() {
                        return Err(format!("{label}.{path}: duplicate normalized path"));
                    }
                }
            }
        }
        for (path, (spec, v)) in params {
            axes.push(axis(path, Some(spec), v, variable)?)
        }
        if axes.is_empty() || axes.len() > MAX_AXES {
            return Err(format!("{label}: require 1..={MAX_AXES} properties"));
        }
        Ok(axes)
    }
}

fn axis(path: String, spec: Option<&Spec>, v: Value, variable: bool) -> Result<Axis> {
    let list = match (variable, v) {
        (true, Value::Array(a)) if (1..=MAX_VALUES).contains(&a.len()) => a,
        (true, _) => {
            return Err(format!(
                "{path}: expected an axis with 1..={MAX_VALUES} values"
            ));
        }
        (false, v) => vec![v],
    };
    let mut values = Vec::new();
    for (index, v) in list.into_iter().enumerate() {
        let parse = || {
            if let Some(spec) = spec {
                spec.parameter(path.rsplit('.').next().unwrap(), &v)
            } else {
                let n = v
                    .as_integer()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or("expected u32 rows")?;
                recipe::check_rows(n)?;
                Ok(Parameter::Integer(n.into()))
            }
        };
        let param = parse().map_err(|e| {
            let value: String = format!("{v:?}").chars().take(96).collect();
            format!("{path}[{index}]={value}: {e}")
        })?;
        if values.contains(&param) {
            return Err(format!(
                "{path}[{index}]: duplicate normalized value {param:?}"
            ));
        }
        values.push(param);
    }
    Ok(Axis { path, values })
}
