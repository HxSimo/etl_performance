use super::*;
use crate::{
    config::Overrides,
    local,
    workloads::{Cell, Source},
};
use serde_json::{Value, json};

fn input() -> Resolved {
    local::resolve_file(Path::new("plans/smoke.toml"), Overrides::default()).unwrap()
}

fn selection(input: &Resolved, path: &str) -> Selection {
    Selection::resolve(Source::File(Path::new(path)), Some(input.plan())).unwrap()
}

#[test]
fn one_cluster_budget_and_two_distinct_masks() {
    let input = input();
    let s = selection(&input, "matrices/bytea-smoke.toml");
    let prep = Preparation::compile(&input, &s).unwrap();
    let [a, b] = s.variants() else { panic!() };
    let p = prep.program(Some(a.id())).unwrap();
    assert_eq!(prep.peak, p.description.estimated_load_bytes);
    assert_eq!(prep.cumulative, 2 * prep.peak);
    let available = Some(DISK_FLOOR + prep.peak);
    assert_eq!(require_capacity(available, prep.peak), Ok(()));
    assert_eq!(
        require_capacity(available, prep.peak + 1),
        Err(Fault::DiskLow)
    );
    assert_eq!(
        require_capacity(available, prep.cumulative),
        Err(Fault::DiskLow)
    );
    let other = prep.program(Some(b.id())).unwrap();
    assert_ne!(p.load_sql_sha256(), other.load_sql_sha256());
    assert_eq!(
        p.load.split_once("INSERT").unwrap().0,
        other.load.split_once("INSERT").unwrap().0
    );
    for v in [a, b] {
        assert!(
            matches!(&v.row(7).unwrap()[1], Cell::Bytea(bytes) if bytes.len() == 256 && bytes.contains(&0))
        );
    }
    assert!(matches!(a.row(1).unwrap()[1], Cell::Bytea(_)));
    assert_eq!(b.row(1).unwrap()[1], Cell::Null);
}

#[test]
fn invalid_selection_never_reaches_acquisition() {
    let dir = tempfile::tempdir().unwrap();
    let input = super::super::tests::input(dir.path());
    let mut count = 0;
    let mut attempt = |path: &Path, id: Option<&str>| -> Preflight<()> {
        let s = Selection::resolve(Source::File(path), Some(input.plan()))?;
        let prep = Preparation::compile(&input, &s)?;
        let _program = prep.program(id)?;
        count += 1;
        Ok(())
    };
    let small = Path::new("matrices/bytea-smoke.toml");
    for id in [None, Some("1"), Some(&"a".repeat(64))] {
        assert!(attempt(small, id).is_err());
    }
    assert!(attempt(Path::new("matrices/bytea-size-null.toml"), None).is_err());
    let file = dir.path().join("input.toml");
    let base = dir.path().join("base.toml");
    let recipe = include_str!("../../../workloads/component/bytea.toml");
    fs::write(&base, recipe).unwrap();
    for axes in [
        "size_bytes=[1,2,3,4,5,6,7,8,9]\nnull_ratio=[0.1,0.2,0.3,0.4,0.5,0.6,0.7,0.8,0.9]\ncontent=['cyclic','repeated','dispersed']",
        "size_bytes=[8,16,1048577]",
    ] {
        let rows = if axes.contains("content") {
            "[matrix]\nrows=[1000,1001,1002]\n"
        } else {
            ""
        };
        fs::write(&file,format!("format_version=1\n[workload]\nfile='base.toml'\n{rows}[matrix.columns.payload]\n{axes}")).unwrap();
        let err = attempt(&file, None).unwrap_err();
        assert!(err.contains("729") || err.contains("1048577"), "{err}");
    }
    fs::write(&file, recipe.replace("BYTEA", "MONEY")).unwrap();
    assert!(
        attempt(&file, None)
            .unwrap_err()
            .contains("unsupported SQL type")
    );
    assert_eq!(count, 0);
    assert!(!dir.path().join(".etl-pg").exists());
}

fn database() -> sql::Database {
    sql::Database {
        name: "postgres".into(),
        oid: 5,
        block_size: 8192,
        fixture_absent: true,
    }
}

fn catalog() -> Value {
    serde_json::from_str(include_str!("../../../tests/cluster/catalog.json")).unwrap()
}

#[test]
fn reject_stale_or_partial_catalog_evidence_without_ownership_conflict() {
    let input = input();
    let s = selection(&input, "workloads/historical/int4-array.toml");
    let v = s.single(None).unwrap();
    let validate = |doc| {
        serde_json::from_value::<Catalog>(doc)
            .unwrap()
            .check(&database(), v, 42, 43)
    };
    assert_eq!(validate(catalog()), Ok(()));
    let mut slots = catalog();
    slots["slots"] = json!(1);
    assert_eq!(validate(slots), Err(Fault::Slots));
    let mut reversed = catalog()["columns"].clone();
    reversed.as_array_mut().unwrap().reverse();
    let member = &catalog()["publication"]["effective"][0];
    for (path, value) in [
        ("/database_oid", json!(6)),
        ("/schema", json!("other")),
        ("/oid", json!(41)),
        ("/ordinary", json!(false)),
        ("/unique_name", json!(false)),
        ("/primary_key", json!([2])),
        ("/primary_key", json!([1, 2])),
        ("/columns", reversed),
        ("/columns", json!([catalog()["columns"][0]])),
        (
            "/columns",
            json!([
                catalog()["columns"][0],
                catalog()["columns"][1],
                catalog()["columns"][1]
            ]),
        ),
        ("/columns/0/builtin", json!(false)),
        ("/columns/1/name", json!("other")),
        ("/columns/1/required", json!(false)),
        ("/columns/1/dimensions", json!(2)),
        ("/columns/1/element_oid", json!(25)),
        ("/columns/1/kind", json!("_text")),
        ("/publication/oid", json!(50)),
        ("/publication/explicit", json!(false)),
        ("/publication/unrestricted", json!(false)),
        ("/publication/effective", json!([member, member])),
        ("/publication/effective/0/schema", json!("other")),
        ("/publication/effective/0/unfiltered", json!(false)),
        ("/publication/effective/0/columns", json!(["id"])),
        ("/storage/block_size", json!(4096)),
    ] {
        let mut bad = catalog();
        *bad.pointer_mut(path).unwrap() = value;
        assert_eq!(validate(bad), Err(Fault::Catalog), "{path}");
    }
}

struct Mock {
    responses: std::collections::VecDeque<Result<Vec<u8>>>,
    requests: Vec<String>,
}
impl Control for Mock {
    fn exchange(&mut self, command: Command<'_>) -> Result<Vec<u8>> {
        self.requests.push(command.0.into());
        self.responses.pop_front().unwrap()
    }
}

#[test]
fn every_stage_waits_for_a_distinct_positive_reply() {
    let input = input();
    let s = Selection::resolve(Source::PlanWidths, Some(input.plan())).unwrap();
    let p = Preparation::compile(&input, &s)
        .unwrap()
        .program(None)
        .unwrap();
    let stages = [
        Stage::Load,
        Stage::Vacuum,
        Stage::Publication,
        Stage::Catalog,
        Stage::Handoff,
    ];
    for stop in 0..=stages.len() {
        let mut client = Mock {
            responses: [
                Ok(b"committed:42".to_vec()),
                Ok(b"analyzed".to_vec()),
                Ok(b"published:43".to_vec()),
                Ok(serde_json::to_vec(&catalog()).unwrap()),
                Ok(b"finished".to_vec()),
            ]
            .into(),
            requests: vec![],
        };
        if stop < stages.len() {
            client.responses[stop] = match stop {
                0 => Ok(b"BEGIN".to_vec()),
                1 => Err(Fault::Deadline),
                2 => Err(Fault::Transport),
                3 => Ok(b"{}".to_vec()),
                _ => Err(Fault::Cancelled),
            };
        }
        let mut stage = Stage::Acquisition;
        let result = p
            .materialize(&mut client, &database(), &mut stage)
            .and_then(Live::finish);
        if stop < stages.len() {
            assert!(result.is_err());
            assert_eq!(stage, stages[stop]);
            assert_eq!(client.requests.len(), stop + 1);
        } else {
            assert!(result.is_ok());
            assert!(client.requests[0].starts_with(p.load_sql()));
            assert!(client.requests[1].starts_with("VACUUM (ANALYZE) public.fixture;\n"));
            assert!(
                client.requests[2]
                    .starts_with("CREATE PUBLICATION bench_pub FOR TABLE public.fixture;\n")
            );
            assert!(client.requests[3].contains("LOCK TABLE public.fixture"));
        }
    }
}

#[test]
fn offline_exploration_does_not_relax_execution_or_override_rules() {
    let exploratory =
        local::resolve_file(Path::new("plans/preview.toml"), Overrides::default()).unwrap();
    let grid = selection(&exploratory, "matrices/bytea-size-null.toml");
    let prep = Preparation::compile(&exploratory, &grid).unwrap();
    let v = &grid.variants()[0];
    let program = prep.program(Some(v.id())).unwrap();
    let err = program.prepare(&AtomicBool::new(true)).err().unwrap();
    assert!(err.contains("rows=10000") && err.contains(v.id()));
    let other = input();
    assert!(Preparation::compile(&other, &grid).is_err());
    let width = local::resolve_file(
        Path::new("plans/smoke.toml"),
        Overrides {
            width: Some(8),
            ..Overrides::default()
        },
    )
    .unwrap();
    let file = selection(&width, "workloads/reference/wide.toml");
    assert!(Preparation::compile(&width, &file).is_err());
    let legacy = Selection::resolve(Source::PlanWidths, Some(width.plan())).unwrap();
    assert!(Preparation::compile(&width, &legacy).is_ok());
}

#[test]
fn every_numeric_rule_and_extreme_literal_compiles_offline() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("edges.toml");
    fs::write(&path, super::qualification::EDGES).unwrap();
    let input = input();
    let s = Selection::resolve(Source::File(&path), Some(input.plan())).unwrap();
    let p = Preparation::compile(&input, &s)
        .unwrap()
        .program(None)
        .unwrap();
    let sql = p.load_sql();
    assert!(!sql.contains(['\\', '\t', 'é', '$']));
    assert!(!sql.contains(":name"));
    assert!(sql.contains("13835058055282163712"));
    assert!(sql.contains("k < 4294967295"));
    assert!(sql.contains("k = 4294967295"));
    assert!(sql.contains("\"select\" TEXT NOT NULL"));
    assert!(sql.contains("\"order\" BIGINT PRIMARY KEY"));
}

#[test]
fn acquisition_rechecks_the_chosen_estimate_before_opening_a_scope() {
    use super::super::tests::{SPACE, input};
    let root = tempfile::tempdir().unwrap();
    let input = input(root.path());
    let s = selection(&input, "suites/smoke.toml");
    let prep = Preparation::compile(&input, &s).unwrap();
    let program = prep.program(Some(s.variants()[0].id())).unwrap();
    let estimate = program.description.estimated_load_bytes;
    assert!(estimate < prep.peak);
    SPACE.set(Some((0, DISK_FLOOR + estimate - 1)));
    let report = program.prepare(&AtomicBool::new(false)).unwrap();
    SPACE.set(None);
    assert_eq!(report.cluster.error, Some(Fault::DiskLow));
    assert_eq!(report.cluster.cleanup, Cleanup::NotAcquired);
    assert!(report.cluster.run_id.is_none());
    assert!(!root.path().join(".etl-pg").exists());
}
