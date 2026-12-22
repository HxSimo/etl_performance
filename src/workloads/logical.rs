//! Transport-independent typed row comparison. The only input to the oracle
//! is the position in the expected stream, including for non-leading keys.
mod jsonb;

use super::{Cell as C, DataType as T, Variant};
use crate::Digest256;
use serde::Serialize;
use sha2::{Digest, Sha256};

pub const ENCODING_VERSION: u16 = 1;

fn tag(kind: T) -> u8 {
    match kind {
        T::Int4 => 1,
        T::Bigint => 2,
        T::Text => 3,
        T::Timestamptz => 4,
        T::Int4Array => 5,
        T::Int2 => 6,
        T::Real => 7,
        T::Double => 8,
        T::Numeric { .. } => 9,
        T::Bytea => 10,
        T::Uuid => 11,
        T::Date => 12,
        T::Timestamp => 13,
        T::Json => 14,
        T::Jsonb => 15,
        T::TextArray => 16,
    }
}

fn length(out: &mut Vec<u8>, n: usize) -> Result<(), &'static str> {
    out.extend(u32::try_from(n).map_err(|_| "length")?.to_be_bytes());
    Ok(())
}

fn bytes(out: &mut Vec<u8>, value: &[u8]) -> Result<(), &'static str> {
    length(out, value.len())?;
    out.extend_from_slice(value);
    Ok(())
}

// Return the payload size excluding framing, presence and length fields.
fn encode(out: &mut Vec<u8>, kind: T, cell: &C) -> Result<usize, &'static str> {
    out.extend([tag(kind), u8::from(!matches!(cell, C::Null))]);
    let start = out.len();
    match (kind, cell) {
        (_, C::Null) => (),
        (T::Int2, C::Int2(x)) => out.extend(x.to_be_bytes()),
        (T::Int4, C::Int4(x)) | (T::Date, C::Date(x)) => out.extend(x.to_be_bytes()),
        (T::Bigint, C::Bigint(x))
        | (T::Timestamp, C::Timestamp(x))
        | (T::Timestamptz, C::Timestamptz(x)) => out.extend(x.to_be_bytes()),
        (T::Real, C::Real(x)) if x.is_finite() => out.extend(x.to_be_bytes()),
        (T::Double, C::Double(x)) if x.is_finite() => out.extend(x.to_be_bytes()),
        (T::Numeric { precision, scale }, C::Numeric { units, scale: s })
            if scale == *s && units.unsigned_abs() < 10_u64.pow(precision.into()) =>
        {
            out.extend(u16::from(scale).to_be_bytes());
            out.extend(i128::from(*units).to_be_bytes());
        }
        (T::Uuid, C::Uuid(uuid)) => out.extend(uuid),
        (T::Text, C::Text(s)) | (T::Json, C::Json(s)) => {
            bytes(out, s.as_bytes())?;
            return Ok(s.len());
        }
        (T::Bytea, C::Bytea(b)) => {
            bytes(out, b)?;
            return Ok(b.len());
        }
        (T::Jsonb, C::Jsonb(s)) => {
            let canonical = jsonb::canonical(s)?;
            bytes(out, canonical.as_bytes())?;
            return Ok(canonical.len());
        }
        (T::Int4Array, C::Int4Array(items)) => {
            length(out, items.len())?;
            for item in items {
                out.push(u8::from(item.is_some()));
                if let Some(x) = item {
                    out.extend(x.to_be_bytes());
                }
            }
            return Ok(out.len() - start - 4 - items.len());
        }
        (T::TextArray, C::TextArray(items)) => {
            length(out, items.len())?;
            let mut size = 0;
            for item in items {
                out.push(u8::from(item.is_some()));
                if let Some(x) = item {
                    bytes(out, x.as_bytes())?;
                    size += x.len();
                }
            }
            return Ok(size);
        }
        _ => return Err("type_or_domain"),
    }
    Ok(out.len() - start)
}

#[derive(Default, Serialize, Debug, PartialEq, Eq)]
struct Statistics {
    nulls: u32,
    logical_bytes: u64,
    min_bytes: Option<usize>,
    max_bytes: Option<usize>,
    empty: u32,
    at_least_1_kib: u32,
    elements: u64,
    null_elements: u64,
}

impl Statistics {
    fn observe(&mut self, cell: &C, size: usize) {
        // At most i32::MAX rows of at most 4 MiB each, 4096 elements per list.
        let (elements, missing) = match cell {
            C::Null => {
                self.nulls += 1;
                return;
            }
            C::Int4Array(v) => (v.len(), v.iter().filter(|x| x.is_none()).count()),
            C::TextArray(v) => (v.len(), v.iter().filter(|x| x.is_none()).count()),
            _ => (0, 0),
        };
        self.elements += elements as u64;
        self.null_elements += missing as u64;
        self.logical_bytes += size as u64;
        self.min_bytes = Some(self.min_bytes.unwrap_or(size).min(size));
        self.max_bytes = Some(self.max_bytes.unwrap_or(size).max(size));
        self.empty += u32::from(size == 0 && elements == 0);
        self.at_least_1_kib += u32::from(size >= 1024);
    }
}

#[derive(Serialize, Debug, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
#[serde(untagged)]
enum Key {
    Integer(i64),
    Uuid([u8; 16]),
}

/// Logical evidence from a complete [`Comparison::finish`]. A caller with
/// exclusive access can check the proof but cannot rewrite its digests.
///
/// ```
/// use etl_performance::workloads::{Variant, logical::Proof};
/// fn check(proof: &mut Proof, variant: &Variant) -> bool {
///     proof.matches(variant)
/// }
/// ```
///
/// ```compile_fail,E0616
/// use etl_performance::workloads::{Variant, logical::Proof};
/// fn check(proof: &mut Proof, variant: &Variant) -> bool {
///     proof.expected_sha256.clear();
///     proof.observed_sha256.clear();
///     proof.matches(variant)
/// }
/// ```
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct Proof {
    encoding_version: u16,
    variant_id: String,
    input_sha256: Digest256,
    recipe_sha256: Digest256,
    schema_sha256: Digest256,
    rows: u32,
    first_key: Key,
    last_key: Key,
    key_sum: Option<String>,
    columns: Vec<Statistics>,
    logical_bytes: u64,
    canonical_bytes: u64,
    expected_sha256: String,
    observed_sha256: String,
}

fn schema(v: &Variant) -> Digest256 {
    let columns = v
        .columns()
        .iter()
        .map(|c| (&c.name, c.kind, c.nullable, c.primary_key))
        .collect::<Vec<_>>();
    super::fingerprint("ordered-schema", &columns)
}

impl Proof {
    pub(crate) fn encoding_version(&self) -> u16 {
        self.encoding_version
    }

    pub(crate) fn rows(&self) -> u32 {
        self.rows
    }

    pub(crate) fn expected_sha256(&self) -> &str {
        &self.expected_sha256
    }

    pub(crate) fn observed_sha256(&self) -> &str {
        &self.observed_sha256
    }

    /// Check the logical binding independently of selection order. This says
    /// nothing about an external report's origin, a live database or release.
    pub fn matches(&self, v: &Variant) -> bool {
        self.encoding_version == ENCODING_VERSION
            && self.variant_id == v.id()
            && &self.input_sha256 == v.input_sha256()
            && self.rows == v.rows()
            && &self.recipe_sha256 == v.origin().recipe_sha256()
            && self.schema_sha256 == schema(v)
            && self.expected_sha256 == self.observed_sha256
    }
}

#[derive(Serialize, Debug, PartialEq, Eq, Clone)]
pub struct Difference {
    pub position: u32,
    pub column: Option<String>,
    pub category: &'static str,
    pub element: Option<usize>,
}

pub struct Comparison<'v> {
    variant: &'v Variant,
    count: u32,
    failure: Option<Difference>,
    first: Option<Key>,
    last: Option<Key>,
    sum: Option<i128>,
    columns: Vec<Statistics>,
    expected: Sha256,
    observed: Sha256,
    canonical_bytes: u64,
    left: Vec<u8>,
    right: Vec<u8>,
}

impl<'v> Comparison<'v> {
    pub fn new(variant: &'v Variant) -> Self {
        Self {
            variant,
            count: 0,
            failure: None,
            first: None,
            last: None,
            sum: None,
            columns: variant
                .columns()
                .iter()
                .map(|_| Statistics::default())
                .collect(),
            expected: Sha256::new(),
            observed: Sha256::new(),
            canonical_bytes: 0,
            left: Vec::new(),
            right: Vec::new(),
        }
    }

    pub(crate) fn difference(&self, index: usize, category: &'static str) -> Difference {
        Difference {
            position: self.count + 1,
            column: self.variant.columns().get(index).map(|c| c.name.clone()),
            category,
            element: None,
        }
    }

    /// Abort the comparison on the first error. No prefix is a proof.
    pub fn row(&mut self, observed: &[C]) -> Result<(), Difference> {
        if let Some(first) = &self.failure {
            return Err(first.clone());
        }
        self.compare(observed)
            .inspect_err(|d| self.failure = Some(d.clone()))
    }

    fn compare(&mut self, observed: &[C]) -> Result<(), Difference> {
        let v = self.variant;
        let width = v.columns().len();
        if self.count >= v.rows() {
            return Err(self.difference(width, "extra_row"));
        }
        if observed.len() != width {
            return Err(self.difference(width, "column_count"));
        }
        let expected = v
            .row(self.count + 1)
            .map_err(|_| self.difference(width, "oracle"))?;
        let prefix = (width as u16).to_be_bytes();
        self.expected.update(prefix);
        self.observed.update(prefix);
        self.canonical_bytes += 2;
        for (i, ((column, a), b)) in v.columns().iter().zip(&expected).zip(observed).enumerate() {
            if column.primary_key {
                let key = match b {
                    C::Bigint(x) => Key::Integer(*x),
                    C::Uuid(x) => Key::Uuid(*x),
                    _ => return Err(self.difference(i, "key_type")),
                };
                if self.last.is_some_and(|last| last >= key) {
                    return Err(self.difference(i, "key_order"));
                }
                if a != b {
                    return Err(self.difference(i, "key_position"));
                }
                self.first.get_or_insert(key);
                self.last = Some(key);
                if let Key::Integer(x) = key {
                    *self.sum.get_or_insert(0) += i128::from(x);
                }
            }
            self.left.clear();
            self.right.clear();
            encode(&mut self.left, column.kind, a).map_err(|e| self.difference(i, e))?;
            let size =
                encode(&mut self.right, column.kind, b).map_err(|e| self.difference(i, e))?;
            if self.left != self.right || (column.kind != T::Jsonb && a != b) {
                let mut diff = self.difference(i, "value");
                match (a, b) {
                    (C::Null, _) | (_, C::Null) => diff.category = "presence",
                    (C::Int4Array(x), C::Int4Array(y)) => diff.element = offset(x, y),
                    (C::TextArray(x), C::TextArray(y)) => diff.element = offset(x, y),
                    _ if self.left.len() != self.right.len() => diff.category = "length",
                    _ => (),
                }
                return Err(diff);
            }
            self.expected.update(&self.left);
            self.observed.update(&self.right);
            self.canonical_bytes += self.right.len() as u64;
            self.columns[i].observe(b, size);
        }
        self.count += 1;
        Ok(())
    }

    pub fn finish(self) -> Result<Proof, Difference> {
        if let Some(first) = self.failure {
            return Err(first);
        }
        let v = self.variant;
        let failure = self.difference(v.columns().len(), "row_count");
        if self.count != v.rows() {
            return Err(failure);
        }
        let (Some(first_key), Some(last_key)) = (self.first, self.last) else {
            return Err(self.difference(v.columns().len(), "key_missing"));
        };
        let mismatch = self.difference(v.columns().len(), "digest");
        let expected_sha256 = format!("{:x}", self.expected.finalize());
        let observed_sha256 = format!("{:x}", self.observed.finalize());
        if expected_sha256 != observed_sha256 {
            return Err(mismatch);
        }
        Ok(Proof {
            encoding_version: ENCODING_VERSION,
            variant_id: v.id().to_owned(),
            input_sha256: v.input_sha256().clone(),
            recipe_sha256: v.origin().recipe_sha256().clone(),
            schema_sha256: schema(v),
            rows: self.count,
            first_key,
            last_key,
            key_sum: self.sum.map(|s| s.to_string()),
            logical_bytes: self.columns.iter().map(|s| s.logical_bytes).sum(),
            columns: self.columns,
            canonical_bytes: self.canonical_bytes,
            expected_sha256,
            observed_sha256,
        })
    }
}

fn offset<T: PartialEq>(x: &[T], y: &[T]) -> Option<usize> {
    Some(
        x.iter()
            .zip(y)
            .position(|(a, b)| a != b)
            .unwrap_or(x.len().min(y.len())),
    )
}

#[cfg(test)]
mod tests;
