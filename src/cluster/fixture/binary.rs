//! PG18 binary COPY payloads. Lengths are checked before any field or list
//! allocation. Only the schema and size limits cross into this decoder.
use crate::workloads::{Cell, Column, DataType as T, Rule};
type Result<T> = std::result::Result<T, &'static str>;

pub(super) fn maximum(c: &Column) -> u64 {
    match c.kind {
        T::Int2 => 2,
        T::Int4 | T::Real | T::Date => 4,
        T::Bigint | T::Double | T::Timestamp | T::Timestamptz => 8,
        T::Uuid => 16,
        // Eight header bytes, at most six base-10000 digits for precision <= 18.
        T::Numeric { .. } => 20,
        _ => match &c.rule {
            Rule::VariableText { max_bytes, .. } | Rule::Binary { max_bytes, .. } => {
                u64::from(*max_bytes)
            }
            Rule::Choice { values, .. } => values.iter().map(String::len).max().unwrap() as u64,
            // JSONB sends version 1 and inserts spaces after colons and commas.
            Rule::NestedJson { size_bytes, depth } => {
                u64::from(*size_bytes)
                    + if c.kind == T::Jsonb {
                        u64::from(*depth) + 6
                    } else {
                        0
                    }
            }
            Rule::Array { max_length, .. } => {
                20 + u64::from(*max_length) * if c.kind == T::Int4Array { 8 } else { 15 }
            }
            _ => unreachable!("validated variable-width column"),
        },
    }
}

fn fixed<const N: usize>(data: &[u8]) -> Result<[u8; N]> {
    data.try_into().map_err(|_| "field_length")
}

fn string(data: &[u8]) -> Result<String> {
    std::str::from_utf8(data)
        .map(str::to_owned)
        .map_err(|_| "utf8")
}

pub(super) fn decode(c: &Column, data: &[u8]) -> Result<Cell> {
    Ok(match c.kind {
        T::Int2 => Cell::Int2(i16::from_be_bytes(fixed(data)?)),
        T::Int4 => Cell::Int4(i32::from_be_bytes(fixed(data)?)),
        T::Bigint => Cell::Bigint(i64::from_be_bytes(fixed(data)?)),
        T::Real => Cell::Real(f32::from_be_bytes(fixed(data)?)),
        T::Double => Cell::Double(f64::from_be_bytes(fixed(data)?)),
        T::Numeric { precision, scale } => numeric(data, precision, scale)?,
        T::Uuid => Cell::Uuid(fixed(data)?),
        T::Text => Cell::Text(string(data)?),
        T::Bytea => Cell::Bytea(data.to_vec()),
        T::Json => Cell::Json(string(data)?),
        T::Jsonb => Cell::Jsonb(string(data.strip_prefix(&[1]).ok_or("jsonb_version")?)?),
        T::Date => Cell::Date(
            i32::from_be_bytes(fixed(data)?)
                .checked_add(10_957)
                .ok_or("date_range")?,
        ),
        T::Timestamp | T::Timestamptz => {
            let n = i64::from_be_bytes(fixed(data)?)
                .checked_add(946_684_800_000_000)
                .ok_or("timestamp_range")?;
            if c.kind == T::Timestamp {
                Cell::Timestamp(n)
            } else {
                Cell::Timestamptz(n)
            }
        }
        T::Int4Array | T::TextArray => {
            let Rule::Array { max_length, .. } = c.rule else {
                return Err("array_type");
            };
            if c.kind == T::Int4Array {
                Cell::Int4Array(array(data, 23, max_length, |x| {
                    Ok(i32::from_be_bytes(fixed(x)?))
                })?)
            } else {
                Cell::TextArray(array(data, 25, max_length, |x| {
                    if x.len() <= 11 {
                        string(x)
                    } else {
                        Err("element_length")
                    }
                })?)
            }
        }
    })
}

struct Cursor<'a>(&'a [u8]);
impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n).ok_or("field_length")?;
        self.0 = rest;
        Ok(head)
    }
    fn short(&mut self) -> Result<i16> {
        Ok(i16::from_be_bytes(fixed(self.take(2)?)?))
    }
    fn int(&mut self) -> Result<i32> {
        Ok(i32::from_be_bytes(fixed(self.take(4)?)?))
    }
}

fn numeric(data: &[u8], precision: u8, scale: u8) -> Result<Cell> {
    let mut r = Cursor(data);
    let count = r.short()?;
    let weight = i32::from(r.short()?);
    let sign = r.short()?;
    if !(0..=6).contains(&count)
        || !(-5..=4).contains(&weight)
        || !matches!(sign, 0 | 0x4000)
        || r.short()? != i16::from(scale)
    {
        return Err("numeric_header");
    }
    let mut units = 0_i128;
    for i in 0..count {
        let digit = r.short()?;
        if !(0..10000).contains(&digit) {
            return Err("numeric_digit");
        }
        let exponent = 4 * (weight - i32::from(i)) + i32::from(scale);
        // No nonzero digit may extend past the declared scale.
        if !(-3..=17).contains(&exponent) {
            return Err("numeric_range");
        }
        let factor = 10_i128.pow(exponent.unsigned_abs());
        let d = i128::from(digit);
        units += if exponent >= 0 {
            d * factor
        } else if d % factor == 0 {
            d / factor
        } else {
            return Err("numeric_scale");
        };
    }
    if !r.0.is_empty() || units >= 10_i128.pow(precision.into()) {
        return Err("numeric_range");
    }
    Ok(Cell::Numeric {
        scale,
        units: if sign == 0 {
            units as i64
        } else {
            -(units as i64)
        },
    })
}

fn array<E>(
    data: &[u8],
    oid: i32,
    max: u32,
    decode: impl Fn(&[u8]) -> Result<E>,
) -> Result<Vec<Option<E>>> {
    let mut r = Cursor(data);
    let dimensions = r.int()?;
    let flags = r.int()?;
    if r.int()? != oid || !matches!(flags, 0 | 1) {
        return Err("array_header");
    }
    if dimensions == 0 && flags == 0 && r.0.is_empty() {
        return Ok(vec![]);
    }
    if dimensions != 1 {
        return Err("array_dimensions");
    }
    let length = r.int()?;
    if length <= 0 || length as u32 > max || length as usize > r.0.len() / 4 {
        return Err("array_length");
    }
    if r.int()? != 1 {
        return Err("array_lower_bound");
    }
    let mut result = Vec::with_capacity(length as usize);
    for _ in 0..length {
        result.push(match r.int()? {
            -1 if flags == 1 => None,
            n if n >= 0 => Some(decode(r.take(n as usize)?)?),
            _ => return Err("element_length"),
        });
    }
    if !r.0.is_empty() {
        return Err("array_trailing_bytes");
    }
    Ok(result)
}
