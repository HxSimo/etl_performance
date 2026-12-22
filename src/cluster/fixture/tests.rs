use super::*;
use crate::{
    config::{Config, Overrides},
    local,
    plan::Scale,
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
    fn run(&mut self, _: &mut driver::Job<'_>) -> Result<()> {
        panic!("unexpected driver")
    }
    fn copy(&mut self, _: Command<'_>, _: &mut Reader<'_>) -> Result<()> {
        panic!("no data read expected")
    }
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
        Stage::Commit,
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
            .and_then(|live| live.finish(&mut stage));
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
fn all_exploratory_coordinates_pass_preflight_without_starting_a_cluster() {
    use std::collections::{BTreeMap, BTreeSet};
    let exploratory =
        local::resolve_file(Path::new("plans/preview.toml"), Overrides::default()).unwrap();
    let grid = selection(&exploratory, "matrices/bytea-size-null.toml");
    assert!(
        grid.human()
            .contains("Plan scale Exploratory, default rows=1000000")
    );
    let prep = Preparation::compile(&exploratory, &grid).unwrap();
    let mut ids = BTreeSet::new();
    let mut counts = BTreeMap::new();
    let cancelled = AtomicBool::new(true);
    for v in grid.variants() {
        let program = prep.program(Some(v.id())).unwrap();
        assert!(ids.insert(v.id()));
        assert_eq!(v.rows_source(), "matrix.rows");
        assert!(
            program
                .load_sql()
                .contains(&format!("FROM generate_series(1, {}) AS src(i)", v.rows()))
        );
        // Exercise the real prepare guard, stopping before journal allocation.
        let report = program.prepare(&cancelled).unwrap();
        assert_eq!(report.source.scale, Scale::Exploratory);
        assert_eq!(report.cluster.error, Some(Fault::Cancelled));
        assert_eq!(report.cluster.cleanup, Cleanup::NotAcquired);
        assert!(report.cluster.run_id.is_none());
        *counts.entry(v.rows()).or_insert(0) += 1;
    }
    assert_eq!(ids.len(), 48);
    assert_eq!(
        counts,
        BTreeMap::from([(10_000, 16), (100_000, 16), (1_000_000, 16)])
    );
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

#[test]
fn profiles_constrain_matrix_rows_without_changing_the_data() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("matrix.toml");
    fs::write(
        dir.path().join("base.toml"),
        include_str!("../../../workloads/reference/key-only.toml"),
    )
    .unwrap();
    let plan = |rows, exploratory| {
        let text = format!(
            "schema_version=1\netl_path='missing'\nrevision='HEAD'\noutput_root='unused'\nwarmups=1\nrows={rows}\nexploratory={exploratory}"
        );
        Config::parse(&text)
            .unwrap()
            .resolve(dir.path(), Overrides::default())
            .unwrap()
    };
    let smoke = plan(1000, false);
    let reference = plan(100_000, false);
    let matrix = |rows: &str| {
        fs::write(
            &file,
            format!("format_version=1\n[workload]\nfile='base.toml'\n[matrix]\nrows=[{rows}]"),
        )
        .unwrap()
    };
    let resolve = |input: &Resolved| Selection::resolve(Source::File(&file), Some(input.plan()));
    for n in [
        1, 999, 1000, 1001, 10_000, 99_999, 100_000, 100_001, 1_000_000,
    ] {
        matrix(&n.to_string());
        let exploratory = plan(n, true);
        let grid = resolve(&exploratory).unwrap();
        let program = Preparation::compile(&exploratory, &grid)
            .unwrap()
            .program(None)
            .unwrap();
        assert_eq!(program.description.scale, Scale::Exploratory);
        for strict in [&smoke, &reference] {
            let selected = resolve(strict);
            if n != strict.plan().experiment().dataset.rows {
                assert!(selected.err().unwrap().contains("matrix.rows"));
                continue;
            }
            let selected = selected.unwrap();
            let strict_program = Preparation::compile(strict, &selected)
                .unwrap()
                .program(None)
                .unwrap();
            assert_ne!(strict.plan().digest(), exploratory.plan().digest());
            let a = program.description.variant;
            let b = strict_program.description.variant;
            assert_eq!(a.id(), b.id());
            assert_eq!(a.input_sha256(), b.input_sha256());
            assert_eq!(program.load_sql(), strict_program.load_sql());
            assert_eq!(program.load_sql_sha256(), strict_program.load_sql_sha256());
        }
    }
    matrix("1000,1001");
    assert!(resolve(&smoke).err().unwrap().contains("variant 2"));
    let exploratory = plan(1, true);
    for rows in ["0", "-1", "2147483648", "4294967296"] {
        matrix(rows);
        assert!(resolve(&exploratory).is_err());
    }
    fs::write(
        dir.path().join("base.toml"),
        include_str!("../../../workloads/historical/int4-array.toml"),
    )
    .unwrap();
    matrix("1,2147483647");
    let error = resolve(&exploratory).err().unwrap();
    assert!(
        error.contains("variant 2") && error.contains("overflow INT4"),
        "{error}"
    );
    assert!(!dir.path().join(".etl-pg").exists());
}

#[test]
fn same_schema_manifest_sql_and_row_axis_substitutions_fail_before_read() {
    let input = input();
    let s = selection(&input, "matrices/bytea-smoke.toml");
    let [a, b] = s.variants() else { panic!() };
    let prep = Preparation::compile(&input, &s).unwrap();
    let mut left = prep.program(Some(a.id())).unwrap();
    let mut right = prep.program(Some(b.id())).unwrap();
    assert!(!left.matches(b, right.load_sql_sha256()));
    assert!(!right.matches(a, left.load_sql_sha256()));
    std::mem::swap(&mut left.description, &mut right.description);
    let cancel = AtomicBool::new(true);
    assert!(left.certify(&cancel).is_err());
    assert!(right.certify(&cancel).is_err());
    let preview =
        local::resolve_file(Path::new("plans/preview.toml"), Overrides::default()).unwrap();
    let grid = selection(&preview, "matrices/bytea-size-null.toml");
    for v in grid.variants() {
        for i in [1, 7, v.rows()] {
            let row = v.row(i).unwrap();
            assert_eq!(row[0], Cell::Bigint(i.into()));
            if let Cell::Bytea(bytes) = &row[1] {
                assert_eq!(
                    json!(bytes.len()),
                    json!(v.coordinates()["columns.payload.size_bytes"])
                );
            }
        }
    }
    let mut program = Preparation::compile(&preview, &grid)
        .unwrap()
        .program(Some(grid.variants()[0].id()))
        .unwrap();
    program.load = program
        .load
        .replace("generate_series(1, 10000)", "generate_series(1, 1000000)");
    program.description.load_sql_sha256 = Digest256::of(program.load.as_bytes());
    assert!(program.certify(&cancel).is_err());
}

#[test]
fn locked_recheck_rejects_replaced_relation_or_publication_before_copy() {
    let input = input();
    let s = selection(&input, "workloads/historical/int4-array.toml");
    let p = Preparation::compile(&input, &s)
        .unwrap()
        .program(None)
        .unwrap();
    for path in ["/database_oid", "/oid", "/publication/oid", "load_sql"] {
        let mut stale = catalog();
        if path != "load_sql" {
            *stale.pointer_mut(path).unwrap() = json!(123);
        }
        let mut client = Mock {
            responses: [
                Ok(b"committed:42".to_vec()),
                Ok(b"analyzed".to_vec()),
                Ok(b"published:43".to_vec()),
                Ok(serde_json::to_vec(&catalog()).unwrap()),
                Ok(serde_json::to_vec(&stale).unwrap()),
            ]
            .into(),
            requests: vec![],
        };
        let mut stage = Stage::Acquisition;
        let mut live = p.materialize(&mut client, &database(), &mut stage).unwrap();
        if path == "load_sql" {
            live.sql = Digest256::of(b"other program");
            assert_eq!(live.recheck(&p), Err(Fault::Identity));
            assert_eq!(client.requests.len(), 4);
        } else {
            assert_eq!(live.recheck(&p), Err(Fault::Catalog));
            assert_eq!(client.requests.len(), 5);
        }
        assert_eq!(json!(stage), "catalog");
        assert!(client.requests[3].contains("REPEATABLE READ READ ONLY"));
    }
}

#[test]
fn binary_temporal_decimal_and_array_domains_are_exact() {
    use crate::workloads::{Column, DataType as T, Rule};
    let mut c = Column {
        name: "x".into(),
        kind: T::Timestamptz,
        primary_key: false,
        nullable: false,
        null_ppm: 0,
        rule: Rule::TimeSequence { start: 0, step: 1 },
    };
    for us in [-1_i64, 0, 1, 946_684_800_000_000] {
        let raw = (us - 946_684_800_000_000).to_be_bytes();
        assert_eq!(binary::decode(&c, &raw), Ok(Cell::Timestamptz(us)));
    }
    assert!(binary::decode(&c, &i64::MAX.to_be_bytes()).is_err());
    c.kind = T::Timestamp;
    assert_eq!(
        binary::decode(&c, &0_i64.to_be_bytes()),
        Ok(Cell::Timestamp(946_684_800_000_000))
    );
    c.kind = T::Date;
    assert_eq!(
        binary::decode(&c, &(-10958_i32).to_be_bytes()),
        Ok(Cell::Date(-1))
    );
    c.kind = T::Numeric {
        precision: 5,
        scale: 2,
    };
    let dec = |shorts: &[i16]| {
        binary::decode(
            &c,
            &shorts
                .iter()
                .flat_map(|x| x.to_be_bytes())
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(
        dec(&[2, 0, 0x4000, 2, 123, 4500]),
        Ok(Cell::Numeric {
            units: -12345,
            scale: 2
        })
    );
    for invalid in [
        &[2, 0, 0, 2, 123, 4501][..],
        &[1, 0, 0, 3, 1],
        &[1, 0, 0, 2, 1000],
        &[1, 0, -1, 2, 1],
        &[1, 0, 0, 2, 10000],
    ] {
        assert!(dec(invalid).is_err());
    }
    c.kind = T::Int4Array;
    c.rule = Rule::Array {
        min_length: 0,
        max_length: 4,
        element_null_ppm: 1,
    };
    let list = |ints: &[i32]| {
        binary::decode(
            &c,
            &ints
                .iter()
                .flat_map(|x| x.to_be_bytes())
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(list(&[0, 0, 23]), Ok(Cell::Int4Array(vec![])));
    let good = [1, 1, 23, 2, 1, -1, 4, 0];
    assert_eq!(list(&good), Ok(Cell::Int4Array(vec![None, Some(0)])));
    for (i, n) in [
        (0, 2),
        (1, 0),
        (2, 25),
        (3, 0),
        (3, i32::MAX),
        (4, 0),
        (5, -2),
        (6, 3),
    ] {
        let mut bad = good;
        bad[i] = n;
        assert!(list(&bad).is_err());
    }
}

#[test]
fn binary_stream_requires_complete_header_records_trailer_and_ack() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("two.toml");
    fs::write(
        &file,
        include_str!("../../../workloads/reference/narrow.toml").replace("100000", "2"),
    )
    .unwrap();
    let s = Selection::resolve(Source::File(&file), None).unwrap();
    let v = s.single(None).unwrap();
    assert_eq!(v.rows(), 2);
    let limits = Limits::new(v).unwrap();
    let mut wire = b"PGCOPY\n\xff\r\n\0\0\0\0\0\0\0\0\0".to_vec();
    for i in 1..=2i32 {
        wire.extend(2i16.to_be_bytes());
        wire.extend(8i32.to_be_bytes());
        wire.extend(i64::from(i).to_be_bytes());
        wire.extend(4i32.to_be_bytes());
        wire.extend(i.to_be_bytes());
    }
    wire.extend(b"\xff\xffcopy_complete\n");
    for size in 1..=wire.len() {
        let mut reader = Reader::new(v, limits);
        for chunk in wire.chunks(size) {
            reader.feed(chunk).unwrap();
        }
        let result = reader.finish(&mut None).unwrap();
        assert_eq!(result.copy_bytes, 65);
        assert!(result.proof.matches(v));
    }
    for end in 0..wire.len() {
        let mut reader = Reader::new(v, limits);
        assert!(!reader.feed(&wire[..end]).unwrap());
        assert!(reader.finish(&mut None).is_err());
    }
    for index in [0, 11, 18, 20, 21, 24, 32, 40, 63, 66, wire.len() - 1] {
        let mut corrupt = wire.clone();
        corrupt[index] ^= 1;
        let mut reader = Reader::new(v, limits);
        assert!(
            reader.feed(&corrupt).is_err() || reader.finish(&mut None).is_err(),
            "{index}"
        );
    }
    let mut extra = wire.clone();
    extra.push(0);
    assert_eq!(Reader::new(v, limits).feed(&extra), Err(Fault::Transport));
    let mut reader = Reader::new(v, limits);
    let mut short = wire[..19].to_vec();
    short.extend(&wire[63..]);
    assert!(reader.feed(&short).unwrap());
    assert!(reader.finish(&mut None).is_err());
}

#[path = "../../../tests/cluster/simulator.rs"]
mod simulator;

#[test]
#[ignore = "uses a disposable foreground test process, Unix socket and loopback listener"]
fn simulated_live_handoff_and_commit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let bin = simulator::fixture_bin(root);
    fs::write(
        root.join("plan.toml"),
        include_str!("../../../plans/smoke.toml"),
    )
    .unwrap();
    let input = local::resolve_file(
        &root.join("plan.toml"),
        Overrides {
            pg_bindir: Some("bin".into()),
            ..Overrides::default()
        },
    )
    .unwrap();
    let s = Selection::resolve(Source::PlanWidths, Some(input.plan())).unwrap();
    let program = Preparation::compile(&input, &s)
        .unwrap()
        .program(None)
        .unwrap();
    for (action, stage, cause, expected_calls) in [
        ("copy-stale", "catalog", Some("catalog"), 0),
        ("copy-short", "read", Some("transport"), 0),
        ("copy-ack", "read", Some("transport"), 0),
        ("copy-incomplete", "read", Some("fixture"), 0),
        ("copy-edit", "read", Some("fixture"), 0),
        ("copy-refuse", "handoff", Some("fixture"), 1),
        ("copy-commit-error", "commit", Some("fixture"), 1),
        ("copy-unfinished", "commit", Some("transport"), 1),
        ("copy-extra", "close", Some("transport"), 1),
        ("copy-exit", "close", Some("transport"), 1),
        ("copy-ok", "close", None, 1),
    ] {
        simulator::scenario(&bin, action);
        let mut calls = 0;
        let mut provisional = Value::Null;
        let report = program
            .certify_with(&AtomicBool::new(false), |live, validation| {
                calls += 1;
                assert!(validation.proof.matches(&live.loaded));
                assert!(validation.proof.matches(program.selected));
                assert!(validation.trailer_and_ack);
                provisional = json!(validation);
                let sql = fs::read_to_string(bin.join("commands")).unwrap();
                assert!(sql.contains("SELECT 'copy_complete'"));
                // Only the load transaction has committed so far.
                assert_eq!(sql.matches("COMMIT;").count(), 1);
                assert!(!sql.contains("SELECT 'finished'"));
                assert_eq!(
                    fs::read_to_string(bin.join("calls"))
                        .unwrap()
                        .lines()
                        .count(),
                    3
                );
                if action == "copy-refuse" {
                    Err(Fault::Fixture)
                } else {
                    Ok(())
                }
            })
            .unwrap();
        let doc = json!(report);
        assert_eq!(calls, expected_calls, "{action}");
        simulator::assert_certification(&bin, &doc, action, stage, cause);
        assert_eq!(report.passed(), cause.is_none());
        if report.passed() {
            assert_eq!(doc["validation"], provisional);
            assert!(
                report
                    .summary()
                    .contains("1000 rows · encoding 1 · SHA-256 51da7e07")
            );
        }
    }
}

#[test]
#[ignore = "uses a disposable foreground test process, Unix socket and loopback listener"]
fn simulated_stock_trial_preserves_late_failures() {
    use std::os::unix::fs::PermissionsExt;
    const CASE: &str = "LAB_STOCK_TEST_CASE";
    if let Some(root) = std::env::var_os(CASE) {
        let root = Path::new(&root);
        let bin = root.join("bin");
        let input = local::resolve_file(
            &root.join("plan.toml"),
            Overrides {
                pg_bindir: Some("bin".into()),
                ..Overrides::default()
            },
        )
        .unwrap();
        let selection = Selection::resolve(Source::PlanWidths, Some(input.plan())).unwrap();
        let program = Preparation::compile(&input, &selection)
            .unwrap()
            .program(None)
            .unwrap();
        let mut out = driver::Observation::default();
        let mut doc = json!({"kind":"simulation","benchmark_sample":false});
        let action = fs::read_to_string(bin.join("scenario")).unwrap();
        let exe = bin.join(if action == "copy-launch" {
            "missing"
        } else {
            "driver"
        });
        let report = program
            .attempt(
                &AtomicBool::new(false),
                driver::Launch::Double(&exe),
                &mut out,
                &mut doc,
            )
            .unwrap();
        run::finish(&mut doc, &report, &out);
        let trial = run::publish(
            tempfile::tempdir_in(root).unwrap().keep(),
            &root.join(&action),
            doc,
            out.raw.as_deref(),
        );
        fs::write(root.join("exit"), trial.exit_code().to_string()).unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let bin = simulator::fixture_bin(root);
    let plan = root.join("plan.toml");
    fs::write(&plan, include_str!("../../../plans/smoke.toml")).unwrap();
    let input = local::resolve_file(
        &plan,
        Overrides {
            pg_bindir: Some("bin".into()),
            ..Overrides::default()
        },
    )
    .unwrap();
    let exe = bin.join("driver");
    fs::write(&exe,format!(r#"#!/usr/bin/python3
import sys, pathlib, os
root=pathlib.Path(__file__).parent
case=(root/'scenario').read_text()
assert sys.argv[1]=='run'
options=dict(zip(sys.argv[2::2],sys.argv[3::2]))
assert options['--host']=='127.0.0.1' and options['--port']==pathlib.Path('../data/postmaster.pid').read_text().splitlines()[3]
assert options['--password']==pathlib.Path('../pass').read_text().strip()
assert options['--publication-name']=='bench_pub' and options['--table-ids']=='42'
assert options['--expected-row-count']=='1000' and options['--destination']=='null'
assert all(not k.startswith(('PG','RUST','ETL_LAB')) for k in os.environ)
sql=(root/'commands').read_text()
assert 'copy_complete' in sql and 'finished' not in sql
with (root/'invocations').open('a') as f: print('called',file=f)
if case=='copy-secret':
    pathlib.Path(options['--report-path']).write_text(options['--password']+'\n')
else:
    pathlib.Path(options['--report-path']).write_text('{}\n')
if case=='copy-fail-cleanup': sys.exit(7)
"#,driver::tests::example())).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    for (action, stage, primary, rc) in [
        ("copy-stale", "catalog", None, 3),
        ("copy-edit", "read", None, 3),
        ("copy-launch", "handoff", Some("launch"), 3),
        ("copy-secret", "handoff", Some("sensitive_report"), 3),
        ("copy-fail-cleanup", "handoff", Some("exit"), 3),
        ("copy-commit-error", "commit", None, 3),
        ("copy-extra", "close", None, 3),
        ("copy-exit", "close", None, 3),
        ("copy-cleanup", "close", None, 3),
        ("copy-ok", "close", None, 0),
    ] {
        simulator::scenario(&bin, action);
        fs::write(bin.join("invocations"), "").unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .env(CASE, root)
            .args([
                "--ignored",
                "--exact",
                "cluster::fixture::tests::simulated_stock_trial_preserves_late_failures",
            ])
            .output()
            .unwrap();
        assert!(child.status.success(), "{action}");
        let target = root.join(action);
        let doc: Value =
            serde_json::from_slice(&fs::read(target.join("result.json")).unwrap()).unwrap();
        let fixture = &doc["fixture"];
        let cluster = &fixture["cluster"];
        assert_eq!(fixture["stage"], stage, "{action}: {}", doc["driver"]);
        assert_eq!(
            doc["driver"]["primary"],
            json!(primary),
            "{action}: {cluster}"
        );
        assert_eq!(
            fs::read_to_string(root.join("exit")).unwrap(),
            rc.to_string(),
            "{action}: {cluster}"
        );
        assert_eq!(doc["passed"], rc == 0);
        assert_eq!(doc["benchmark_sample"], false);
        assert_eq!(doc["publication"], "published");
        let calls = fs::read_to_string(bin.join("invocations"))
            .unwrap()
            .lines()
            .count();
        assert_eq!(
            calls,
            usize::from(!matches!(
                action,
                "copy-stale" | "copy-edit" | "copy-launch"
            ))
        );
        if calls == 1 {
            assert_eq!(doc["driver"]["process"]["group_released"], true)
        }
        if action.ends_with("-cleanup") {
            assert_eq!(cluster["slots_at_release"]["active"], 1);
            assert_eq!(cluster["failures"][0]["resource"], "slots");
            let cancelled = AtomicBool::new(false);
            assert_eq!(
                super::super::check(&input, &cancelled, None).error,
                Some(Fault::PendingRecovery)
            );
            let recovered = super::super::check(&input, &cancelled, cluster["run_id"].as_str());
            assert_eq!(recovered.cleanup, Cleanup::Released);
            assert_eq!(json!(recovered)["original_error"], cluster["error"]);
        } else {
            assert_eq!(cluster["cleanup"], "released", "{action}")
        }
        assert_eq!(
            target.join("upstream.json").exists(),
            calls == 1 && action != "copy-secret"
        );
        if action == "copy-ok" {
            assert_eq!(doc["validation"]["completion"], "passed");
            assert_eq!(doc["handoff"]["validation"], fixture["validation"]);
        }
    }
}

#[test]
fn atomic_publication_never_replaces_a_result_or_hides_a_primary_error() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("existing");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("marker"), "original").unwrap();
    for (stage, status, expected) in [
        ("complete", "succeeded", "publication"),
        ("driver", "failed", "driver"),
    ] {
        let staging = tempfile::tempdir_in(root.path()).unwrap().keep();
        let doc = json!({"status":status,"passed":status=="succeeded","stage":stage});
        let trial = run::publish(staging.clone(), &target, doc, None);
        assert_eq!(trial.exit_code(), 1);
        assert_eq!(json!(trial)["stage"], expected);
        assert_eq!(json!(trial)["passed"], false);
        assert_eq!(json!(trial)["publication"], "failed");
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(staging.join("result.json")).unwrap())
                .unwrap(),
            json!(trial)
        );
        assert_eq!(
            fs::read_to_string(target.join("marker")).unwrap(),
            "original"
        );
    }
}
