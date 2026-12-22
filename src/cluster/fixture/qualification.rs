//! Opt-in checks on disposable PG18 clusters. These bounded samples are not a digest.
use super::*;
use crate::{
    config::{Config, Overrides},
    plan::Scale,
    workloads::{Cell, DataType as T, Rule, Source},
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

// Independent stream-1 witnesses. Check the effective domain before acquiring
// a lease, then compare the same cell in PostgreSQL, the oracle and this table.
struct Vector {
    column: usize,
    position: u32,
    value: Value,
}

fn vectors(v: &Variant) -> Vec<Vector> {
    let (name, kind, min, max, cases) = match v.name() {
        "edges" => (
            "large",
            T::Bigint,
            i64::MIN,
            (1_i64 << 62) - 1,
            vec![
                (2, json!(-6_717_327_568_263_160_315_i64)),
                // Blocks 0, 1 and 2 are all above the acceptance threshold.
                (22, json!(-2_276_817_421_885_685_432_i64)),
            ],
        ),
        "decimals" => (
            "balance",
            T::Numeric {
                precision: 18,
                scale: 6,
            },
            -999_999_999_999_999_999,
            999_999_999_999_999_999,
            vec![(38, json!(-270_185_615_826_357_499_i64))],
        ),
        "floats" => (
            "double_value",
            T::Double,
            -(1_i64 << 53),
            1_i64 << 53,
            vec![(423, json!("c27ffea373bc1620"))],
        ),
        _ => return vec![],
    };
    assert_eq!((v.origin().generator_version, v.seed()), (2, Some(42)));
    let column = v.columns().iter().position(|c| c.name == name).unwrap();
    let c = &v.columns()[column];
    assert_eq!((c.kind, c.null_ppm), (kind, 0));
    assert_eq!(c.rule, Rule::Uniform { min, max });
    cases
        .into_iter()
        .map(|(position, value)| Vector {
            column,
            position,
            value,
        })
        .collect()
}

fn sample_positions(n: u32, vectors: &[Vector]) -> Vec<u32> {
    let mut positions = BTreeSet::from([1, 2, 3, 7, 12, 38, 1000, n]);
    positions.extend(vectors.iter().map(|v| v.position));
    positions.into_iter().filter(|&i| i <= n).collect()
}

#[test]
fn sample_positions_are_ordered_unique_and_in_range() {
    assert_eq!(sample_positions(1, &[]), [1]);
    assert_eq!(sample_positions(7, &[]), [1, 2, 3, 7]);
    assert_eq!(sample_positions(8, &[]), [1, 2, 3, 7, 8]);
    assert_eq!(sample_positions(1000, &[]), [1, 2, 3, 7, 12, 38, 1000]);
}

fn samples(live: Live<'_>, v: &Variant, vectors: &[Vector]) -> Result<Catalog> {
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
    let positions = sample_positions(v.rows(), vectors);
    let filter = positions
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let query = format!(
        "SELECT json_build_array((SELECT count(*) FROM public.fixture),
        (SELECT jsonb_agg(jsonb_build_array({columns}) ORDER BY pos)
        FROM (SELECT *, row_number() OVER (ORDER BY {}) AS pos FROM public.fixture) s
        WHERE pos IN ({filter})));\n",
        compiler::quote(v.sort_key())
    );
    let response = live.session.exchange(Command(&query))?;
    let actual: Value = serde_json::from_slice(&response).map_err(|_| Fault::Fixture)?;
    let mut rows = Vec::new();
    for &i in &positions {
        let row = v.row(i).map_err(|_| Fault::Fixture)?;
        rows.push(row.into_iter().map(expected).collect::<Vec<_>>());
    }
    for vector in vectors {
        let i = positions
            .binary_search(&vector.position)
            .map_err(|_| Fault::Fixture)?;
        let rust = &rows[i][vector.column];
        let pg = &actual[1][i][vector.column];
        eprintln!(
            "{}[{}] expected={} rust={rust} postgres={pg}",
            v.columns()[vector.column].name,
            vector.position,
            vector.value
        );
        if rust != &vector.value || pg != &vector.value {
            return Err(Fault::Fixture);
        }
    }
    eprintln!("{} count={} positions={positions:?}", v.name(), actual[0]);
    if actual != json!([v.rows(), rows]) {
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

fn lab(docker: bool, plan: &str) -> (PathBuf, Resolved) {
    let root = tempfile::tempdir().unwrap().keep();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    eprintln!("Retained qualification evidence in {}", root.display());
    let mut overrides = Overrides::default();
    let mut plan = plan.to_owned();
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
    (root, input)
}

fn qualify(docker: bool) {
    let (root, input) = lab(
        docker,
        "schema_version=1\netl_path='missing'\nrevision='HEAD'\noutput_root='unused'\nrows=1000\nwidths=[8]\n",
    );
    let edge = root.join("edges.toml");
    fs::write(&edge, EDGES).unwrap();
    let ticket = root.join("new.toml");
    fs::write(&ticket, tickets::TICKETS).unwrap();
    let mut paths = vec![
        PathBuf::from("suites/smoke.toml"),
        ticket,
        "workloads/reference/wide.toml".into(),
        "workloads/component/decimals.toml".into(),
        "workloads/component/floats.toml".into(),
        edge,
    ];
    if !docker {
        for stem in ["integers", "temporal", "arrays", "documents"] {
            paths.push(format!("workloads/component/{stem}.toml").into());
        }
        paths.extend([
            "workloads/reference/key-only.toml".into(),
            "workloads/application/saas.toml".into(),
            "matrices/text-fixed.toml".into(),
        ]);
    }
    let selections: Vec<_> = paths
        .iter()
        .map(|p| Selection::resolve(Source::File(p), Some(input.plan())).unwrap())
        .collect();
    let checked: Vec<_> = selections
        .iter()
        .map(|s| Preparation::compile(&input, s).unwrap())
        .collect();
    let mut exercised = BTreeSet::new();
    let mut runs = BTreeSet::new();
    let mut servers = BTreeSet::new();
    for prep in checked {
        for v in prep.selection.variants() {
            let program = prep.program(Some(v.id())).unwrap();
            let cases = vectors(v);
            let doc = qualify_one(&root, &program, &cases);
            for case in cases {
                exercised.insert((v.columns()[case.column].name.as_str(), case.position));
            }
            assert_eq!(doc["source"]["scale"], "smoke");
            let cluster = &doc["cluster"];
            assert!(runs.insert(cluster["run_id"].as_str().unwrap().to_string()));
            assert!(
                servers.insert(
                    cluster["server"]["system_identifier"]
                        .as_str()
                        .unwrap()
                        .to_string()
                )
            );
        }
    }
    assert_eq!(runs.len(), if docker { 10 } else { 18 });
    assert_eq!(
        exercised,
        BTreeSet::from([
            ("large", 2),
            ("large", 22),
            ("balance", 38),
            ("double_value", 423)
        ])
    );
}

fn qualify_one(root: &Path, program: &Program<'_>, cases: &[Vector]) -> Value {
    let v = program.description.variant;
    eprintln!("Preparing {} {}", v.name(), v.id());
    let report = program
        .prepare_with(&AtomicBool::new(false), |live, variant| {
            samples(live, variant, cases)
        })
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
    doc
}

#[test]
#[ignore = "requires LAB_PG_BINDIR and a trusted local PostgreSQL 18.7 installation"]
fn real_native_exploratory() {
    exploratory(false);
}

#[test]
#[ignore = "requires LAB_PG_DIGEST and the local Docker daemon"]
fn real_compose_exploratory() {
    exploratory(true);
}

fn exploratory(docker: bool) {
    // The full ID selects only the 10,000-row, 64-byte, zero-NULL coordinate.
    const ID: &str = "54172029e07fca441e7c5fbab952545c8f17fdfa612760f94956c668a68b1c8a";
    let (root, input) = lab(docker, include_str!("../../../plans/preview.toml"));
    assert_eq!(input.plan().experiment().dataset.scale, Scale::Exploratory);
    let grid = Selection::resolve(
        Source::File(Path::new("matrices/bytea-size-null.toml")),
        Some(input.plan()),
    )
    .unwrap();
    let checked = Preparation::compile(&input, &grid).unwrap();
    let program = checked.program(Some(ID)).unwrap();
    let v = program.description.variant;
    assert_eq!(
        (v.id(), v.rows(), v.rows_source()),
        (ID, 10_000, "matrix.rows")
    );
    let doc = qualify_one(&root, &program, &[]);
    assert_eq!(doc["source"]["scale"], "exploratory");
    assert_eq!(doc["source"]["plan_rows"], 1_000_000);
    assert_eq!(doc["source"]["variant"]["rows"], 10_000);
    assert_eq!(doc["source"]["candidates"], 48);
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
