//! Opt-in checks on disposable PG18 clusters. Every run uses the production ordered reader.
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

// Keep the independent 1D.2 vectors. The ordered comparison checks every
// corresponding database cell in the same pass, without a second SQL reader.
fn witnesses(v: &Variant, vectors: &[Vector]) {
    for i in sample_positions(v.rows(), vectors) {
        let row = v.row(i).unwrap();
        for vector in vectors.iter().filter(|x| x.position == i) {
            assert_eq!(expected(row[vector.column].clone()), vector.value);
        }
    }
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
    let reordered = root.join("reordered.toml");
    let parts: Vec<_> = tickets::TICKETS.split("[[dataset.columns]]").collect();
    fs::write(
        &reordered,
        [parts[0], parts[3], parts[1], parts[2]]
            .join("[[dataset.columns]]")
            .replace("attachment", "proof")
            .replace("body", "message")
            .replace("support_tickets", "requests"),
    )
    .unwrap();
    let matrix = root.join("tickets-grid.toml");
    fs::write(&matrix, tickets::MATRIX).unwrap();
    let mut paths = vec![
        PathBuf::from("suites/smoke.toml"),
        ticket,
        reordered,
        matrix,
        "workloads/reference/heavy.toml".into(),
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
    let mut selections: Vec<_> = paths
        .iter()
        .map(|p| Selection::resolve(Source::File(p), Some(input.plan())).unwrap())
        .collect();
    // The smoke suite already contains the scalar and width 8.
    let suite_size = selections[0].variants().len();
    for width in [32, 128] {
        selections.push(
            Selection::resolve(Source::Width(width.try_into().unwrap()), Some(input.plan()))
                .unwrap(),
        );
    }
    let checked: Vec<_> = selections
        .iter()
        .map(|s| Preparation::compile(&input, s).unwrap())
        .collect();
    let mut planned = vec![];
    for (index, prep) in checked.iter().enumerate() {
        for v in prep.selection.variants() {
            if paths
                .get(index)
                .is_some_and(|p| p.ends_with("tickets-grid.toml"))
            {
                assert_eq!(prep.selection.variants().len(), 4);
                if !non_default(v) {
                    continue;
                }
            }
            let repetitions = if index == 0 || index >= paths.len() {
                2
            } else {
                1
            };
            for repetition in 1..=repetitions {
                planned.push((prep.program(Some(v.id())).unwrap(), repetition));
            }
        }
    }
    let schedule: Vec<_> = planned
        .iter()
        .map(|(p, r)| {
            json!({
                "name":p.selected.name(), "variant_id":p.selected.id(), "repetition":r,
                "rows": p.selected.rows(), "coordinates":p.selected.coordinates(),
            })
        })
        .collect();
    eprintln!(
        "{} suite variants, {} cycles including supplements: {schedule:?}",
        suite_size,
        planned.len()
    );
    fs::write(
        root.join("schedule.json"),
        serde_json::to_vec_pretty(&schedule).unwrap(),
    )
    .unwrap();
    let mut exercised = BTreeSet::new();
    let mut runs = BTreeSet::new();
    let mut servers = BTreeSet::new();
    let mut stable = std::collections::BTreeMap::new();
    for (program, repetition) in planned {
        let v = program.selected;
        let cases = vectors(v);
        let doc = qualify_one(&root, &program, &cases, repetition);
        for case in cases {
            exercised.insert((v.columns()[case.column].name.as_str(), case.position));
        }
        let proof = json!([doc["validation"]["proof"], doc["source"]["load_sql_sha256"]]);
        if let Some(first) = stable.insert(v.id(), proof.clone()) {
            assert_eq!(first, proof);
        } else {
            assert_eq!(repetition, 1);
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
    assert_eq!(runs.len(), schedule.len());
    assert_eq!(runs.len() - stable.len(), suite_size + 2);
    assert_eq!(
        schedule
            .iter()
            .filter(|row| row["name"] == "support_tickets")
            .count(),
        2
    );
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

fn qualify_one(root: &Path, program: &Program<'_>, cases: &[Vector], repetition: u32) -> Value {
    let v = program.description.variant;
    eprintln!("Preparing {} {}", v.name(), v.id());
    witnesses(v, cases);
    let report = program.certify(&AtomicBool::new(false)).unwrap();
    let mut doc = serde_json::to_value(&report).unwrap();
    doc["repetition"] = json!(repetition);
    let cluster = &doc["cluster"];
    eprintln!(
        "{} {:?} {:?} {:?}",
        cluster["run_id"], report.stage, cluster["error"], cluster["cleanup"]
    );
    fs::write(
        root.join(format!("{}-{repetition}.json", v.id())),
        serde_json::to_vec_pretty(&doc).unwrap(),
    )
    .unwrap();
    assert!(report.cluster.passed, "{cluster}");
    assert_eq!(doc["certification"], "certified");
    assert!(report.passed() && report.data_validated && report.client_completed);
    assert!(report.validation.as_ref().unwrap().proof.matches(v));
    assert_eq!(cluster["benchmark_sample"], false);
    assert_eq!(cluster["server"]["database"]["fixture_absent"], true);
    assert_eq!(
        cluster["server"]["settings"]["server_version_num"],
        "180007"
    );
    assert_eq!(cluster["server"]["slots"], 0);
    assert!(cluster["server"]["proof"]["pid"].as_u64().unwrap() > 0);
    let released = cluster["released"].as_array().unwrap();
    for resource in ["child", "slots", "cluster", "directory"] {
        assert!(released.contains(&json!(resource)));
    }
    let port = cluster["loopback_port"].as_u64().unwrap();
    let endpoint = format!("0100007F:{port:04X}");
    assert!(
        !fs::read_to_string("/proc/net/tcp")
            .unwrap()
            .lines()
            .any(|line| {
                let fields: Vec<_> = line.split_whitespace().collect();
                fields.get(1) == Some(&endpoint.as_str()) && fields.get(3) == Some(&"0A")
            })
    );
    if let Some(pid) = cluster["native"]["postmaster"]["pid"].as_u64() {
        assert!(!Path::new(&format!("/proc/{pid}")).exists());
    } else {
        for resource in ["container", "network", "volume"] {
            assert!(released.contains(&json!(resource)));
        }
    }
    if matches!(v.name(), "heavy" | "ecommerce_orders") || v.origin().width == Some(128) {
        assert!(doc["validation"]["copy_bytes"].as_u64().unwrap() > 512 * 1024);
    }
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
    let doc = qualify_one(&root, &program, &[], 1);
    assert_eq!(doc["source"]["scale"], "exploratory");
    assert_eq!(doc["source"]["plan_rows"], 1_000_000);
    assert_eq!(doc["source"]["variant"]["rows"], 10_000);
    assert_eq!(doc["source"]["candidates"], 48);
}

#[test]
#[ignore = "requires LAB_PG_BINDIR and a trusted local PostgreSQL 18.7 installation"]
fn real_native_capacity() {
    capacity(false);
}

#[test]
#[ignore = "requires LAB_PG_DIGEST and the local Docker daemon"]
fn real_compose_capacity() {
    capacity(true);
}

fn capacity(docker: bool) {
    let (root, input) = lab(
        docker,
        concat!(
            "schema_version=1\netl_path='missing'\nrevision='HEAD'\n",
            "output_root='unused'\nrows=100000\nsetup_timeout_s=600\n"
        ),
    );
    for file in [
        "workloads/component/text.toml",
        "workloads/application/ecommerce_orders.toml",
    ] {
        let s = Selection::resolve(Source::File(Path::new(file)), Some(input.plan())).unwrap();
        let program = Preparation::compile(&input, &s)
            .unwrap()
            .program(None)
            .unwrap();
        let doc = qualify_one(&root, &program, &[], 1);
        assert_eq!(doc["validation"]["proof"]["rows"], 100_000);
        assert!(doc["validation"]["copy_bytes"].as_u64().unwrap() > 512 * 1024);
    }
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

fn non_default(v: &crate::workloads::Variant) -> bool {
    use crate::workloads::Parameter;
    v.coordinates()["columns.attachment.size_bytes"] == Parameter::Integer(128)
        && v.coordinates()["columns.body.null_ratio"] == Parameter::Ratio(600_000)
}
