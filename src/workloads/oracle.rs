//! Random access by logical position. No observed keys, transport encoding or mutable RNG.
use super::{
    Column, Content, DataType as T, Distribution, Rule, Variant,
    recipe::{JSON_HEAD, MILLION, json_min},
};
use sha2::{Digest, Sha256};
use std::fmt;

// The block encoding is independent of the generator version used for identities.
const BLOCK_PREFIX: &[u8] = b"etl-data-v1\0";
const WORD_SPACE: u128 = 1u128 << 64;

#[derive(Debug, PartialEq, Eq)]
pub enum OracleError {
    PositionOutOfRange { position: u32, rows: u32 },
    UniformExhausted { position: u32, column: String },
}

impl fmt::Display for OracleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PositionOutOfRange { position, rows } => {
                write!(f, "row {position} outside 1..={rows}")
            }
            Self::UniformExhausted { position, column } => {
                write!(
                    f,
                    "row {position}, column {column}: uniform block counter exhausted"
                )
            }
        }
    }
}

impl std::error::Error for OracleError {}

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
    /// Generate one complete row or report the invalid position or exhausted draw.
    pub fn row(&self, i: u32) -> Result<Vec<Cell>, OracleError> {
        if !(1..=self.rows).contains(&i) {
            return Err(OracleError::PositionOutOfRange {
                position: i,
                rows: self.rows,
            });
        }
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
            .collect()
    }

    /// Propagate each item with `?`. Only the end of the position range signals EOF.
    pub fn iter_rows(&self) -> impl Iterator<Item = Result<Vec<Cell>, OracleError>> + '_ {
        (1..=self.rows).map(|i| self.row(i))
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
            .chain_update(BLOCK_PREFIX)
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

    // Keep only complete sets of residues. Both span and threshold can equal 2^64.
    fn uniform<const M: u128>(
        &self,
        min: i64,
        max: i64,
        words: impl IntoIterator<Item = u64>,
    ) -> Result<i64, OracleError> {
        let lo = i128::from(min);
        let span = (i128::from(max) - lo + 1) as u128;
        debug_assert!((1..=M).contains(&span));
        let threshold = M - M % span;
        for word in words {
            let w = u128::from(word);
            if w < threshold {
                return Ok((lo + (w % span) as i128) as i64);
            }
        }
        Err(OracleError::UniformExhausted {
            position: self.i,
            column: self.column.name.clone(),
        })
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

    fn cell(&self) -> Result<Cell, OracleError> {
        if self.mask(0, 0, self.column.null_ppm) {
            return Ok(Cell::Null);
        }
        Ok(match &self.column.rule {
            Rule::Sequence { start, step } | Rule::TimeSequence { start, step } => self
                .number((i128::from(*start) + i128::from(*step) * i128::from(self.i - 1)) as i64),
            Rule::Constant { value } => self.number(*value),
            Rule::Uniform { min, max } => {
                // Include the last legal index exactly once, without wrapping to zero.
                let words = (0..=u32::MAX).map(|index| self.word(1, index));
                self.number(self.uniform::<WORD_SPACE>(*min, *max, words)?)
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
                        return Ok(Cell::Text(value.clone()));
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
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn large() -> Column {
        Column {
            name: "large".into(),
            kind: T::Bigint,
            primary_key: false,
            nullable: false,
            null_ppm: 0,
            rule: Rule::Uniform {
                min: i64::MIN,
                max: (1 << 62) - 1,
            },
        }
    }

    #[test]
    fn singleton_power_of_two_and_full_bigint_accept_the_maximum_word() {
        let draw = Draw {
            seed: 42,
            i: 2,
            column: &large(),
        };
        for (min, max) in [(7, 7), (-8, 7), (i64::MIN, i64::MAX)] {
            assert_eq!(draw.uniform::<WORD_SPACE>(min, max, [0]), Ok(min));
            assert_eq!(draw.uniform::<WORD_SPACE>(min, max, [u64::MAX]), Ok(max));
        }
    }

    #[test]
    fn threshold_is_exclusive_and_retries_stop_at_first_acceptance() {
        let draw = Draw {
            seed: 42,
            i: 2,
            column: &large(),
        };
        // Seven signed values straddling zero. 2^64 mod 7 = 2.
        let threshold = u64::MAX - 1;
        assert_eq!(draw.uniform::<WORD_SPACE>(-3, 3, [threshold - 1]), Ok(3));
        let mut words = [threshold, u64::MAX, threshold, 10, 11].into_iter();
        assert_eq!(draw.uniform::<WORD_SPACE>(-3, 3, &mut words), Ok(0));
        assert_eq!(words.next(), Some(11));
    }

    #[test]
    fn last_block_is_usable_and_exhaustion_is_an_error() {
        let draw = Draw {
            seed: 42,
            i: 2,
            column: &large(),
        };
        let last = (u32::MAX - 1)..=u32::MAX;
        let words = last
            .clone()
            .map(|index| if index == u32::MAX { 4 } else { u64::MAX });
        assert_eq!(draw.uniform::<WORD_SPACE>(-3, 3, words), Ok(1));
        assert_eq!(
            draw.uniform::<WORD_SPACE>(-3, 3, last.map(|_| u64::MAX)),
            Err(OracleError::UniformExhausted {
                position: 2,
                column: "large".into()
            })
        );
    }

    #[test]
    fn every_eight_bit_span_has_equal_accepted_preimage_counts() {
        let draw = Draw {
            seed: 42,
            i: 2,
            column: &large(),
        };
        for span in 1..=256 {
            let mut counts = vec![0; span];
            let mut rejected = 0;
            for word in 0..256 {
                // A one-word stream exposes each rejection in the production sampler.
                match draw.uniform::<256>(0, span as i64 - 1, [word]) {
                    Ok(value) => counts[value as usize] += 1,
                    Err(OracleError::UniformExhausted { .. }) => rejected += 1,
                    Err(other) => panic!("{other}"),
                }
            }
            assert_eq!(rejected, 256 % span);
            assert_eq!(counts, vec![256 / span; span]);
        }
    }

    #[test]
    fn stream_one_keeps_v1_block_bytes_and_uses_the_next_index() {
        let draw = Draw {
            seed: 42,
            i: 2,
            column: &large(),
        };
        assert_eq!(draw.word(1, 0), 14_424_974_795_957_159_984);
        assert_eq!(draw.word(1, 1), 2_506_044_468_591_615_493);
        assert_eq!(draw.cell(), Ok(Cell::Bigint(-6_717_327_568_263_160_315)));

        let balance = Draw {
            seed: 42,
            i: 38,
            column: &Column {
                name: "balance".into(),
                kind: T::Numeric {
                    precision: 18,
                    scale: 6,
                },
                rule: Rule::Uniform {
                    min: -999_999_999_999_999_999,
                    max: 999_999_999_999_999_999,
                },
                ..large()
            },
        };
        assert_eq!(balance.word(1, 0), 18_094_722_473_458_139_531);
        assert_eq!(balance.word(1, 1), 4_729_814_384_173_642_498);
        assert_eq!(
            balance.cell(),
            Ok(Cell::Numeric {
                units: -270_185_615_826_357_499,
                scale: 6
            })
        );
    }
}
