use super::*;
use crate::{
    config::Overrides,
    local,
    workloads::{Selection, Source},
};
use std::path::Path;

fn encoded(fields: &[(T, C)]) -> String {
    let mut data = (fields.len() as u16).to_be_bytes().to_vec();
    for (kind, cell) in fields {
        encode(&mut data, *kind, cell).unwrap();
    }
    data.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn externally_packed_rows_preserve_tags_presence_and_boundaries() {
    let key = (T::Bigint, C::Bigint(1));
    assert_eq!(
        encoded(&[key.clone(), (T::Int4, C::Int4(1))]),
        "000202010000000000000001010100000001"
    );
    assert_eq!(
        encoded(&[
            key.clone(),
            (T::Text, C::Text("é".into())),
            (T::Bytea, C::Bytea(vec![0, 255])),
            (T::Text, C::Null)
        ]),
        "000402010000000000000001030100000002c3a90a010000000200ff0300"
    );
    for (list, hex) in [
        (
            C::Int4Array(vec![Some(-1), None, Some(0)]),
            "00020201000000000000000105010000000301ffffffff000100000000",
        ),
        (C::Int4Array(vec![]), "000202010000000000000001050100000000"),
        (C::Null, "0002020100000000000000010500"),
    ] {
        assert_eq!(encoded(&[key.clone(), (T::Int4Array, list)]), hex);
    }
    // Python struct.pack('>...'), int.to_bytes(16, 'big', signed=True)
    // and json.dumps(sort_keys=True, ensure_ascii=False, separators=(',', ':')).
    let amount = T::Numeric {
        precision: 12,
        scale: 2,
    };
    assert_eq!(
        encoded(&[
            (T::Uuid, C::Uuid(std::array::from_fn(|i| i as u8))),
            (
                amount,
                C::Numeric {
                    units: 12345,
                    scale: 2
                }
            ),
            (
                amount,
                C::Numeric {
                    units: -12345,
                    scale: 2
                }
            ),
            (T::Date, C::Date(-1)),
            (T::Timestamp, C::Timestamp(-1)),
            (T::Timestamptz, C::Timestamptz(1)),
        ]),
        "00060b01000102030405060708090a0b0c0d0e0f090100020000000000000000000000000000303909010002ffffffffffffffffffffffffffffcfc70c01ffffffff0d01ffffffffffffffff04010000000000000001"
    );
    assert_eq!(
        encoded(&[
            (T::Int2, C::Int2(i16::MIN)),
            (T::Real, C::Real(-0.0)),
            (T::Double, C::Double(-1.25)),
            (T::Json, C::Json(r#"{ "z":1, "a":2 }"#.into())),
            (
                T::Jsonb,
                C::Jsonb(r#"{"z":10e-1,"a":[false,null,{"b":2.00,"a":"é"}]}"#.into())
            ),
            (
                T::TextArray,
                C::TextArray(vec![Some(String::new()), None, Some("é".into())])
            ),
        ]),
        "0006060180000701800000000801bff40000000000000e01000000107b20227a223a312c202261223a32207d0f01000000297b2261223a5b66616c73652c6e756c6c2c7b2261223a22c3a9222c2262223a327d5d2c227a223a317d1001000000030100000000000100000002c3a9"
    );
    let adjacent =
        |a: &str, b: &str| encoded(&[(T::Text, C::Text(a.into())), (T::Text, C::Text(b.into()))]);
    assert_eq!(adjacent("a", "bc"), "0002030100000001610301000000026263");
    assert_eq!(adjacent("ab", "c"), "0002030100000002616203010000000163");
}

#[test]
fn exact_json_numbers_escaped_keys_order_and_domain_limits() {
    use jsonb::canonical;
    assert_eq!(
        canonical(r#"{"\u0062":1.20e-2,"a":[1e+3,-0.00,true,{"ç":"\u00e9\n"}]}"#).unwrap(),
        r#"{"a":[1000,0,true,{"ç":"é\n"}],"b":0.012}"#
    );
    assert_ne!(
        canonical("9007199254740993.00000000000001"),
        canonical("9007199254740993")
    );
    assert_ne!(canonical("[1,2]"), canonical("[2,1]"));
    for bad in [
        "",
        "[1,]",
        "00",
        "1.",
        "1e129",
        "NaN",
        "-",
        "true false",
        r#"{"a":1,"a":2}"#,
    ] {
        assert!(canonical(bad).is_err(), "{bad}");
    }
    assert!(canonical(&format!("{}0{}", "[".repeat(21), "]".repeat(21))).is_err());
    let json = |cell| encoded(&[(T::Jsonb, cell)]);
    let null = json(C::Jsonb("null".into()));
    assert_ne!(json(C::Null), null);
    assert_ne!(json(C::Jsonb(r#""null""#.into())), null);
    for (kind, bad) in [
        (T::Bytea, C::Text("x".into())),
        (T::Real, C::Real(f32::NAN)),
        (T::Double, C::Double(f64::INFINITY)),
        (
            T::Numeric {
                precision: 2,
                scale: 1,
            },
            C::Numeric {
                units: 100,
                scale: 1,
            },
        ),
    ] {
        assert!(encode(&mut vec![], kind, &bad).is_err());
    }
}

fn smoke(source: Source<'_>) -> Selection {
    let input = local::resolve_file(Path::new("plans/smoke.toml"), Overrides::default()).unwrap();
    Selection::resolve(source, Some(input.plan())).unwrap()
}

fn proof(v: &Variant) -> Proof {
    let mut comparison = Comparison::new(v);
    for row in v.iter_rows() {
        comparison.row(&row.unwrap()).unwrap();
    }
    comparison.finish().unwrap()
}

#[test]
fn historical_typed_v1_digests() {
    for (width, hex) in [
        (
            0,
            "1909579acc1429bac46e58c86c242801cfd1d1c562b310e6e4c0adf807801c25",
        ),
        (
            8,
            "51da7e07a1931b14695f4bdf4afd02bc33a13f3b71da8197fd3da9cfeb6f8c2e",
        ),
        (
            32,
            "42337a1bad929a660ea041fba1168f02f35e5d7879bc0ba20c68be586de76ba5",
        ),
        (
            128,
            "4645a4cb9475f178e28c449b7b2e16b49b61fe7b37c8c18fad26cbbcf1c4bc44",
        ),
    ] {
        let s = smoke(Source::Width(width.try_into().unwrap()));
        let v = s.single(None).unwrap();
        let p = proof(v);
        assert!(p.matches(v));
        assert_eq!(p.encoding_version(), 1);
        assert_eq!(p.rows(), 1000);
        assert_eq!(p.key_sum.as_deref(), Some("500500"));
        assert_eq!(p.expected_sha256, hex);
        assert_eq!(p.expected_sha256(), hex);
        assert_eq!(p.observed_sha256(), hex);
    }
}

#[test]
fn bytea_proofs_preserve_v1_json_and_follow_identity_across_axis_order() {
    let s = smoke(Source::File(Path::new("matrices/bytea-smoke.toml")));
    let [a, b] = s.variants() else { panic!() };
    assert_eq!(schema(a), schema(b));
    assert_eq!((a.rows(), b.rows()), (1000, 1000));
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("reversed.toml");
    std::fs::write(
        dir.path().join("bytea.toml"),
        include_str!("../../../workloads/component/bytea.toml"),
    )
    .unwrap();
    std::fs::write(
        &file,
        include_str!("../../../matrices/bytea-smoke.toml")
            .replace("../workloads/component/bytea.toml", "bytea.toml")
            .replace("[0.1, 0.9]", "[0.9, 0.1]"),
    )
    .unwrap();
    let reversed = smoke(Source::File(&file));

    // Frozen Smoke observations from e87afc9, independent of Proof's serializer.
    for (v, other, id, input, nulls, payload, logical, canonical, digest) in [
        (
            a,
            b,
            "123ef6dbd4c2a1a82c07db4783520cc9ca2a08ea4e5bf24f3f4dd01c4e66d4cf",
            "fe6fac132a814f907bab8477869345748dc1ca36d0840ffdc21bbd4d1e53dbd6",
            107,
            228608,
            236608,
            246180,
            "1e367a4db22a98270e5e1c4ab447f24fe15fcddd044cce8c01e02a5d146d02df",
        ),
        (
            b,
            a,
            "c1971b7a8007e6ef13ba080ac5bb5a57a18680093944f08579063f02a9d5a4a9",
            "7be524b0b23f3e29fb243df8e3bf45d9f6ce104a720087206fd5d99ceeb7fc02",
            898,
            26112,
            34112,
            40520,
            "e69e71ca0dbe28d2208595cbde281df7803d7226011ef87e2e879b974fbd9fc1",
        ),
    ] {
        let p = proof(v);
        assert!(p.matches(v));
        assert!(!p.matches(other));
        let moved = reversed.single(Some(id)).unwrap();
        assert_ne!(moved.ordinal(), v.ordinal());
        assert!(p.matches(moved));
        assert_eq!(p.observed_sha256(), digest);
        let expected = serde_json::json!({
            "encoding_version": 1, "variant_id": id, "input_sha256": input,
            "recipe_sha256": "7b770cf0784bdc8f0b0fb3f80727c9be0b7937a7e7af53b68827caf0cfa16f93",
            "schema_sha256": "00638c356677fdbd6748308ba22e9754bd4e852c5826231254a5550cc0dd2484",
            "rows": 1000, "first_key": 1, "last_key": 1000, "key_sum": "500500",
            "columns": [
                {"nulls": 0, "logical_bytes": 8000, "min_bytes": 8, "max_bytes": 8,
                 "empty": 0, "at_least_1_kib": 0, "elements": 0, "null_elements": 0},
                {"nulls": nulls, "logical_bytes": payload, "min_bytes": 256, "max_bytes": 256,
                 "empty": 0, "at_least_1_kib": 0, "elements": 0, "null_elements": 0}
            ],
            "logical_bytes": logical, "canonical_bytes": canonical,
            "expected_sha256": digest, "observed_sha256": digest
        });
        assert_eq!(serde_json::to_value(p).unwrap(), expected);
    }
}

#[test]
fn finish_requires_all_rows_keys_and_matching_final_digests() {
    let s = smoke(Source::Width(0.try_into().unwrap()));
    let v = s.single(None).unwrap();
    let compare = |n| {
        let mut c = Comparison::new(v);
        for i in 1..=n {
            c.row(&v.row(i).unwrap()).unwrap();
        }
        c
    };
    assert_eq!(
        compare(v.rows() - 1).finish().unwrap_err().category,
        "row_count"
    );
    let mut interrupted = compare(1);
    let first = interrupted.row(&[]).unwrap_err();
    assert_eq!(interrupted.row(&v.row(2).unwrap()).unwrap_err(), first);
    assert_eq!(interrupted.finish().unwrap_err(), first);

    // Exercise final guards even when the per-row checks have succeeded.
    let mut missing = compare(v.rows());
    missing.last = None;
    assert_eq!(missing.finish().unwrap_err().category, "key_missing");
    let mut divergent = compare(v.rows());
    divergent.observed.update([0]);
    assert_eq!(divergent.finish().unwrap_err().category, "digest");
}

fn rejected(v: &Variant, observed: Vec<C>) -> Difference {
    let mut c = Comparison::new(v);
    let first = c.row(&observed).unwrap_err();
    assert_eq!(c.row(&v.row(1).unwrap()).unwrap_err(), first);
    assert_eq!(c.finish().unwrap_err(), first);
    first
}

#[test]
fn positional_oracle_rejects_compensated_drops_reordering_and_equal_length_edits() {
    let s = smoke(Source::File(Path::new("suites/smoke.toml")));
    let [scalar, low, high, orders, list] = s.variants() else {
        panic!()
    };
    for v in [scalar, orders] {
        let row = v.row(1).unwrap();
        let mut c = Comparison::new(v);
        c.row(&row).unwrap();
        assert_eq!(c.row(&row).unwrap_err().category, "key_order");
        assert_eq!(rejected(v, v.row(2).unwrap()).category, "key_position");
        assert_eq!(
            Comparison::new(v).finish().unwrap_err().category,
            "row_count"
        );
    }
    let mut swapped = orders.row(1).unwrap();
    swapped.swap(2, 8);
    assert_eq!(
        rejected(orders, swapped).column.as_deref(),
        Some("created_at")
    );
    for index in [0, 2, 4] {
        let mut row = orders.row(1).unwrap();
        match &mut row[index] {
            C::Uuid(id) => id[15] += 1,
            C::Timestamptz(us) => *us += 1,
            C::Numeric { units, .. } => *units += 1,
            _ => panic!(),
        }
        assert_eq!(
            rejected(orders, row).column.as_deref(),
            Some(orders.columns()[index].name.as_str())
        );
    }
    for cell in [
        C::Int4Array(vec![]),
        C::Int4Array(vec![None; 8]),
        C::Int4Array((2..=9).map(Some).collect()),
    ] {
        assert_eq!(rejected(list, vec![C::Bigint(1), cell]).element, Some(0));
    }
    let low_proof = proof(low);
    assert!(!low_proof.matches(high));
    assert!(!proof(high).matches(low));
    assert_eq!(rejected(low, high.row(1).unwrap()).category, "presence");
    assert_eq!(
        rejected(low, vec![C::Bigint(1), C::Bytea(vec![0; 1024])]).category,
        "length"
    );
    let mut value = low.row(1).unwrap();
    let C::Bytea(bytes) = &mut value[1] else {
        panic!()
    };
    bytes[0] ^= 1;
    assert_eq!(rejected(low, value).category, "value");
    // Exchange just the payloads. Keys, lengths and aggregate counts stay intact.
    let mut first = low.row(1).unwrap();
    let mut second = low.row(7).unwrap();
    std::mem::swap(&mut first[1], &mut second[1]);
    assert_eq!(rejected(low, first).category, "value");
}

#[test]
fn catalog_and_every_supported_rule_encode_present_and_absent_cells() {
    use crate::workloads::{Catalog, Family, default_catalog};
    let catalog = Catalog::discover(&default_catalog()).unwrap();
    for plan in ["smoke", "reference"] {
        let input = local::resolve_file(
            &Path::new("plans").join(format!("{plan}.toml")),
            Overrides::default(),
        )
        .unwrap();
        let mut count = 0;
        for family in [
            Family::Reference,
            Family::Component,
            Family::Application,
            Family::Historical,
        ] {
            let s =
                Selection::resolve(Source::Family(&catalog, family), Some(input.plan())).unwrap();
            for v in s.variants() {
                count += 1;
                for i in [1, 7, v.rows()] {
                    for (c, x) in v.columns().iter().zip(v.row(i).unwrap()) {
                        encode(&mut vec![], c.kind, &x).unwrap();
                    }
                }
            }
        }
        assert_eq!(count, 22);
    }

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("all.toml");
    let mut fields = Vec::new();
    for kind in [
        "INT2",
        "INT4",
        "BIGINT",
        "REAL",
        "DOUBLE PRECISION",
        "NUMERIC(18,3)",
    ] {
        let (lo, hi) = if kind.starts_with("NUMERIC") {
            ("'0.125'", "'8.901'")
        } else {
            ("-1", "3")
        };
        fields.push((kind, "constant", format!("value={lo}")));
        fields.push((kind, "uniform", format!("min={lo}\nmax={hi}")));
        if matches!(kind, "INT2" | "INT4" | "BIGINT") {
            fields.push((kind, "sequence", "start=-3\nstep=1".into()));
        }
    }
    for (kind, generator, args) in [
        ("UUID", "deterministic_uuid", ""),
        ("UUID", "foreign_reference", "cardinality=8"),
        (
            "UUID",
            "foreign_reference",
            "cardinality=9\ndistribution='hotspot'",
        ),
        ("TEXT", "choice", "values=['é',' a ']"),
        ("TEXT", "variable_text", "size_bytes=7"),
        ("BYTEA", "binary", "size_bytes=7"),
        ("JSON", "nested_json", "depth=2\nsize_bytes=64"),
        ("JSONB", "nested_json", "depth=16\nsize_bytes=180"),
        ("DATE", "time_sequence", "start='1969-12-31'\nstep_days=1"),
        (
            "TIMESTAMP",
            "time_sequence",
            "start='1969-12-31T23:59:59.999999'\nstep_us=1",
        ),
        (
            "TIMESTAMPTZ",
            "time_sequence",
            "start='1969-12-31T23:59:59.999999Z'\nstep_us=1",
        ),
        ("TEXT[]", "array", "length=4\nelement_null_ratio=1.0"),
        ("INT4[]", "array", "length=4\nelement_null_ratio=0.5"),
    ] {
        fields.push((kind, generator, args.into()));
    }
    for ratio in ["0.0", "0.5", "1.0"] {
        let mut doc = String::from(
            "format_version=1\n[dataset]\nname='all_cells'\nversion=1\nfamily='component'\nrows=64\nseed=42\n[[dataset.columns]]\nname='pk'\ntype='BIGINT'\ngenerator='sequence'\nprimary_key=true\nstart=-32\nstep=1\n",
        );
        for (i, (kind, generator, args)) in fields.iter().enumerate() {
            doc.push_str(&format!("[[dataset.columns]]\nname='c{i}'\ntype='{kind}'\ngenerator='{generator}'\nnullable=true\nnull_ratio={ratio}\n{args}\n"));
        }
        std::fs::write(&file, doc).unwrap();
        let s = Selection::resolve(Source::File(&file), None).unwrap();
        let p = proof(s.single(None).unwrap());
        for stats in &p.columns[1..] {
            match ratio {
                "0.0" => assert_eq!(stats.nulls, 0),
                "1.0" => assert_eq!(stats.nulls, 64),
                _ => assert!((1..64).contains(&stats.nulls)),
            }
        }
    }
}

#[test]
fn identical_octets_do_not_make_proofs_interchangeable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("renamed.toml");
    let other = include_str!("../../../workloads/reference/narrow.toml").replace("narrow", "other");
    std::fs::write(&path, other).unwrap();
    let a = smoke(Source::Width(0.try_into().unwrap()));
    let b = smoke(Source::File(&path));
    let x = a.single(None).unwrap();
    let y = b.single(None).unwrap();
    let p = proof(x);
    let q = proof(y);
    assert_eq!(p.observed_sha256, q.observed_sha256);
    assert_eq!(p.schema_sha256, q.schema_sha256);
    assert_eq!(p.input_sha256, q.input_sha256);
    assert!(!p.matches(y) && !q.matches(x));
}
