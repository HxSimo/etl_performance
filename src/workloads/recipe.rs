use super::{
    Result, fingerprint,
    types::{self, DataType as T},
};
use crate::Digest256;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use toml::Value;

pub const GENERATOR_VERSION: u32 = 1;
pub const MAX_ROWS: u32 = i32::MAX as u32;
pub const MAX_CELL: u32 = 1 << 20;
pub const MAX_ROW: u64 = 4 << 20;
pub const MAX_DATA: u64 = 1 << 42;
pub const MAX_ELEMENTS: u32 = 4096;
pub const MAX_COLUMNS: usize = 64;
pub const MILLION: u32 = 1_000_000;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Reference,
    Component,
    Application,
    Historical,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DatasetDoc {
    name: String,
    version: u32,
    family: Family,
    rows: u32,
    seed: Option<u64>,
    columns: Vec<ColumnDoc>,
}

#[derive(Deserialize)]
struct ColumnDoc {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    generator: String,
    #[serde(default)]
    primary_key: bool,
    nullable: Option<bool>,
    #[serde(flatten)]
    params: BTreeMap<String, Value>,
}

pub(super) fn identifier(name: &str) -> Result<String> {
    if name.len() > 63
        || !name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err("expected an ASCII identifier [a-zA-Z][a-zA-Z0-9_]{0,62}".into());
    }
    let lower = name.to_ascii_lowercase();
    if ["oid", "tableoid", "xmin", "xmax", "cmin", "cmax", "ctid"].contains(&lower.as_str()) {
        return Err(format!("reserved system column {lower}"));
    }
    Ok(lower)
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Parameter {
    Integer(i64),
    Ratio(#[serde(serialize_with = "serialize_ratio")] u32),
    Word(String),
    Values(Vec<String>),
    Weights(Vec<u32>),
}

fn serialize_ratio<S: serde::Serializer>(ppm: &u32, s: S) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_f64(f64::from(*ppm) / f64::from(MILLION))
}

pub(super) type Parameters = BTreeMap<String, Parameter>;

#[derive(Clone, Serialize)]
pub(super) struct Spec {
    pub name: String,
    kind: T,
    generator: String,
    primary_key: bool,
    nullable: Option<bool>,
    pub params: Parameters,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    Repeated,
    Cyclic,
    Dispersed,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Distribution {
    Uniform,
    Hotspot,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "generator", rename_all = "snake_case")]
pub enum Rule {
    Sequence {
        start: i64,
        step: i64,
    },
    Constant {
        value: i64,
    },
    Uniform {
        min: i64,
        max: i64,
    },
    DeterministicUuid,
    ForeignReference {
        cardinality: u32,
        distribution: Distribution,
    },
    TimeSequence {
        start: i64,
        step: i64,
    },
    Choice {
        values: Vec<String>,
        weights: Vec<u32>,
    },
    VariableText {
        min_bytes: u32,
        max_bytes: u32,
        content: Content,
    },
    Binary {
        min_bytes: u32,
        max_bytes: u32,
        content: Content,
    },
    NestedJson {
        depth: u32,
        size_bytes: u32,
    },
    Array {
        min_length: u32,
        max_length: u32,
        element_null_ppm: u32,
    },
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: T,
    pub primary_key: bool,
    pub nullable: bool,
    pub null_ppm: u32,
    pub rule: Rule,
}

#[derive(Serialize)]
pub(super) struct Recipe {
    pub name: String,
    pub version: u32,
    pub family: Family,
    pub rows: u32,
    pub seed: Option<u64>,
    pub specs: Vec<Spec>,
    pub columns: Vec<Column>,
    pub recipe_sha256: Digest256,
}

pub(super) fn check_rows(rows: u32) -> Result<()> {
    if !(1..=MAX_ROWS).contains(&rows) {
        return Err(format!("rows={rows} outside 1..={MAX_ROWS}"));
    }
    Ok(())
}

impl DatasetDoc {
    pub fn validate(self) -> Result<Recipe> {
        let name = identifier(&self.name).map_err(|e| format!("dataset.name: {e}"))?;
        if self.version == 0 {
            return Err("dataset.version must be positive".into());
        }
        check_rows(self.rows)?;
        if !(1..=MAX_COLUMNS).contains(&self.columns.len()) {
            return Err(format!("dataset.columns: require 1..={MAX_COLUMNS}"));
        }
        let mut names = BTreeSet::new();
        let mut specs = Vec::new();
        for (index, doc) in self.columns.into_iter().enumerate() {
            let path = format!("dataset.columns[{index}]");
            let name = identifier(&doc.name).map_err(|e| format!("{path}.name: {e}"))?;
            if !names.insert(name.clone()) {
                return Err(format!("{path}.name: duplicate {name}"));
            }
            let mut spec = Spec {
                name,
                kind: T::parse(&doc.kind).map_err(|e| format!("{path}.{e}"))?,
                generator: doc.generator,
                primary_key: doc.primary_key,
                nullable: doc.nullable,
                params: Parameters::new(),
            };
            for (key, value) in doc.params {
                let param = spec
                    .parameter(&key, &value)
                    .map_err(|e| format!("{path}.{key}: {e}"))?;
                spec.params.insert(key, param);
            }
            specs.push(spec);
        }
        if specs.iter().filter(|s| s.primary_key).count() != 1 {
            return Err("dataset.columns: require exactly one primary_key".into());
        }
        let (columns, _) = compile(&specs, self.rows)?;
        // An explicit nullable constraint affects which future matrices are legal.
        let nullable: Vec<_> = specs.iter().map(|s| s.nullable).collect();
        let recipe_sha256 = fingerprint(
            "recipe",
            &(
                GENERATOR_VERSION,
                &name,
                self.version,
                self.rows,
                self.seed,
                &columns,
                nullable,
            ),
        );
        Ok(Recipe {
            name,
            version: self.version,
            family: self.family,
            rows: self.rows,
            seed: self.seed,
            specs,
            columns,
            recipe_sha256,
        })
    }
}

impl Spec {
    /// Normalize before comparing axis values. Only generator parameters enter this map.
    pub fn parameter(&self, key: &str, v: &Value) -> Result<Parameter> {
        use Parameter::*;
        let integer = || v.as_integer().ok_or("expected an integer");
        let word = || v.as_str().ok_or("expected a string");
        let vector = || {
            v.as_array()
                .filter(|a| (1..=16).contains(&a.len()))
                .ok_or("expected a list with 1..=16 elements")
        };
        Ok(match key {
            "null_ratio" | "element_null_ratio" => {
                let p = match v {
                    Value::Integer(i) => *i as f64,
                    Value::Float(f) => *f,
                    _ => return Err("expected a numeric probability".into()),
                };
                let ppm = (p * f64::from(MILLION)).round() as u32;
                if !(0.0..=1.0).contains(&p) || f64::from(ppm) / f64::from(MILLION) != p {
                    return Err(format!("{p} outside [0,1] or more than six decimal places"));
                }
                Ratio(ppm)
            }
            "start" if matches!(self.kind, T::Date | T::Timestamp | T::Timestamptz) => {
                Integer(types::origin(self.kind, word()?)?)
            }
            "min" | "max" | "value" if matches!(self.kind, T::Numeric { .. }) => {
                let T::Numeric { scale, .. } = self.kind else {
                    unreachable!()
                };
                Integer(types::decimal(word()?, scale)?)
            }
            "start" | "step" | "min" | "max" | "value" | "step_us" | "step_days" | "size_bytes"
            | "min_bytes" | "max_bytes" | "depth" | "cardinality" | "length" | "min_length"
            | "max_length" => Integer(integer()?),
            "distribution" | "content" => Word(match (key, word()?) {
                ("distribution", s @ ("uniform" | "hotspot"))
                | ("content", s @ ("cyclic" | "repeated" | "dispersed")) => s.into(),
                _ => return Err("unsupported distribution or content mode".into()),
            }),
            "values" => Values(
                vector()?
                    .iter()
                    .map(|x| {
                        x.as_str()
                            .filter(|s| s.len() <= 64 && !s.contains('\0'))
                            .map(str::to_owned)
                            .ok_or("expected UTF-8 strings up to 64 bytes without NUL")
                    })
                    .collect::<std::result::Result<_, _>>()?,
            ),
            "weights" => Weights(
                vector()?
                    .iter()
                    .map(|x| {
                        x.as_integer()
                            .and_then(|n| u32::try_from(n).ok())
                            .filter(|n| *n > 0)
                            .ok_or("expected positive u32 weights")
                    })
                    .collect::<std::result::Result<_, _>>()?,
            ),
            _ => return Err("unknown or structural parameter".into()),
        })
    }

    fn column(&self, rows: u32) -> Result<(Column, u32)> {
        let mut fields = Fields(self.params.clone());
        let null_ppm = fields.ratio("null_ratio");
        let nullable = self.nullable.unwrap_or(null_ppm > 0);
        if (!nullable && null_ppm > 0) || (self.primary_key && nullable) {
            return Err(format!(
                "nullable={nullable}, null_ratio={null_ppm} ppm incompatible with required column or primary_key"
            ));
        }
        let t = self.kind;
        let (rule, bytes) = match (self.generator.as_str(), t) {
            ("sequence", T::Int2 | T::Int4 | T::Bigint) => {
                let start = fields.integer("start")?;
                let step = fields.integer("step")?;
                sequence(start, step, rows, t.bounds().unwrap())?;
                (Rule::Sequence { start, step }, 8)
            }
            ("constant", _) if t.bounds().is_some() => {
                let value = fields.integer("value")?;
                bounds(value, value, t.bounds().unwrap())?;
                (Rule::Constant { value }, 8)
            }
            ("uniform", _) if t.bounds().is_some() => {
                let min = fields.integer("min")?;
                let max = fields.integer("max")?;
                bounds(min, max, t.bounds().unwrap())?;
                (Rule::Uniform { min, max }, 8)
            }
            ("deterministic_uuid", T::Uuid) => (Rule::DeterministicUuid, 16),
            ("foreign_reference", T::Uuid) => {
                let cardinality = fields.size("cardinality", 1, MAX_ROWS)?;
                let distribution = match fields.word("distribution", "uniform").as_str() {
                    "uniform" => Distribution::Uniform,
                    _ if cardinality >= 2 => Distribution::Hotspot,
                    _ => return Err("distribution hotspot requires cardinality >= 2".into()),
                };
                (
                    Rule::ForeignReference {
                        cardinality,
                        distribution,
                    },
                    16,
                )
            }
            ("time_sequence", T::Date | T::Timestamp | T::Timestamptz) => {
                let start = fields.integer("start")?;
                let days = t == T::Date;
                let step = fields.integer(if days { "step_days" } else { "step_us" })?;
                let unit = if days { 1 } else { types::DAY_US };
                sequence(
                    start,
                    step,
                    rows,
                    (types::MIN_DAY * unit, (types::MAX_DAY + 1) * unit - 1),
                )?;
                (Rule::TimeSequence { start, step }, 8)
            }
            ("choice", T::Text) => {
                let Some(Parameter::Values(values)) = fields.0.remove("values") else {
                    return Err("missing values".into());
                };
                let weights = match fields.0.remove("weights") {
                    Some(Parameter::Weights(w)) if w.len() == values.len() => w,
                    None => vec![1; values.len()],
                    _ => return Err("weights must match values".into()),
                };
                if values.iter().collect::<BTreeSet<_>>().len() != values.len() {
                    return Err("duplicate choice values".into());
                }
                let bytes = values.iter().map(String::len).max().unwrap() as u32;
                (Rule::Choice { values, weights }, bytes)
            }
            ("variable_text", T::Text) | ("binary", T::Bytea) => {
                let (min_bytes, max_bytes) =
                    fields.range("size_bytes", "min_bytes", "max_bytes", MAX_CELL)?;
                let content = match fields.word("content", "dispersed").as_str() {
                    "repeated" => Content::Repeated,
                    "cyclic" => Content::Cyclic,
                    _ => Content::Dispersed,
                };
                (
                    if t == T::Text {
                        Rule::VariableText {
                            min_bytes,
                            max_bytes,
                            content,
                        }
                    } else {
                        Rule::Binary {
                            min_bytes,
                            max_bytes,
                            content,
                        }
                    },
                    max_bytes,
                )
            }
            ("nested_json", T::Json | T::Jsonb) => {
                let depth = fields.size("depth", 1, 16)?;
                let size_bytes = fields.size("size_bytes", json_min(depth), MAX_CELL)?;
                (Rule::NestedJson { depth, size_bytes }, size_bytes)
            }
            ("array", T::Int4Array | T::TextArray) => {
                let (min_length, max_length) =
                    fields.range("length", "min_length", "max_length", MAX_ELEMENTS)?;
                let element_null_ppm = fields.ratio("element_null_ratio");
                if max_length == 0 && element_null_ppm > 0 {
                    return Err("element_null_ratio requires a nonempty domain".into());
                }
                if t == T::Int4Array && rows > MAX_ROWS - max_length.saturating_sub(1) {
                    return Err(format!(
                        "max_length={max_length}, rows={rows} overflow INT4"
                    ));
                }
                (
                    Rule::Array {
                        min_length,
                        max_length,
                        element_null_ppm,
                    },
                    4 + max_length * if t == T::Int4Array { 5 } else { 16 },
                )
            }
            _ => {
                return Err(format!(
                    "unsupported generator {:?} for {t:?}",
                    self.generator.chars().take(64).collect::<String>()
                ));
            }
        };
        if let Some(key) = fields.0.keys().next() {
            return Err(format!("unused parameter {key} for {}", self.generator));
        }
        if self.primary_key
            && !matches!(
                (t, &rule),
                (T::Bigint, Rule::Sequence { step: 1.., .. }) | (T::Uuid, Rule::DeterministicUuid)
            )
        {
            return Err(
                "primary_key requires an increasing BIGINT sequence or deterministic_uuid".into(),
            );
        }
        Ok((
            Column {
                name: self.name.clone(),
                kind: t,
                primary_key: self.primary_key,
                nullable,
                null_ppm,
                rule,
            },
            bytes,
        ))
    }
}

pub(super) const JSON_HEAD: &str = r#"{"v":[null,true,1,"x"],"pad":""#;
pub(super) fn json_min(depth: u32) -> u32 {
    JSON_HEAD.len() as u32 + 2 + 6 * (depth - 1)
}

fn bounds(min: i64, max: i64, (low, high): (i64, i64)) -> Result<()> {
    if min > max || min < low || max > high {
        return Err(format!(
            "min={min}, max={max} must be ordered within {low}..={high}"
        ));
    }
    Ok(())
}

fn sequence(start: i64, step: i64, rows: u32, (low, high): (i64, i64)) -> Result<()> {
    let last = i128::from(start) + i128::from(step) * i128::from(rows - 1);
    if step == 0
        || !(low..=high).contains(&start)
        || !(i128::from(low)..=i128::from(high)).contains(&last)
    {
        return Err(format!(
            "start={start}, step={step}, last={last}: require nonzero step and both endpoints within {low}..={high}"
        ));
    }
    Ok(())
}

struct Fields(Parameters);
impl Fields {
    fn integer(&mut self, key: &str) -> Result<i64> {
        match self.0.remove(key) {
            Some(Parameter::Integer(n)) => Ok(n),
            _ => Err(format!("missing {key}")),
        }
    }
    fn size(&mut self, key: &str, low: u32, high: u32) -> Result<u32> {
        let n = self.integer(key)?;
        u32::try_from(n)
            .ok()
            .filter(|n| (low..=high).contains(n))
            .ok_or_else(|| format!("{key}={n} outside {low}..={high}"))
    }
    fn range(&mut self, fixed: &str, min: &str, max: &str, limit: u32) -> Result<(u32, u32)> {
        if self.0.contains_key(fixed) {
            let n = self.size(fixed, 0, limit)?;
            Ok((n, n))
        } else {
            let lo = self.size(min, 0, limit)?;
            let hi = self.size(max, lo, limit)?;
            Ok((lo, hi))
        }
    }
    fn ratio(&mut self, key: &str) -> u32 {
        if let Some(Parameter::Ratio(n)) = self.0.remove(key) {
            n
        } else {
            0
        }
    }
    fn word(&mut self, key: &str, default: &str) -> String {
        if let Some(Parameter::Word(s)) = self.0.remove(key) {
            s
        } else {
            default.into()
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Bounds {
    pub row_bytes: u64,
    pub dataset_bytes: u64,
}

pub(super) fn compile(specs: &[Spec], rows: u32) -> Result<(Vec<Column>, Bounds)> {
    check_rows(rows)?;
    let mut row_bytes = 0_u64;
    let mut columns = Vec::new();
    for spec in specs {
        let (column, bytes) = spec
            .column(rows)
            .map_err(|e| format!("columns.{}: {e}", spec.name))?;
        row_bytes = row_bytes
            .checked_add(u64::from(bytes) + 1)
            .ok_or("row size overflow")?;
        columns.push(column);
    }
    let dataset_bytes = row_bytes
        .checked_mul(u64::from(rows))
        .ok_or("dataset size overflow")?;
    if row_bytes > MAX_ROW || dataset_bytes > MAX_DATA {
        return Err(format!(
            "row_bytes={row_bytes} or dataset_bytes={dataset_bytes} exceeds budget"
        ));
    }
    Ok((
        columns,
        Bounds {
            row_bytes,
            dataset_bytes,
        },
    ))
}
