//! Random access by logical position. No observed keys, transport encoding or mutable RNG.
use super::{
    Column, Content, DataType as T, Distribution, Rule, Variant,
    recipe::{JSON_HEAD, MILLION, json_min},
};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Null,
    Int2(i16),
    Int4(i32),
    Bigint(i64),
    Real(f32),
    Double(f64),
    Numeric { units: i64, scale: u8 },
    Text(String),
    Bytea(Vec<u8>),
    Uuid([u8; 16]),
    Date(i32),
    Timestamp(i64),
    Timestamptz(i64),
    Json(String),
    Jsonb(String),
    Int4Array(Vec<Option<i32>>),
    TextArray(Vec<Option<String>>),
}

impl Variant {
    pub fn row(&self, i: u32) -> Option<Vec<Cell>> {
        if !(1..=self.rows).contains(&i) {
            return None;
        }
        Some(
            self.columns
                .iter()
                .map(|column| {
                    Draw {
                        seed: self.seed.unwrap_or(0),
                        i,
                        column,
                    }
                    .cell()
                })
                .collect(),
        )
    }

    pub fn iter_rows(&self) -> impl Iterator<Item = Vec<Cell>> + '_ {
        (1..=self.rows).map(|i| self.row(i).expect("one-based position in range"))
    }
}

struct Draw<'a> {
    seed: u64,
    i: u32,
    column: &'a Column,
}

impl Draw<'_> {
    fn block(&self, stream: u8, index: u32) -> [u8; 32] {
        Sha256::new()
            .chain_update(b"etl-data-v1\0")
            .chain_update(self.seed.to_be_bytes())
            .chain_update(self.column.name.as_bytes())
            .chain_update([0, stream])
            .chain_update(self.i.to_be_bytes())
            .chain_update(index.to_be_bytes())
            .finalize()
            .into()
    }
    fn word(&self, stream: u8, index: u32) -> u64 {
        u64::from_be_bytes(self.block(stream, index)[..8].try_into().unwrap())
    }
    fn mask(&self, stream: u8, index: u32, ppm: u32) -> bool {
        ppm != 0 && self.word(stream, index) % u64::from(MILLION) < u64::from(ppm)
    }
    fn length(&self, lo: u32, hi: u32) -> u32 {
        if hi == lo {
            lo
        } else {
            lo + (self.word(2, 0) % u64::from(hi - lo + 1)) as u32
        }
    }
    fn bytes(&self, content: Content, n: u32, text: bool) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(n as usize);
        match content {
            Content::Repeated => bytes.resize(n as usize, b'x'),
            Content::Cyclic => bytes.extend((0..n).map(|j| b'a' + (j % 26) as u8)),
            Content::Dispersed => {
                const ALPHABET: &[u8] =
                    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
                for index in 0..n.div_ceil(32) {
                    let block = self.block(3, index);
                    for &b in &block[..(n - 32 * index).min(32) as usize] {
                        bytes.push(if text { ALPHABET[(b % 64) as usize] } else { b });
                    }
                }
            }
        }
        bytes
    }
    fn uuid(&self, suffix: u64) -> Cell {
        let prefix = Draw { i: 0, ..*self }.block(4, 0);
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&prefix[..8]);
        bytes[8..].copy_from_slice(&suffix.to_be_bytes());
        Cell::Uuid(bytes)
    }
    fn number(&self, n: i64) -> Cell {
        match self.column.kind {
            T::Int2 => Cell::Int2(n as i16),
            T::Int4 => Cell::Int4(n as i32),
            T::Bigint => Cell::Bigint(n),
            T::Real => Cell::Real(n as f32 / 256.0),
            T::Double => Cell::Double(n as f64 / 256.0),
            T::Numeric { scale, .. } => Cell::Numeric { units: n, scale },
            T::Date => Cell::Date(n as i32),
            T::Timestamp => Cell::Timestamp(n),
            T::Timestamptz => Cell::Timestamptz(n),
            _ => unreachable!("validated numeric or temporal domain"),
        }
    }

    fn cell(&self) -> Cell {
        if self.mask(0, 0, self.column.null_ppm) {
            return Cell::Null;
        }
        match &self.column.rule {
            Rule::Sequence { start, step } | Rule::TimeSequence { start, step } => self
                .number((i128::from(*start) + i128::from(*step) * i128::from(self.i - 1)) as i64),
            Rule::Constant { value } => self.number(*value),
            Rule::Uniform { min, max } => {
                // The full BIGINT domain has 2^64 points.
                let lo = i128::from(*min);
                self.number((lo + i128::from(self.word(1, 0)) % (i128::from(*max) - lo + 1)) as i64)
            }
            Rule::DeterministicUuid => self.uuid(self.i.into()),
            Rule::ForeignReference {
                cardinality,
                distribution,
            } => {
                let size = u64::from(*cardinality);
                let hot = size.div_ceil(5);
                let (offset, count) = match distribution {
                    Distribution::Uniform => (0, size),
                    Distribution::Hotspot if self.mask(5, 0, 800_000) => (0, hot),
                    Distribution::Hotspot => (hot, size - hot),
                };
                self.uuid(offset + 1 + self.word(1, 0) % count)
            }
            Rule::Choice { values, weights } => {
                let total = weights.iter().map(|&w| u64::from(w)).sum::<u64>();
                let mut index = self.word(1, 0) % total;
                for (value, &weight) in values.iter().zip(weights) {
                    if index < u64::from(weight) {
                        return Cell::Text(value.clone());
                    }
                    index -= u64::from(weight);
                }
                unreachable!("positive weights exhaust the interval")
            }
            Rule::VariableText {
                min_bytes,
                max_bytes,
                content,
            } => {
                let bytes = self.bytes(*content, self.length(*min_bytes, *max_bytes), true);
                Cell::Text(String::from_utf8(bytes).expect("ASCII alphabet"))
            }
            Rule::Binary {
                min_bytes,
                max_bytes,
                content,
            } => Cell::Bytea(self.bytes(*content, self.length(*min_bytes, *max_bytes), false)),
            Rule::NestedJson { depth, size_bytes } => {
                let mut json = String::with_capacity(*size_bytes as usize);
                for _ in 1..*depth {
                    json.push_str(r#"{"o":"#)
                }
                json.push_str(JSON_HEAD);
                json.extend(std::iter::repeat_n(
                    (b'a' + ((self.i - 1) % 26) as u8) as char,
                    (*size_bytes - json_min(*depth)) as usize,
                ));
                json.push('"');
                json.extend(std::iter::repeat_n('}', *depth as usize));
                if self.column.kind == T::Json {
                    Cell::Json(json)
                } else {
                    Cell::Jsonb(json)
                }
            }
            Rule::Array {
                min_length,
                max_length,
                element_null_ppm,
            } => {
                let values = (0..self.length(*min_length, *max_length))
                    .map(|j| (!self.mask(6, j, *element_null_ppm)).then_some(self.i + j));
                if self.column.kind == T::Int4Array {
                    Cell::Int4Array(values.map(|x| x.map(|n| n as i32)).collect())
                } else {
                    Cell::TextArray(values.map(|x| x.map(|n| format!("v{n}"))).collect())
                }
            }
        }
    }
}
