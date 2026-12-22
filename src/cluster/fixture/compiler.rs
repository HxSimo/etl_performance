//! Translate one immutable generator-v2 input. No file reads or oracle calls.
use crate::workloads::{Column, Content, DataType as T, Distribution, Rule, Variant};
use std::fmt::Write;

pub(super) const MAX_SQL: usize = 256 * 1024;

pub(super) fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

// Hex is inert both in the SQL lexer and in psql's command/variable scanner.
fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(out, "{b:02x}").unwrap();
    }
    out
}

fn literal(s: &str) -> String {
    format!("convert_from(decode('{}','hex'),'UTF8')", hex(s.as_bytes()))
}

fn sql_type(t: T) -> String {
    match t {
        T::Int2 => "INT2",
        T::Int4 => "INT4",
        T::Bigint => "BIGINT",
        T::Real => "REAL",
        T::Double => "DOUBLE PRECISION",
        T::Numeric { precision, scale } => return format!("NUMERIC({precision},{scale})"),
        T::Text => "TEXT",
        T::Bytea => "BYTEA",
        T::Uuid => "UUID",
        T::Date => "DATE",
        T::Timestamp => "TIMESTAMP",
        T::Timestamptz => "TIMESTAMPTZ",
        T::Json => "JSON",
        T::Jsonb => "JSONB",
        T::Int4Array => "INT4[]",
        T::TextArray => "TEXT[]",
    }
    .into()
}

pub(super) fn render(v: &Variant) -> Result<String, String> {
    let mut definitions = Vec::new();
    let mut names = Vec::new();
    let mut projection = Vec::new();
    for c in v.columns() {
        let name = quote(&c.name);
        let ty = sql_type(c.kind);
        let constraint = if c.primary_key {
            " PRIMARY KEY"
        } else if c.nullable {
            ""
        } else {
            " NOT NULL"
        };
        definitions.push(format!("{name} {ty}{constraint}"));
        names.push(name);
        let generator = Generator::new(v.seed().unwrap_or(0), c);
        let value = generator
            .value(c)
            .map_err(|e| format!("columns.{}: {e}", c.name))?;
        let typed = format!("({value})::{ty}");
        projection.push(if c.null_ppm == 0 {
            typed
        } else {
            let mask = generator.mask(0, "0", c.null_ppm);
            format!("CASE WHEN {mask} THEN NULL::{ty} ELSE {typed} END")
        });
    }
    let sql = format!(
        "BEGIN;\nCREATE TABLE public.fixture (\n  {}\n);\nINSERT INTO public.fixture ({})\nSELECT\n  {}\nFROM generate_series(1, {}) AS src(i)\nORDER BY src.i;\nCOMMIT;\n",
        definitions.join(",\n  "),
        names.join(", "),
        projection.join(",\n  "),
        v.rows()
    );
    check_size(sql)
}

fn check_size(sql: String) -> Result<String, String> {
    if sql.len() > MAX_SQL {
        return Err(format!("load SQL is {} bytes, limit {MAX_SQL}", sql.len()));
    }
    Ok(sql)
}

struct Generator {
    prefix: String,
}

impl Generator {
    fn new(seed: u64, c: &Column) -> Self {
        Self {
            prefix: format!(
                "{}{:016x}{}00",
                hex(b"etl-data-v1\0"),
                seed,
                hex(c.name.as_bytes())
            ),
        }
    }

    fn block(&self, stream: u8, index: &str) -> String {
        let row = if stream == 4 { "0" } else { "src.i" };
        // Slice the low four bytes of a positive int8 to include all u32 indices.
        format!(
            "sha256(decode('{}{:02x}','hex') || int4send({row}) || substr(int8send(({index})::bigint),5))",
            self.prefix, stream
        )
    }

    fn word(&self, stream: u8, index: &str) -> String {
        let hash = self.block(stream, index);
        // bit(64) -> bigint is signed. Lift to numeric before adding 2^64.
        format!(
            "mod(('x'||left(encode({hash},'hex'),16))::bit(64)::bigint::numeric + 18446744073709551616,18446744073709551616)"
        )
    }

    fn mask(&self, stream: u8, index: &str, ppm: u32) -> String {
        format!("mod({},1000000) < {ppm}", self.word(stream, index))
    }

    fn length(&self, lo: u32, hi: u32) -> String {
        if lo == hi {
            lo.to_string()
        } else {
            format!("({lo} + mod({},{})::int)", self.word(2, "0"), hi - lo + 1)
        }
    }

    fn uniform(&self, name: &str, min: i64, max: i64) -> String {
        let span = i128::from(max) - i128::from(min) + 1;
        let space = 1_i128 << 64;
        let threshold = space - space % span;
        let first = self.word(1, "0");
        if threshold == space {
            return format!("({min}::numeric + mod({first},{span}))");
        }
        let next = self.word(1, "k+1");
        // A terminal rejection raises a conversion error containing the
        // position and column, even for nullable cells. Never wrap or drop it.
        let error = literal(&format!("UniformExhausted columns.{name} row "));
        format!(
            "(WITH RECURSIVE draw(k,w) AS (
          SELECT 0::bigint, {first}
          UNION ALL SELECT k+1, {next} FROM draw WHERE w >= {threshold} AND k < 4294967295
        ) SELECT CASE WHEN w < {threshold} THEN {min}::numeric + mod(w,{span})
          ELSE ({error} || src.i::text)::numeric END
          FROM draw WHERE w < {threshold} OR k = 4294967295)"
        )
    }

    fn uuid(&self, suffix: &str) -> String {
        format!(
            "encode(substr({},1,8) || int8send(({suffix})::bigint),'hex')",
            self.block(4, "0")
        )
    }

    fn bytes(&self, n: String, content: Content, text: bool) -> String {
        let ascii = match content {
            Content::Repeated => format!("repeat('x',{n})"),
            Content::Cyclic => {
                format!("left(repeat('abcdefghijklmnopqrstuvwxyz',({n}+25)/26),{n})")
            }
            Content::Dispersed => {
                let block = self.block(3, "b");
                let (piece, empty) = if text {
                    // Materialize a block once before indexing its 32 bytes.
                    (format!("(SELECT string_agg(substr('ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/',1+get_byte(h,p)%64,1),'' ORDER BY p)
                      FROM (SELECT {block} AS h OFFSET 0) AS hash CROSS JOIN generate_series(0,31) AS part(p))"), "''::text")
                } else {
                    (block, "''::bytea")
                };
                return format!(
                    "(SELECT substr(coalesce(string_agg({piece},{empty} ORDER BY b),{empty}),1,{n})
                  FROM generate_series(0,({n}+31)/32-1) AS blocks(b))"
                );
            }
        };
        if text {
            ascii
        } else {
            format!("convert_to({ascii},'UTF8')")
        }
    }

    fn value(&self, c: &Column) -> Result<String, &'static str> {
        let sequence =
            |start, step| format!("(({start})::numeric + (src.i-1)::numeric * ({step})::numeric)");
        Ok(match &c.rule {
            Rule::Sequence { start, step } => sequence(*start, *step),
            Rule::Constant { .. } | Rule::Uniform { .. } => {
                let units = match c.rule {
                    Rule::Constant { value } => format!("({value})::numeric"),
                    Rule::Uniform { min, max } => self.uniform(&c.name, min, max),
                    _ => unreachable!(),
                };
                match c.kind {
                    T::Real | T::Double => {
                        format!("({units})::double precision / 256::double precision")
                    }
                    T::Numeric { scale, .. } => format!("({units}) * 1e-{scale}::numeric"),
                    T::Int2 | T::Int4 | T::Bigint => units,
                    _ => return Err("unsupported numeric type"),
                }
            }
            Rule::DeterministicUuid => self.uuid("src.i"),
            Rule::ForeignReference {
                cardinality,
                distribution,
            } => {
                let w = self.word(1, "0");
                let hot = cardinality.div_ceil(5);
                let suffix = match distribution {
                    Distribution::Uniform => format!("1 + mod({w},{cardinality})"),
                    Distribution::Hotspot => format!(
                        "CASE WHEN {} THEN 1 + mod({w},{hot}) ELSE {} + mod({w},{}) END",
                        self.mask(5, "0", 800000),
                        hot + 1,
                        cardinality - hot
                    ),
                };
                self.uuid(&suffix)
            }
            Rule::Choice { values, weights } => {
                let mut end = 0_u64;
                let mut cases = String::new();
                for (value, weight) in values.iter().zip(weights) {
                    end += u64::from(*weight);
                    write!(cases, " WHEN pick < {end} THEN {}", literal(value)).unwrap();
                }
                format!(
                    "(SELECT CASE{cases} END FROM (SELECT mod({},{end}) AS pick OFFSET 0) AS choice)",
                    self.word(1, "0")
                )
            }
            Rule::VariableText {
                min_bytes,
                max_bytes,
                content,
            }
            | Rule::Binary {
                min_bytes,
                max_bytes,
                content,
            } => self.bytes(
                self.length(*min_bytes, *max_bytes),
                *content,
                c.kind == T::Text,
            ),
            Rule::NestedJson { depth, size_bytes } => {
                let head =
                    r#"{"o":"#.repeat((*depth - 1) as usize) + r#"{"v":[null,true,1,"x"],"pad":""#;
                let tail = format!("\"{}", "}".repeat(*depth as usize));
                let pad = *size_bytes as usize - head.len() - tail.len();
                format!(
                    "{} || repeat(chr(97+(src.i-1)%26),{pad}) || {}",
                    literal(&head),
                    literal(&tail)
                )
            }
            Rule::TimeSequence { start, step } => {
                let n = sequence(*start, *step);
                if c.kind == T::Date {
                    format!("date '1970-01-01' + {n}::int")
                } else {
                    // Both interval multipliers fit the exact integer range of float8.
                    let time = format!(
                        "timestamp '1970-01-01' + div({n},86400000000)::int * interval '1 day' + mod({n},86400000000)::bigint * interval '1 microsecond'"
                    );
                    if c.kind == T::Timestamptz {
                        format!("({time}) AT TIME ZONE 'UTC'")
                    } else {
                        time
                    }
                }
            }
            Rule::Array {
                min_length,
                max_length,
                element_null_ppm,
            } => {
                let n = self.length(*min_length, *max_length);
                let mut item = match c.kind {
                    T::Int4Array => "(src.i+j)::int4".to_owned(),
                    T::TextArray => "'v' || (src.i::bigint+j)::text".to_owned(),
                    _ => return Err("unsupported element type"),
                };
                if *element_null_ppm > 0 {
                    item = format!(
                        "CASE WHEN {} THEN NULL ELSE {item} END",
                        self.mask(6, "j", *element_null_ppm)
                    );
                }
                format!(
                    "ARRAY(SELECT {item} FROM generate_series(0,{n}-1) AS elements(j) ORDER BY j)"
                )
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_script_size_limit() {
        assert!(check_size("x".repeat(MAX_SQL)).is_ok());
        assert!(check_size("x".repeat(MAX_SQL + 1)).is_err());
    }
}
