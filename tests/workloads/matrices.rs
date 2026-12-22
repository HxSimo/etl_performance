use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn bytea_product_has_exact_order_marginals_and_stable_ids() {
    let grid = load(GRID);
    // Independent compact JSON and SHA-256 vectors for the global generator v2.
    let group = &grid.groups()[0];
    assert_eq!((group.format_version, group.generator_version), (1, 2));
    assert_eq!(
        group.recipe_sha256().hex(),
        "7b770cf0784bdc8f0b0fb3f80727c9be0b7937a7e7af53b68827caf0cfa16f93"
    );
    assert_eq!(
        group.matrix_sha256.as_ref().unwrap().hex(),
        "f2fc4d8731e5eb3bcd229bdc02bd2e173a0d310c9be1a5ae8a3b85dea284e01c"
    );
    assert_eq!(
        grid.variants()[0].input_sha256().hex(),
        "2c8af3dcbd40686e6fe3916c296fb8e3dc6c87a7f34b31ff4458cd9011f76a3f"
    );
    assert_eq!(grid.summary().variants, 48);
    assert!(grid.summary().unavailable.is_some());
    assert_eq!(
        grid.groups()[0]
            .axes
            .iter()
            .map(|a| a.values.len())
            .collect::<Vec<_>>(),
        [3, 4, 4]
    );
    let mut ids = BTreeSet::new();
    let mut rows = BTreeMap::new();
    let mut sizes = BTreeMap::new();
    let mut rates = BTreeMap::new();
    for (i, v) in grid.variants().iter().enumerate() {
        assert_eq!(v.ordinal(), i + 1);
        assert!(ids.insert(v.id()));
        assert_eq!(v.id().len(), 64);
        assert_eq!(v.seed(), Some(42));
        assert!(v.columns()[1].nullable);
        let Rule::Binary {
            min_bytes,
            max_bytes,
            ..
        } = v.columns()[1].rule
        else {
            panic!()
        };
        assert_eq!(min_bytes, max_bytes);
        let rate = v.columns()[1].null_ppm;
        *rows.entry(v.rows()).or_insert(0) += 1;
        *rates.entry(rate).or_insert(0) += 1;
        *sizes.entry(max_bytes).or_insert(0) += 1;
        assert_eq!(
            (v.rows(), rate, max_bytes),
            (
                [10000, 100000, 1000000][i / 16],
                [0, 100000, 500000, 900000][i / 4 % 4],
                [64, 256, 1024, 4096][i % 4]
            )
        );
    }
    assert_eq!(rows.values().copied().collect::<Vec<_>>(), [16; 3]);
    assert_eq!(rates.values().copied().collect::<Vec<_>>(), [12; 4]);
    assert_eq!(sizes.values().copied().collect::<Vec<_>>(), [12; 4]);
    for (n, id) in [
        (
            1,
            "54172029e07fca441e7c5fbab952545c8f17fdfa612760f94956c668a68b1c8a",
        ),
        (
            5,
            "2545ed67b3fe0fc13f42642adcae61b40400224888b2fd7dce74d21408390fe0",
        ),
        (
            48,
            "c6812d16e94c19add5e3d3c0f9f85adb01b56fd60069acf9d26461402c004436",
        ),
    ] {
        assert_eq!(grid.single(Some(id)).unwrap().ordinal(), n);
    }
    let base = load("workloads/component/bytea.toml");
    assert_eq!(single(&base).id(), grid.variants()[22].id());
    assert!(grid.single(None).is_err());
    assert!(grid.single(Some("1")).is_err());
    assert!(
        grid.single(Some(single(&load("workloads/reference/narrow.toml")).id()))
            .is_err()
    );
}

#[test]
fn paired_plan_projects_counts_without_using_widths_or_backends() {
    let p = plan("preview");
    let g = Selection::resolve(Source::File(&root().join(GRID)), Some(p.plan())).unwrap();
    let s = g.summary();
    assert_eq!(
        (
            s.variants,
            s.revisions,
            s.destinations,
            s.pairs_per_cell,
            s.warmups_per_treatment
        ),
        (48, Some(2), Some(2), Some(10), Some(2))
    );
    assert_eq!(
        (s.measured_trials, s.pairs, s.warmups, s.executions),
        (Some(1920), Some(960), Some(384), Some(2304))
    );
    assert!(s.unavailable.is_none());
    for name in ["smoke", "reference"] {
        let p = plan(name);
        let e = Selection::resolve(Source::File(&root().join(GRID)), Some(p.plan()))
            .err()
            .unwrap();
        assert!(e.contains("matrix.rows") && e.contains("coordinates"));
    }
}

#[test]
fn small_matrix_fixed_override_and_plan_precedence() {
    let p = plan("smoke");
    for (plan, n, source) in [
        (None, 100000, "dataset.rows"),
        (Some(p.plan()), 1000, "plan.rows"),
    ] {
        let g = Selection::resolve(Source::File(&root().join(SMALL)), plan).unwrap();
        assert_eq!(g.variants().len(), 2);
        for (i, v) in g.variants().iter().enumerate() {
            assert_eq!(v.rows(), n);
            assert_eq!(serde_json::to_value(v).unwrap()["rows_source"], source);
            assert_eq!(v.columns()[1].null_ppm, [100000, 900000][i]);
            assert!(matches!(
                v.columns()[1].rule,
                Rule::Binary {
                    min_bytes: 256,
                    max_bytes: 256,
                    ..
                }
            ));
        }
        assert!(g.summary().measured_trials.is_none());
    }
    let tmp = tempdir().unwrap();
    write(tmp.path(), "r.toml", BYTEA);
    let path = matrix(tmp.path(), "r.toml", "m.toml", "[overrides]\nrows=12000");
    let p = plan("preview");
    let g = Selection::resolve(Source::File(&path), Some(p.plan())).unwrap();
    assert_eq!(single(&g).rows(), 12000);
    assert_eq!(
        serde_json::to_value(g).unwrap()["variants"][0]["rows_source"],
        "overrides.rows"
    );
}

#[test]
fn effective_equality_retains_distinct_declared_documents() {
    let temp = tempdir().unwrap();
    let dir = temp.path();
    let path = write(dir, "r.toml", BYTEA);
    let base = load(&path);
    let axis = load(matrix(
        dir,
        "r.toml",
        "a.toml",
        "[matrix.columns.payload]\nsize_bytes=[1024]",
    ));
    let fixed = load(matrix(
        dir,
        "r.toml",
        "f.toml",
        "[overrides.columns.payload]\nsize_bytes=1024",
    ));
    let masked = load(write(dir, "r.toml", &BYTEA.replace("1024", "4096")));
    let updated = load(dir.join("f.toml"));
    for equivalent in [&axis, &fixed, &updated] {
        assert_eq!(single(equivalent).id(), single(&base).id());
        for i in [1, 7, 100000] {
            assert_eq!(
                single(equivalent).row(i).unwrap(),
                single(&base).row(i).unwrap()
            )
        }
    }
    assert_ne!(single(&masked).id(), single(&updated).id());
    assert_ne!(
        axis.groups()[0].matrix_sha256,
        fixed.groups()[0].matrix_sha256
    );
    assert_ne!(
        updated.groups()[0].recipe_file.file_sha256,
        fixed.groups()[0].recipe_file.file_sha256
    );
    let a = document(&path);
    let b = document(write(
        dir,
        "r.toml",
        &format!(
            "# editorial\n{}",
            BYTEA
                .replace("1024", "4096")
                .replace("type = \"BYTEA\"", "type='bytea'")
                .replace(
                    "version = 1\nfamily = \"component\"",
                    "family='reference'\nversion=1"
                )
        ),
    ));
    assert_ne!(a["groups"][0]["recipe_file"], b["groups"][0]["recipe_file"]);
    assert_eq!(
        a["groups"][0]["base"]["recipe_sha256"],
        b["groups"][0]["base"]["recipe_sha256"]
    );
    assert_eq!(a["variants"], b["variants"]);
}

#[test]
fn axes_order_singletons_and_vector_parameters() {
    let temp = tempdir().unwrap();
    let d = temp.path();
    write(d, "r.toml", BYTEA);
    let grid = |body: &str| {
        load(matrix(
            d,
            "r.toml",
            "a.toml",
            &format!("[matrix.columns.payload]\n{body}"),
        ))
    };
    let a = grid("size_bytes=[4,8]\nnull_ratio=[0,0.5]");
    let b = grid("null_ratio=[0.0,0.5]\nsize_bytes=[4,8]");
    let c = grid("size_bytes=[8,4]\nnull_ratio=[0,0.5]\ncontent=['dispersed']");
    let ids = |s: &Selection| {
        s.variants()
            .iter()
            .map(|v| v.id().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&a), ids(&b));
    assert_eq!(a.groups()[0].matrix_sha256, b.groups()[0].matrix_sha256);
    let mut reversed = ids(&a);
    reversed.swap(0, 1);
    reversed.swap(2, 3);
    assert_eq!(reversed, ids(&c));
    write(d, "r.toml", ORDERS);
    let v = load(matrix(
        d,
        "r.toml",
        "v.toml",
        "[matrix.columns.status]\nweights=[[1,1,1,1],[10,40,45,5]]\n[matrix.columns.customer_id]\ndistribution=['uniform','hotspot']\ncardinality=[10,20]",
    ));
    assert_eq!(v.variants().len(), 8);
    let orders = document("matrices/orders.toml");
    assert_eq!(orders["summary"]["variants"], 9);
    assert_eq!(orders["variants"][0]["schema_changed"], true);
    assert_eq!(orders["variants"][1]["schema_changed"], false);
}

#[test]
fn suite_adds_independent_grids_and_rejects_identity_collisions() {
    let t = tempdir().unwrap();
    let d = t.path();
    write(d, "r.toml", BYTEA);
    write(d, "orders.toml", ORDERS);
    matrix(d, "r.toml", "a.toml", "[matrix]\nrows=[100000,1000]");
    matrix(
        d,
        "orders.toml",
        "b.toml",
        "[matrix.columns.metadata]\ndepth=[1,2,3]",
    );
    let suite = |files: &str| {
        write(
            d,
            "s.toml",
            &format!("format_version=1\n[suite]\nfiles=[{files}]"),
        )
    };
    let g = load(suite("'a.toml','b.toml'"));
    assert_eq!(
        g.variants().iter().map(Variant::name).collect::<Vec<_>>(),
        [
            "bytea",
            "bytea",
            "ecommerce_orders",
            "ecommerce_orders",
            "ecommerce_orders"
        ]
    );
    let e = invalid(&suite("'a.toml','r.toml'"));
    assert!(e.contains("a.toml") && e.contains("r.toml") && e.contains("duplicate effective"));
    for files in ["", "'b.toml','./b.toml'", "'missing.toml'", "'s.toml'"] {
        invalid(&suite(files));
    }
}

#[test]
fn one_bad_interaction_rejects_the_whole_selection() {
    let t = tempdir().unwrap();
    let d = t.path();
    write(
        d,
        "text.toml",
        include_str!("../../workloads/component/text.toml"),
    );
    let p = matrix(
        d,
        "text.toml",
        "bad.toml",
        "[matrix.columns.payload]\nmin_bytes=[1,8]\nmax_bytes=[4,9]",
    );
    let message = invalid(&p);
    for expected in ["bad.toml", "variant 2", "min_bytes\":8", "max_bytes\":4"] {
        assert!(message.contains(expected), "{message}")
    }
    assert_eq!(fs::read_dir(d).unwrap().count(), 2);
}

#[test]
fn plan_treatment_and_order_seed_cannot_change_source_values() {
    use etl_performance::config::Config;
    let base = include_str!("../../plans/preview.toml");
    let other = format!(
        "{}order_seed=55\nbackend='docker'\nimage_digest='sha256:{}'\n",
        base.replace("candidate = \"candidate\"", "candidate = \"next\"")
            .replace("[\"null\", \"ducklake\"]", "[\"null\"]"),
        "a".repeat(64)
    );
    let resolve = |text: &str| {
        let p = Config::parse(text)
            .unwrap()
            .resolve(Path::new("/lab/plans"), Overrides::default())
            .unwrap();
        Selection::resolve(Source::File(&root().join(GRID)), Some(p.plan())).unwrap()
    };
    let a = resolve(base);
    let b = resolve(&other);
    assert_ne!(a.summary().plan_sha256, b.summary().plan_sha256);
    assert_eq!(a.summary().rows_by_source["matrix.rows"][&100000], 16);
    for (x, y) in a.variants().iter().zip(b.variants()) {
        assert_eq!(x.id(), y.id());
        assert_eq!(x.row(7).unwrap(), y.row(7).unwrap());
    }
}

#[test]
fn reused_historical_bytea_matches_the_same_component_coordinates() {
    let suite = load("suites/historical.toml");
    assert_eq!(suite.variants().len(), 5);
    let g = load(GRID);
    for (h, i) in [(0, 28), (1, 20)] {
        assert_eq!(suite.variants()[h].id(), g.variants()[i].id());
        assert_eq!(
            suite.variants()[h].origin().recipe_sha256(),
            g.variants()[i].origin().recipe_sha256()
        );
    }
}

#[test]
fn nullability_is_derived_after_merging_only_when_undeclared() {
    let t = tempdir().unwrap();
    let d = t.path();
    let absent = BYTEA
        .replace("nullable = true\n", "")
        .replace("null_ratio = 0.10\n", "");
    write(d, "r.toml", &absent);
    let path = matrix(
        d,
        "r.toml",
        "axis.toml",
        "[matrix.columns.payload]\nnull_ratio=[0,1]",
    );
    let s = load(&path);
    assert!(!s.variants()[0].columns()[1].nullable);
    assert!(s.variants()[1].columns()[1].nullable);
    assert_eq!(s.variants()[1].row(1).unwrap()[1], Cell::Null);
    write(d, "r.toml", &format!("{absent}nullable=false\n"));
    assert!(invalid(&path).contains("variant 2"));
}

#[test]
fn legacy_array_preserves_the_plan_int4_headroom_limit() {
    use etl_performance::config::Config;
    let n = i32::MAX as u32 - 127;
    let input = format!(
        "exploratory=true\n{}",
        include_str!("../../plans/smoke.toml")
    );
    let p = Config::parse(&input)
        .unwrap()
        .resolve(
            Path::new("/lab/plans"),
            Overrides {
                width: Some(128),
                rows: Some(n),
                ..Overrides::default()
            },
        )
        .unwrap();
    let s = Selection::resolve(Source::PlanWidths, Some(p.plan())).unwrap();
    let row = single(&s).row(n).unwrap();
    let Cell::Int4Array(values) = &row[1] else {
        panic!()
    };
    assert_eq!(values.last(), Some(&Some(i32::MAX)));
}
