//! Opt-in checks on disposable PG18 clusters. These bounded samples are not a digest.
use super::*;
use crate::{
    config::{Config, Overrides},
    workloads::{Cell, DataType as T, Source},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, os::unix::fs::PermissionsExt};

#[path = "../../../tests/workloads/tickets.rs"]
mod tickets;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn expected(cell: Cell) -> Value {
    match cell {
        Cell::Null => Value::Null,
        Cell::Int2(x) => json!(x),
        Cell::Int4(x) | Cell::Date(x) => json!(x),
        Cell::Bigint(x)
        | Cell::Timestamp(x)
        | Cell::Timestamptz(x)
        | Cell::Numeric { units: x, .. } => json!(x),
        Cell::Real(x) => json!(hex(&x.to_be_bytes())),
        Cell::Double(x) => json!(hex(&x.to_be_bytes())),
        Cell::Text(x) | Cell::Json(x) => json!(x),
        Cell::Bytea(x) => json!(hex(&x)),
        Cell::Uuid(x) => json!(hex(&x)),
        Cell::Jsonb(x) => serde_json::from_str(&x).unwrap(),
        Cell::Int4Array(x) => json!(x),
        Cell::TextArray(x) => json!(x),
    }
}

fn samples(live: Live<'_>, v: &Variant) -> Result<Catalog> {
    let columns = v.columns().iter().map(|c| {
        let q = compiler::quote(&c.name);
        match c.kind {
            T::Real => format!("encode(float4send({q}),'hex')"),
            T::Double => format!("encode(float8send({q}),'hex')"),
            T::Numeric{scale,..} => format!("({q} * 1e{scale}::numeric)::bigint"),
            T::Date => format!("{q} - date '1970-01-01'"),
            T::Timestamp | T::Timestamptz => format!("(extract(epoch from {q}) * 1000000)::bigint"),
            T::Uuid => format!("encode(uuid_send({q}),'hex')"),
            T::Bytea => format!("encode({q},'hex')"),
            T::Json => format!("{q}::text"),
            T::Int4Array | T::TextArray => format!("CASE WHEN cardinality({q})>0 AND (array_ndims({q})<>1 OR array_lower({q},1)<>1) THEN NULL ELSE {q} END"),
            _ => q,
        }
    }).collect::<Vec<_>>().join(",");
    let positions = [1, 2, 3, 7, 12, 38, 1000];
    let query = format!(
        "SELECT json_build_array((SELECT count(*) FROM public.fixture),
        (SELECT jsonb_agg(jsonb_build_array({columns}) ORDER BY pos)
        FROM (SELECT *, row_number() OVER (ORDER BY {}) AS pos FROM public.fixture) s
        WHERE pos IN (1,2,3,7,12,38,1000)));\n",
        compiler::quote(v.sort_key())
    );
    let response = live.session.exchange(Command(&query))?;
    let actual: Value = serde_json::from_slice(&response).map_err(|_| Fault::Fixture)?;
    let rows = positions.map(|i| {
        v.row(i)
            .unwrap()
            .into_iter()
            .map(expected)
            .collect::<Vec<_>>()
    });
    if actual != json!([1000, rows]) {
        for (i, row) in rows.iter().enumerate() {
            if actual[1][i] != json!(row) {
                eprintln!("{} sample {} mismatch", v.id(), positions[i]);
                for (j, cell) in row.iter().enumerate() {
                    if *cell != actual[1][i][j] {
                        eprintln!("column {}", v.columns()[j].name);
                    }
                }
            }
        }
        return Err(Fault::Fixture);
    }
    live.finish()
}

#[test]
#[ignore = "requires LAB_PG_BINDIR and a trusted local PostgreSQL 18.7 installation"]
fn real_native() {
    qualify(false);
}

#[test]
#[ignore = "requires LAB_PG_DIGEST and the local Docker daemon"]
fn real_compose() {
    qualify(true);
}

fn qualify(docker: bool) {
    let root = tempfile::tempdir().unwrap().keep();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    eprintln!("Retained qualification evidence in {}", root.display());
    let mut overrides = Overrides::default();
    let mut plan = "schema_version=1\netl_path='missing'\nrevision='HEAD'\noutput_root='unused'\nrows=1000\nwidths=[8]\n".to_string();
    if docker {
        plan.push_str(&format!(
            "backend='docker'\nimage_digest='{}'\n",
            std::env::var("LAB_PG_DIGEST").unwrap()
        ));
    } else {
        overrides.pg_bindir = Some(std::env::var("LAB_PG_BINDIR").unwrap());
    }
    fs::write(root.join("plan.toml"), &plan).unwrap();
    let input = Config::parse(&plan)
        .unwrap()
        .resolve(&root, overrides)
        .unwrap();
    let ticket = root.join("new.toml");
    fs::write(&ticket, tickets::TICKETS).unwrap();
    let mut paths = vec![
        PathBuf::from("suites/smoke.toml"),
        ticket,
        "workloads/reference/wide.toml".into(),
    ];
    if !docker {
        for stem in [
            "integers",
            "decimals",
            "floats",
            "temporal",
            "arrays",
            "documents",
        ] {
            paths.push(format!("workloads/component/{stem}.toml").into());
        }
        paths.extend([
            "workloads/reference/key-only.toml".into(),
            "workloads/application/saas.toml".into(),
            "matrices/text-fixed.toml".into(),
        ]);
        let edge = root.join("edges.toml");
        fs::write(&edge, EDGES).unwrap();
        paths.push(edge);
    }
    let selections: Vec<_> = paths
        .iter()
        .map(|p| Selection::resolve(Source::File(p), Some(input.plan())).unwrap())
        .collect();
    let checked: Vec<_> = selections
        .iter()
        .map(|s| Preparation::compile(&input, s).unwrap())
        .collect();
    let mut runs = BTreeSet::new();
    let mut servers = BTreeSet::new();
    for prep in checked {
        for v in prep.selection.variants() {
            let program = prep.program(Some(v.id())).unwrap();
            eprintln!("Preparing {} {}", v.name(), v.id());
            let report = program
                .prepare_with(&AtomicBool::new(false), samples)
                .unwrap();
            let doc = serde_json::to_value(&report).unwrap();
            let cluster = &doc["cluster"];
            eprintln!(
                "{} {:?} {:?} {:?}",
                cluster["run_id"], report.stage, cluster["error"], cluster["cleanup"]
            );
            fs::write(
                root.join(format!("{}.json", v.id())),
                serde_json::to_vec_pretty(&doc).unwrap(),
            )
            .unwrap();
            assert!(report.cluster.passed, "{cluster}");
            assert_eq!(doc["certification"], "uncertified");
            assert_eq!(doc["source"]["variant"]["variant_id"], v.id());
            assert_eq!(
                doc["source"]["variant"]["input_sha256"],
                v.input_sha256().hex()
            );
            assert_eq!(doc["catalog"]["publication"]["name"], "bench_pub");
            assert_eq!(doc["catalog"]["slots"], 0);
            let storage = &doc["catalog"]["storage"];
            for k in [
                "heap_main_bytes",
                "index_bytes",
                "total_bytes",
                "heap_main_blocks",
            ] {
                assert!(storage[k].as_u64().unwrap() > 0);
            }
            assert!(runs.insert(cluster["run_id"].as_str().unwrap().to_string()));
            assert!(
                servers.insert(
                    cluster["server"]["system_identifier"]
                        .as_str()
                        .unwrap()
                        .to_string()
                )
            );
            assert_eq!(cluster["cleanup"], "released");
            let evidence = root.join(cluster["evidence"].as_str().unwrap());
            assert!(evidence.join("release.json").is_file());
            assert!(!evidence.join("work").exists());
            assert!(
                !Path::new("/tmp")
                    .join(format!(
                        ".etl-pg-{}-{}",
                        journal::uid(),
                        Digest256::of(root.as_os_str().as_encoded_bytes()).hex()
                    ))
                    .exists()
            );
        }
    }
    assert_eq!(runs.len(), if docker { 7 } else { 18 });
}

pub(super) const EDGES: &str = r#"format_version=1
[dataset]
name="edges"
version=1
family="component"
rows=1000
seed=42
[[dataset.columns]]
name="select"
type="TEXT"
generator="choice"
values=["é'\\\n\t; \" :name $HOME \\q"]
[[dataset.columns]]
name="order"
type="BIGINT"
primary_key=true
generator="sequence"
start=-9223372036854775808
step=10000000000000000
[[dataset.columns]]
name="large"
type="BIGINT"
generator="uniform"
min=-9223372036854775808
max=4611686018427387903
[[dataset.columns]]
name="empty"
type="INT4[]"
generator="array"
length=0
[[dataset.columns]]
name="missing"
type="text[]"
generator="array"
length=2
element_null_ratio=1
[[dataset.columns]]
name="absent"
type="JSON"
generator="nested_json"
size_bytes=32
depth=1
null_ratio=1
[[dataset.columns]]
name="far"
type="TIMESTAMPTZ"
generator="time_sequence"
start="9999-12-31T23:59:59.999999Z"
step_us=-1
[[dataset.columns]]
name="early"
type="TIMESTAMP"
generator="time_sequence"
start="0001-01-01T00:00:00.000001"
step_us=1
[[dataset.columns]]
name="fraction"
type="NUMERIC(18,18)"
generator="constant"
value="-0.999999999999999999"
[[dataset.columns]]
name="cyclic"
type="BYTEA"
generator="binary"
size_bytes=81
content="cyclic"
[[dataset.columns]]
name="zero"
type="BYTEA"
generator="binary"
size_bytes=0
[[dataset.columns]]
name="absent_list"
type="TEXT[]"
generator="array"
length=0
null_ratio=1
[[dataset.columns]]
name="small_seq"
type="INT2"
generator="sequence"
start=32767
step=-1
[[dataset.columns]]
name="small_fixed"
type="INT2"
generator="constant"
value=-32768
[[dataset.columns]]
name="int_draw"
type="INT4"
generator="uniform"
min=-2147483648
max=2147483647
[[dataset.columns]]
name="big_fixed"
type="BIGINT"
generator="constant"
value=-9223372036854775808
[[dataset.columns]]
name="fixed_real"
type="REAL"
generator="constant"
value=-16777216
[[dataset.columns]]
name="fixed_double"
type="DOUBLE PRECISION"
generator="constant"
value=9007199254740992
[[dataset.columns]]
name="repeated"
type="BYTEA"
generator="binary"
min_bytes=0
max_bytes=130
content="repeated"
[[dataset.columns]]
name="abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijk"
type="TEXT"
generator="variable_text"
size_bytes=83
content="cyclic"
"#;
