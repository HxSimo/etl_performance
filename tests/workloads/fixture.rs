use super::*;
use etl_performance::{
    Digest256,
    cluster::fixture::Preparation,
    plan::Workload,
    workloads::{Catalog, Family},
};
use std::collections::BTreeSet;

fn select(path: &str, input: &Resolved) -> Selection {
    Selection::resolve(Source::File(&root().join(path)), Some(input.plan())).unwrap()
}

#[test]
fn every_inspected_id_compiles_its_own_projection() {
    for (path, scale, count) in [
        (GRID, "preview", 48),
        (SMALL, "smoke", 2),
        ("matrices/orders.toml", "smoke", 9),
    ] {
        let input = plan(scale);
        let s = select(path, &input);
        let inspected = cli::invoke(
            root(),
            &[
                "workload",
                "inspect",
                path,
                "--plan",
                &format!("plans/{scale}.toml"),
            ],
            0,
        );
        let variants = inspected["variants"].as_array().unwrap();
        assert_eq!(variants.len(), count);
        let prep = Preparation::compile(&input, &s).unwrap();
        let mut hashes = BTreeSet::new();
        for row in variants {
            let id = row["variant_id"].as_str().unwrap();
            let v = s.single(Some(id)).unwrap();
            assert_eq!(row["input_sha256"], v.input_sha256().hex());
            let program = prep.program(Some(id)).unwrap();
            let sql = program.load_sql();
            assert_eq!(&Digest256::of(sql.as_bytes()), program.load_sql_sha256());
            assert!(hashes.insert(program.load_sql_sha256().hex().to_owned()));
            assert!(sql.contains(&format!("generate_series(1, {}) AS src(i)", v.rows())));
            if let Rule::Binary { max_bytes, .. } = v.columns()[1].rule {
                assert!(sql.contains(&format!("({max_bytes}+31)/32-1")));
                let ppm = v.columns()[1].null_ppm;
                assert_eq!(sql.contains("THEN NULL::BYTEA"), ppm != 0);
                if ppm != 0 {
                    assert!(sql.contains(&format!("< {ppm} THEN NULL::BYTEA")));
                }
                assert!(sql.contains("\"payload\" BYTEA\n"));
            }
            assert!(sql.len() < 16 * 1024);
        }
        assert_eq!(hashes.len(), count);
    }
}

#[test]
fn all_families_scales_and_legacy_widths_use_the_same_compiler() {
    let catalog = Catalog::discover(&default_catalog()).unwrap();
    for scale in ["smoke", "reference"] {
        let input = plan(scale);
        let mut total = 0;
        for family in [
            Family::Reference,
            Family::Component,
            Family::Application,
            Family::Historical,
        ] {
            let s =
                Selection::resolve(Source::Family(&catalog, family), Some(input.plan())).unwrap();
            let prep = Preparation::compile(&input, &s).unwrap();
            for v in s.variants() {
                let p = prep.program(Some(v.id())).unwrap();
                let sql = p.load_sql();
                assert!(sql.starts_with("BEGIN;\nCREATE TABLE public.fixture (\n"));
                assert!(sql.ends_with("ORDER BY src.i;\nCOMMIT;\n"));
                assert_eq!(sql.matches(';').count(), 4);
                assert!(!sql.contains(['\\', '\r']));
                assert!(sql.is_ascii());
                assert_eq!(v.rows(), input.plan().experiment().dataset.rows);
                total += 1;
            }
        }
        assert_eq!(total, 22);
        for width in [0, 8, 32, 128] {
            let s = Selection::resolve(
                Source::Width(Workload::try_from(width).unwrap()),
                Some(input.plan()),
            )
            .unwrap();
            let p = Preparation::compile(&input, &s)
                .unwrap()
                .program(None)
                .unwrap();
            let sql = p.load_sql();
            assert!(sql.contains("\"id\" BIGINT PRIMARY KEY"));
            assert!(!sql.contains("sha256"));
            if width == 0 {
                assert!(sql.contains("\"payload\" INT4 NOT NULL"));
            } else {
                assert!(sql.contains("\"payload\" INT4[] NOT NULL"));
                assert!(sql.contains(&format!(
                    "generate_series(0,{width}-1) AS elements(j) ORDER BY j"
                )));
            }
        }
    }
}

#[test]
fn provenance_is_retained_but_never_rendered() {
    let tmp = tempdir().unwrap();
    let input = plan("smoke");
    let base = write(tmp.path(), "recipe.toml", BYTEA);
    let path = matrix(
        tmp.path(),
        "recipe.toml",
        "matrix.toml",
        "[matrix.columns.payload]\nsize_bytes=[1024,256]",
    );
    let resolve = || Selection::resolve(Source::File(&path), Some(input.plan())).unwrap();
    let s = resolve();
    let prep = Preparation::compile(&input, &s).unwrap();
    let [a, b] = s.variants() else { panic!() };
    let before = prep.program(Some(a.id())).unwrap();
    assert_ne!(
        before.load_sql(),
        prep.program(Some(b.id())).unwrap().load_sql()
    );
    let plain = select("workloads/component/bytea.toml", &input);
    assert_eq!(
        before.load_sql(),
        Preparation::compile(&input, &plain)
            .unwrap()
            .program(None)
            .unwrap()
            .load_sql()
    );
    fs::write(base, BYTEA.replace("seed = 42", "seed = 9")).unwrap();
    matrix(
        tmp.path(),
        "recipe.toml",
        "matrix.toml",
        "[matrix.columns.payload]\nsize_bytes=[256,1024]",
    );
    assert_eq!(
        prep.program(Some(a.id())).unwrap().load_sql(),
        before.load_sql()
    );
    let fresh = resolve();
    let fresh = Preparation::compile(&input, &fresh).unwrap();
    assert!(fresh.program(Some(a.id())).is_err());
    assert!(fresh.program(Some(b.id())).is_err());
}

#[test]
fn unindexed_file_renamed_and_reordered_after_compilation() {
    let input = plan("smoke");
    let tmp = tempdir().unwrap();
    let path = write(tmp.path(), "new.toml", cli::tickets::TICKETS);
    let render = || {
        let s = Selection::resolve(Source::File(&path), Some(input.plan())).unwrap();
        Preparation::compile(&input, &s)
            .unwrap()
            .program(None)
            .unwrap()
            .load_sql()
            .to_owned()
    };
    assert!(render().contains("(\"ticket_no\", \"body\", \"attachment\")"));
    let parts: Vec<_> = cli::tickets::TICKETS.split("[[dataset.columns]]").collect();
    let limit = "v".repeat(63);
    let second = [parts[0], parts[3], parts[1], parts[2]]
        .join("[[dataset.columns]]")
        .replace("attachment", "select")
        .replace("body", &limit);
    fs::write(&path, second).unwrap();
    assert!(render().contains(&format!("(\"select\", \"ticket_no\", \"{limit}\")")));
}
