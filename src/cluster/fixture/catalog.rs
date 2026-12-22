use super::*;
use crate::workloads::{Column, DataType as T};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Catalog {
    database_oid: u32,
    slots: u64,
    schema: String,
    name: String,
    oid: u32,
    ordinary: bool,
    unique_name: bool,
    columns: Vec<Attribute>,
    primary_key: Vec<usize>,
    publication: Publication,
    storage: Storage,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Attribute {
    position: usize,
    name: String,
    kind: String,
    builtin: bool,
    typmod: i32,
    required: bool,
    dimensions: u8,
    element_oid: u32,
}

impl Attribute {
    fn matches(&self, position: usize, column: &Column) -> bool {
        // Built-in element OIDs and VARHDRSZ are part of the pinned PG18 catalog.
        let (kind, typmod, element) = match column.kind {
            T::Int2 => ("int2", -1, 0),
            T::Int4 => ("int4", -1, 0),
            T::Bigint => ("int8", -1, 0),
            T::Real => ("float4", -1, 0),
            T::Double => ("float8", -1, 0),
            T::Numeric { precision, scale } => (
                "numeric",
                4 + (i32::from(precision) << 16) + i32::from(scale),
                0,
            ),
            T::Text => ("text", -1, 0),
            T::Bytea => ("bytea", -1, 0),
            T::Uuid => ("uuid", -1, 0),
            T::Date => ("date", -1, 0),
            T::Timestamp => ("timestamp", -1, 0),
            T::Timestamptz => ("timestamptz", -1, 0),
            T::Json => ("json", -1, 0),
            T::Jsonb => ("jsonb", -1, 0),
            T::Int4Array => ("_int4", -1, 23),
            T::TextArray => ("_text", -1, 25),
        };
        self.builtin
            && self.position == position
            && self.name == column.name
            && self.kind == kind
            && self.typmod == typmod
            && self.required != column.nullable
            && self.element_oid == element
            && self.dimensions == u8::from(element != 0)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Publication {
    name: String,
    oid: u32,
    explicit: bool,
    unrestricted: bool,
    effective: Vec<Published>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Published {
    schema: String,
    name: String,
    columns: Vec<String>,
    unfiltered: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Storage {
    block_size: u64,
    heap_main_bytes: u64,
    heap_main_blocks: u64,
    index_bytes: u64,
    toast: Option<Toast>,
    total_bytes: u64,
    relpages: i32,
    reltuples: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Toast {
    heap_main_bytes: u64,
    index_bytes: u64,
}

impl Catalog {
    pub(super) fn check(
        &self,
        db: &sql::Database,
        v: &Variant,
        table: u32,
        publication: u32,
    ) -> Result<()> {
        if self.slots != 0 {
            return Err(Fault::Slots);
        }
        let p = &self.publication;
        let [published] = p.effective.as_slice() else {
            return Err(Fault::Catalog);
        };
        let key = v
            .columns()
            .iter()
            .position(|c| c.primary_key)
            .ok_or(Fault::Catalog)?
            + 1;
        if self.database_oid != db.oid
            || self.schema != "public"
            || self.name != "fixture"
            || self.oid != table
            || table == 0
            || !self.ordinary
            || !self.unique_name
            || self.primary_key != [key]
            || self.columns.len() != v.columns().len()
            || !self
                .columns
                .iter()
                .zip(v.columns())
                .enumerate()
                .all(|(i, (a, c))| a.matches(i + 1, c))
            || p.name != "bench_pub"
            || p.oid != publication
            || publication == 0
            || !p.explicit
            || !p.unrestricted
            || published.schema != self.schema
            || published.name != self.name
            || !published.unfiltered
            || !published
                .columns
                .iter()
                .eq(v.columns().iter().map(|c| &c.name))
            || self.storage.block_size != db.block_size
            || self.storage.heap_main_blocks.checked_mul(db.block_size)
                != Some(self.storage.heap_main_bytes)
            || self.storage.total_bytes < self.storage.heap_main_bytes
        {
            return Err(Fault::Catalog);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workloads::{Selection, Source};

    #[test]
    fn exact_numeric_scale_and_timestamp_family() {
        let s = Selection::resolve(
            Source::File(Path::new("workloads/application/ecommerce_orders.toml")),
            None,
        )
        .unwrap();
        let v = s.single(None).unwrap();
        for (i, kind, typmod) in [(2, "timestamptz", -1), (4, "numeric", 4 + (12 << 16) + 2)] {
            let column = &v.columns()[i];
            let mut field = Attribute {
                name: column.name.clone(),
                position: i + 1,
                kind: kind.into(),
                typmod,
                required: true,
                builtin: true,
                dimensions: 0,
                element_oid: 0,
            };
            assert!(field.matches(i + 1, column));
            if kind == "numeric" {
                field.typmod += 1;
            } else {
                field.kind = "timestamp".into();
            }
            assert!(!field.matches(i + 1, column));
        }
    }
}
