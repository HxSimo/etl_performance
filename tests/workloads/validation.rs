use super::*;
use etl_performance::workloads::{Catalog, MAX_AXES, MAX_SUITE, MAX_VALUES};
use std::os::unix::fs::symlink;

#[test]
fn catalog_rejects_duplicate_identities_aliases_cycles_and_unreadable_inputs() {
    let t = tempdir().unwrap();
    let d = t.path();
    let file = write(d, "first.toml", BYTEA);
    write(d, "second.toml", &BYTEA.replace("bytea", "BYTEA"));
    assert!(Catalog::discover(d).err().unwrap().contains("duplicate"));
    write(
        d,
        "second.toml",
        &BYTEA.replace("version = 1\nfamily", "version = 2\nfamily"),
    );
    let c = Catalog::discover(d).unwrap();
    assert_eq!(c.entries().len(), 2);
    let list = ["bytea@2".to_owned(), "bytea@1".to_owned()];
    let s = Selection::resolve(Source::Named(&c, &list), None).unwrap();
    assert_eq!(s.variants()[0].version(), 2);
    fs::hard_link(&file, d.join("also.toml")).unwrap();
    assert!(Catalog::discover(d).is_err());
    let t = tempdir().unwrap();
    symlink(t.path(), t.path().join("loop")).unwrap();
    assert!(Catalog::discover(t.path()).is_err());
    symlink(file, t.path().join("link.toml")).unwrap();
    invalid(&t.path().join("link.toml"));
    fs::write(t.path().join("bad.toml"), [255]).unwrap();
    invalid(&t.path().join("bad.toml"));
    let catalog = Catalog::discover(&default_catalog()).unwrap();
    for entry in catalog.entries() {
        let s = load(&entry.file.path);
        assert_eq!(single(&s).name(), entry.name);
        assert!(single(&s).row(1).is_some());
    }
}

#[test]
fn structural_fields_unknown_parameters_and_bad_axes_fail_closed() {
    let t = tempdir().unwrap();
    let d = t.path();
    write(d, "r.toml", BYTEA);
    for body in [
        "[matrix]\nrows=[]",
        "[matrix]\nrows=[1,0]",
        "[matrix]\nrows=[2147483648]",
        "[matrix]\nrows=[100]\n[overrides]\nrows=100",
        "[matrix]\nseed=[1]",
        "[matrix.columns.nope]\nsize_bytes=[1]",
        "[matrix.columns.payload]\nsize_bytes=[1]\n[overrides.columns.payload]\nsize_bytes=3",
        "[matrix.columns.payload]\nsize_bytes=[1]\n[matrix.columns.PAYLOAD]\nsize_bytes=[2]",
        "[matrix.columns.payload]\nsize_bytes=3",
        "[overrides.columns.payload]\nsize_bytes=[3]",
        "[matrix.columns.payload]\nsize_bytes=[3,'4']",
        "[matrix.columns.payload]\nsize_bytes=[3,-1]",
        "[matrix.columns.payload]\nnull_ratio=[0,0.0]",
        "[matrix.columns.payload]\nnull_ratio=[0.0000001]",
        "[matrix.columns.payload]\nnull_ratio=[nan]",
        "[matrix.columns.payload]\nnull_ratio=[1.01]",
        "[matrix.columns.payload]\nnull_ratio=[-0.1]",
        "[matrix.columns.payload]\nnullable=[false]",
        "[matrix.columns.id]\nnull_ratio=[0.1]",
        "[matrix.columns.id]\nstep=[1,0]",
        "[matrix.columns.payload]\nname=['other']",
        "[matrix.columns.payload]\ngenerator=['choice']",
        "[matrix.columns.payload]\ntype=['TEXT']",
        "[matrix.columns.payload]\nprimary_key=[true]",
        "[matrix.columns.payload]\nwat=[1]",
        "[matrix.columns.payload]\ncardinality=[1]",
        "[matrix.columns.payload]\ncontent=['bad']",
        "[matrix.columns.payload]\nmax_bytes=[2]",
    ] {
        let error = invalid(&matrix(d, "r.toml", "bad.toml", body));
        assert!(error.contains("bad.toml"), "{body}: {error}");
    }
    write(d, "r.toml", ORDERS);
    for body in [
        "[matrix.columns.total_amount]\nmin=['1.0','1.00']",
        "[matrix.columns.status]\nweights=[1,2,3,4]",
        "[matrix.columns.customer_id]\ncardinality=[1,2]\ndistribution=['uniform','hotspot']",
        "[matrix.columns.metadata]\nsize_bytes=[32,100]\ndepth=[1,2]",
    ] {
        invalid(&matrix(d, "r.toml", "bad.toml", body));
    }
    assert_eq!(fs::read_dir(d).unwrap().count(), 2);
}

#[test]
fn invalid_domains_keys_and_unused_fields() {
    let t = tempdir().unwrap();
    let mut cases = Vec::new();
    for (from, to) in [
        ("format_version = 1", "format_version=2"),
        ("version = 1\nfamily", "version=0\nfamily"),
        ("component", "unknown"),
        ("payload", "ID"),
        ("payload", "bad.name"),
        ("payload", "tableoid"),
        ("BIGINT", "INT4"),
        ("step = 1", "step=-1"),
        ("step = 1", "step=9223372036854775807"),
        ("start = 1", "start=9223372036854775807"),
        ("primary_key = true", "primary_key=false"),
        ("nullable = true", "nullable=false"),
        ("nullable = true", "primary_key=true"),
        ("BYTEA", "TEXT"),
        ("binary", "extension"),
        ("binary", "SELECT *"),
        ("1024", "1048577"),
        ("100000", "0"),
        ("100000", "2147483648"),
        ("1024", "0.1"),
        ("1024", "'1'"),
    ] {
        cases.push(BYTEA.replace(from, to))
    }
    for (from, to) in [
        ("12,2", "19,2"),
        ("12,2", "0,0"),
        ("12,2", "2,3"),
        ("12,2", "3,2"),
        ("\"1.00\"", "1.00"),
        ("1.00", "1.000"),
        ("1.00", "1e-2"),
        ("1.00", "10001.00"),
        ("10000\ndistribution", "0\ndistribution"),
        ("10, 40, 45, 5", "0, 40, 45, 5"),
        ("10, 40, 45, 5", "1, 2"),
        ("EUR", "\\u0000"),
        ("USD", "EUR"),
        ("depth = 3", "depth=17"),
        ("512", "43"),
        ("2048", "9"),
        ("2024-01-01", "2023-02-29"),
        ("00Z", "00"),
        ("00Z", "60Z"),
        ("step_us = 1000000", "step_us=9223372036854775807"),
    ] {
        cases.push(ORDERS.replace(from, to))
    }
    for tail in [
        "sql='SELECT 1'",
        "step=1",
        "depth=1",
        "seed=1",
        "expression='now()'",
        "element_null_ratio=0.1",
    ] {
        cases.push(format!("{BYTEA}{tail}"))
    }
    for text in cases {
        let error = invalid(&write(t.path(), "bad.toml", &text));
        assert!(error.contains("bad.toml"));
    }
}

#[test]
fn exact_file_column_row_and_cell_limits() {
    let t = tempdir().unwrap();
    let d = t.path();
    let padded = format!("{BYTEA}#{}", "x".repeat(65535 - BYTEA.len()));
    assert_eq!(padded.len(), 65536);
    load(write(d, "r.toml", &padded));
    invalid(&write(d, "r.toml", &format!("{padded}x")));
    let key = include_str!("../../workloads/reference/key-only.toml");
    let wide = |columns: usize, size: usize| {
        let mut s = key.replace("100000", "1");
        for j in 1..columns {
            s.push_str(&format!("\n[[dataset.columns]]\nname='c{j}'\ntype='BYTEA'\ngenerator='binary'\nsize_bytes={size}\n"));
        }
        s
    };
    load(write(d, "r.toml", &wide(64, 0)));
    invalid(&write(d, "r.toml", &wide(65, 0)));
    let four = wide(5, 1048576);
    let exact = four.replacen("1048576", "1048563", 1);
    assert_eq!(
        single(&load(write(d, "r.toml", &exact))).bounds().row_bytes,
        4 << 20
    );
    invalid(&write(d, "r.toml", &four.replacen("1048576", "1048564", 1)));
    let data = exact.replace("rows = 1", "rows = 1048576");
    assert_eq!(
        single(&load(write(d, "r.toml", &data)))
            .bounds()
            .dataset_bytes,
        1 << 42
    );
    invalid(&write(
        d,
        "r.toml",
        &data.replace("rows = 1048576", "rows = 1048577"),
    ));
    let array = include_str!("../../workloads/historical/int4-array.toml");
    load(write(
        d,
        "r.toml",
        &array.replace("length = 8", "length = 4096"),
    ));
    invalid(&write(
        d,
        "r.toml",
        &array.replace("length = 8", "length = 4097"),
    ));
    invalid(&write(d, "r.toml", &array.replace("100000", "2147483647")));
}

#[test]
fn axes_values_suite_boundaries_and_compact_overflow() {
    let t = tempdir().unwrap();
    let d = t.path();
    write(
        d,
        "r.toml",
        include_str!("../../workloads/reference/wide.toml"),
    );
    let axes = |n: usize, values: usize| {
        let seq = (1..=values)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let body = (1..=n)
            .map(|i| format!("[matrix.columns.measure_{i:02}]\nstart=[{seq}]\n"))
            .collect::<String>();
        matrix(d, "r.toml", "a.toml", &body)
    };
    assert_eq!(load(axes(MAX_AXES, 1)).variants().len(), 1);
    invalid(&axes(MAX_AXES + 1, 1));
    assert_eq!(load(axes(1, MAX_VALUES)).variants().len(), MAX_VALUES);
    invalid(&axes(1, MAX_VALUES + 1));
    assert!(invalid(&axes(MAX_AXES, MAX_VALUES)).contains("overflow"));
    assert!(invalid(&axes(3, 10)).contains("1000 variants"));
    let mut files = Vec::new();
    for i in 0..=MAX_SUITE {
        let name = format!("{i}.toml");
        write(d, &name, &BYTEA.replace("bytea", &format!("case_{i}")));
        files.push(name);
    }
    let suite = |n| {
        write(
            d,
            "suite.toml",
            &format!("format_version=1\n[suite]\nfiles={:?}", &files[..n]),
        )
    };
    assert_eq!(load(suite(MAX_SUITE)).variants().len(), MAX_SUITE);
    invalid(&suite(MAX_SUITE + 1));
}

#[test]
fn normalization_and_identity_boundaries() {
    let t = tempdir().unwrap();
    let resolve = |text: &str| document(write(t.path(), "r.toml", text));
    let input = |d: &Value| d["variants"][0]["input_sha256"].clone();
    let recipe = |d: &Value| d["groups"][0]["base"]["recipe_sha256"].clone();
    let a = resolve(ORDERS);
    for (from, to) in [
        ("12,2", "12,3"),
        ("0.30", "0.31"),
        (
            "uniform\"\n\n[[dataset.columns]]",
            "hotspot\"\n\n[[dataset.columns]]",
        ),
        ("seed = 42", "seed = 43"),
        ("rows = 100000", "rows = 100001"),
    ] {
        let b = resolve(&ORDERS.replace(from, to));
        assert_ne!(input(&a), input(&b), "{from}");
        assert_ne!(recipe(&a), recipe(&b), "{from}");
    }
    let p = plan("smoke");
    let projected = |text: &str| {
        serde_json::to_value(
            Selection::resolve(
                Source::File(&write(t.path(), "r.toml", text)),
                Some(p.plan()),
            )
            .unwrap(),
        )
        .unwrap()
    };
    let x = projected(BYTEA);
    let y = projected(&BYTEA.replace("100000", "200000"));
    assert_eq!(input(&x), input(&y));
    assert_ne!(recipe(&x), recipe(&y));
}

#[test]
fn same_version_cannot_have_competing_definitions_in_a_suite() {
    let t = tempdir().unwrap();
    let d = t.path();
    write(d, "first.toml", BYTEA);
    write(d, "second.toml", &BYTEA.replace("1024", "64"));
    let p = write(
        d,
        "s.toml",
        "format_version=1\n[suite]\nfiles=['first.toml','second.toml']",
    );
    let error = invalid(&p);
    assert!(
        error.contains("bytea@1") && error.contains("first.toml") && error.contains("second.toml")
    );
}

#[test]
fn decimal_temporal_and_integer_extremes() {
    let dir = tempdir().unwrap();
    let resolve = |body: &str| {
        write(
            dir.path(),
            "edge.toml",
            &format!(
                "{}\n[[dataset.columns]]\nname='v'\n{body}\n",
                include_str!("../../workloads/reference/key-only.toml").replace("100000", "2")
            ),
        )
    };
    for (fields, expected) in [
        (
            "type='INT2'\ngenerator='sequence'\nstart=32767\nstep=-65535",
            Cell::Int2(-32768),
        ),
        (
            "type='NUMERIC(18,18)'\ngenerator='constant'\nvalue='-0.999999999999999999'",
            Cell::Numeric {
                units: -999999999999999999,
                scale: 18,
            },
        ),
        (
            "type='NUMERIC(18,0)'\ngenerator='constant'\nvalue='999999999999999999'",
            Cell::Numeric {
                units: 999999999999999999,
                scale: 0,
            },
        ),
        (
            "type='DATE'\ngenerator='time_sequence'\nstart='0001-01-01'\nstep_days=3652058",
            Cell::Date(2932896),
        ),
        (
            "type='TIMESTAMPTZ'\ngenerator='time_sequence'\nstart='1969-12-31T23:59:59.999999Z'\nstep_us=1",
            Cell::Timestamptz(0),
        ),
        (
            "type='REAL'\ngenerator='constant'\nvalue=16777216",
            Cell::Real(65536.0),
        ),
        (
            "type='DOUBLE PRECISION'\ngenerator='constant'\nvalue=-9007199254740992",
            Cell::Double(-35184372088832.0),
        ),
    ] {
        assert_eq!(single(&load(resolve(fields))).row(2).unwrap()[1], expected)
    }
    for fields in [
        "type='INT2'\ngenerator='sequence'\nstart=32768\nstep=-1",
        "type='INT2'\ngenerator='sequence'\nstart=-32768\nstep=-1",
        "type='TIMESTAMP'\ngenerator='time_sequence'\nstart='9999-12-31T23:59:59.999999'\nstep_us=1",
        "type='DATE'\ngenerator='time_sequence'\nstart='0001-01-01'\nstep_days=-1",
        "type='REAL'\ngenerator='constant'\nvalue=16777217",
        "type='DOUBLE PRECISION'\ngenerator='constant'\nvalue=-9007199254740993",
    ] {
        invalid(&resolve(fields));
    }
}

#[test]
fn product_ceiling_is_inclusive() {
    let t = tempdir().unwrap();
    let d = t.path();
    write(d, "r.toml", BYTEA);
    let list = |n| (1..=n).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    let grid = |rows, sizes| {
        matrix(
            d,
            "r.toml",
            "m.toml",
            &format!(
                "[matrix]\nrows=[{}]\n[matrix.columns.payload]\nsize_bytes=[{}]",
                list(rows),
                list(sizes)
            ),
        )
    };
    assert_eq!(load(grid(8, 64)).variants().len(), 512);
    assert!(invalid(&grid(9, 57)).contains("513 variants"));
}
