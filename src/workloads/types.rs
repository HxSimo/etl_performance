//! Scalar domains and exact conversions shared by validation and the oracle.
use super::Result;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum DataType {
    Int2,
    Int4,
    Bigint,
    Real,
    #[serde(rename = "DOUBLE PRECISION")]
    Double,
    Numeric {
        precision: u8,
        scale: u8,
    },
    Text,
    Bytea,
    Uuid,
    Date,
    Timestamp,
    Timestamptz,
    Json,
    Jsonb,
    #[serde(rename = "INT4[]")]
    Int4Array,
    #[serde(rename = "TEXT[]")]
    TextArray,
}

impl DataType {
    pub(super) fn parse(input: &str) -> Result<Self> {
        let name = input
            .split_ascii_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_uppercase();
        Ok(match name.as_str() {
            "INT2" => Self::Int2,
            "INT4" => Self::Int4,
            "BIGINT" => Self::Bigint,
            "REAL" => Self::Real,
            "DOUBLE PRECISION" => Self::Double,
            "TEXT" => Self::Text,
            "BYTEA" => Self::Bytea,
            "UUID" => Self::Uuid,
            "DATE" => Self::Date,
            "TIMESTAMP" => Self::Timestamp,
            "TIMESTAMPTZ" => Self::Timestamptz,
            "JSON" => Self::Json,
            "JSONB" => Self::Jsonb,
            "INT4[]" => Self::Int4Array,
            "TEXT[]" => Self::TextArray,
            _ => {
                let (p, s) = name
                    .strip_prefix("NUMERIC(")
                    .and_then(|n| n.strip_suffix(')'))
                    .and_then(|n| n.split_once(','))
                    .ok_or("type: unsupported SQL type")?;
                let number = |x: &str| {
                    x.trim()
                        .parse::<u8>()
                        .map_err(|_| "type: expected NUMERIC(p,s)")
                };
                let (precision, scale) = (number(p)?, number(s)?);
                if !(1..=18).contains(&precision) || scale > precision {
                    return Err(
                        "type: require 1 <= precision <= 18 and 0 <= scale <= precision".into(),
                    );
                }
                Self::Numeric { precision, scale }
            }
        })
    }

    pub(super) fn bounds(self) -> Option<(i64, i64)> {
        Some(match self {
            Self::Int2 => (i16::MIN.into(), i16::MAX.into()),
            Self::Int4 => (i32::MIN.into(), i32::MAX.into()),
            Self::Bigint => (i64::MIN, i64::MAX),
            Self::Real => (-(1 << 24), 1 << 24),
            Self::Double => (-(1 << 53), 1 << 53),
            Self::Numeric { precision, .. } => {
                let limit = 10_i64.pow(precision.into()) - 1;
                (-limit, limit)
            }
            _ => return None,
        })
    }
}

/// Parse decimal strings directly into signed units of 10^-scale.
pub(super) fn decimal(input: &str, scale: u8) -> Result<i64> {
    let bad = "expected an exact decimal string within the declared scale";
    let unsigned = input.strip_prefix('-').unwrap_or(input);
    let (whole, frac) = match unsigned.split_once('.') {
        Some((_, "")) => return Err(bad.into()),
        Some(pair) => pair,
        None => (unsigned, ""),
    };
    if whole.is_empty()
        || frac.len() > usize::from(scale)
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(bad.into());
    }
    let units = format!("{whole}{frac:0<width$}", width = usize::from(scale))
        .parse::<i64>()
        .map_err(|_| bad)?;
    Ok(if input.starts_with('-') {
        -units
    } else {
        units
    })
}

pub(super) const DAY_US: i64 = 86_400_000_000;
pub(super) const MIN_DAY: i64 = -719_162;
pub(super) const MAX_DAY: i64 = 2_932_896;

/// Gregorian years 0001..9999. Return Unix days or Unix microseconds.
pub(super) fn origin(kind: DataType, text: &str) -> Result<i64> {
    let bad =
        "expected YYYY-MM-DD or YYYY-MM-DDTHH:MM:SS[.ffffff] (Z required only for TIMESTAMPTZ)";
    if !text.is_ascii()
        || text.len() < 10
        || text.as_bytes()[4] != b'-'
        || text.as_bytes()[7] != b'-'
    {
        return Err(bad.into());
    }
    let digits = |s: &str| {
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad);
        }
        s.parse::<i64>().map_err(|_| bad)
    };
    let year = digits(&text[..4])?;
    let month = digits(&text[5..7])?;
    let day = digits(&text[8..10])?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let months = [
        31,
        28 + i64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if year == 0 || !(1..=12).contains(&month) || !(1..=months[month as usize - 1]).contains(&day) {
        return Err("invalid Gregorian date".into());
    }
    let y = year - 1;
    let days = MIN_DAY + y * 365 + y / 4 - y / 100
        + y / 400
        + months[..month as usize - 1].iter().sum::<i64>()
        + day
        - 1;
    if kind == DataType::Date {
        return (text.len() == 10).then_some(days).ok_or_else(|| bad.into());
    }
    let time = text[10..].strip_prefix('T').ok_or(bad)?;
    let time = if kind == DataType::Timestamptz {
        time.strip_suffix('Z').ok_or(bad)?
    } else {
        time
    };
    let (time, us) = match time.split_once('.') {
        Some((t, f)) if (1..=6).contains(&f.len()) => {
            (t, digits(f)? * 10_i64.pow(6 - f.len() as u32))
        }
        Some(_) => return Err(bad.into()),
        None => (time, 0),
    };
    if time.len() != 8 || time.as_bytes()[2] != b':' || time.as_bytes()[5] != b':' {
        return Err(bad.into());
    }
    let (h, m, s) = (
        digits(&time[..2])?,
        digits(&time[3..5])?,
        digits(&time[6..])?,
    );
    if h >= 24 || m >= 60 || s >= 60 {
        return Err("invalid time".into());
    }
    Ok(days * DAY_US + ((h * 60 + m) * 60 + s) * 1_000_000 + us)
}
