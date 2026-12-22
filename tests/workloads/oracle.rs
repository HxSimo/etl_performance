use super::*;
use etl_performance::{plan::Workload, workloads::OracleError};

fn at(file: &str, i: u32) -> Vec<Cell> {
    single(&load(format!("workloads/{file}.toml")))
        .row(i)
        .unwrap()
}
fn uuid(prefix: u64, n: u64) -> Cell {
    Cell::Uuid(((u128::from(prefix) << 64) | u128::from(n)).to_be_bytes())
}

// Exact regression witnesses computed independently with hashlib and struct.pack.
// The temporary BIGINT domain has three equal bins, each 2^62 units wide.
fn three_quarters() -> String {
    include_str!("../../workloads/component/integers.toml")
        .replace("max = 9223372036854775807", "max = 4611686018427387903")
}

#[test]
fn uniform_bigint_rejection_regression() {
    let dir = tempdir().unwrap();
    let selection = load(write(dir.path(), "integers.toml", &three_quarters()));
    let v = single(&selection);
    let mut bins = [0; 3];
    for i in 1..=100_000 {
        let Cell::Bigint(value) = v.row(i).unwrap()[3] else {
            panic!()
        };
        let offset = i128::from(value) - i128::from(i64::MIN);
        bins[(offset >> 62) as usize] += 1;
    }
    assert_eq!(
        (bins, &v.row(2).unwrap()[3]),
        (
            [33_140, 33_367, 33_493],
            &Cell::Bigint(-6_717_327_568_263_160_315)
        )
    );
}

#[test]
fn uniform_decimal_rejection_regression() {
    let dir = tempdir().unwrap();
    let selection = load(write(
        dir.path(),
        "decimals.toml",
        include_str!("../../workloads/component/decimals.toml"),
    ));
    let v = single(&selection);
    let balance = |i| {
        let Cell::Numeric { units, scale: 6 } = v.row(i).unwrap()[2] else {
            panic!()
        };
        units
    };
    let count = (1..=100_000)
        .filter(|&i| balance(i) + 999_999_999_999_999_999 < 446_744_073_709_551_625)
        .count();
    assert_eq!((count, balance(38)), (22_218, -270_185_615_826_357_499));
}

#[test]
fn uniform_retries_are_local_to_one_column_and_position() {
    let dir = tempdir().unwrap();
    let integers = three_quarters();
    let numeric = load(write(dir.path(), "integers.toml", &integers));
    let orders = load("workloads/application/ecommerce_orders.toml");
    // Put the draw before the UUID, reference, choices, amount and nullable text.
    let (_, large) = integers.rsplit_once("[[dataset.columns]]").unwrap();
    let combined = ORDERS.replace("rows = 100000", "rows = 22").replacen(
        "[[dataset.columns]]",
        &format!("[[dataset.columns]]{large}\n[[dataset.columns]]"),
        1,
    );
    let mixed = load(write(dir.path(), "mixed.toml", &combined));
    let v = single(&mixed);
    // Row 22 rejects indices 0, 1 and 2. Row 2 rejects only index 0.
    assert_eq!(
        v.row(22).unwrap()[0],
        Cell::Bigint(-2_276_817_421_885_685_432)
    );
    assert_eq!(
        v.row(2).unwrap()[0],
        Cell::Bigint(-6_717_327_568_263_160_315)
    );
    let mut rows = v.iter_rows();
    for i in 1..=22 {
        let row = rows.next().unwrap().unwrap();
        assert_eq!(row[0], single(&numeric).row(i).unwrap()[3]);
        assert_eq!(row[1..], single(&orders).row(i).unwrap());
    }
    assert!(rows.next().is_none());
}

#[test]
fn uniform_double_reduces_integer_ticks_before_conversion() {
    // The first double_value rejection occurs at row 423 for seed 42.
    let Cell::Double(value) = at("component/floats", 423)[2] else {
        panic!()
    };
    assert_eq!(value.to_bits(), 0xc27f_fea3_73bc_1620);
}

// Independently computed with Python hashlib, integer arithmetic and struct.pack.
#[test]
fn signed_scaled_and_dyadic_vectors() {
    for (i, s, b, f, d, balance) in [
        (
            1,
            25541,
            -5610395028915200088,
            0xc652ac34,
            0xc2afec1369aa4184,
            -839973552145359646,
        ),
        (
            7,
            17757,
            -3100059534933445715,
            0xc59b5fd0,
            0x427180c7798f9a80,
            -714276868280981533,
        ),
        (
            100000,
            29306,
            -2770233496316644680,
            0xc776ece4,
            0x42bf4be8d2688442,
            -68188331166970451,
        ),
    ] {
        let id = Cell::Bigint(i.into());
        assert_eq!(
            at("component/integers", i),
            [
                id.clone(),
                Cell::Int2(s),
                Cell::Int4(i32::MIN),
                Cell::Bigint(b)
            ]
        );
        assert_eq!(
            at("component/floats", i),
            [
                id,
                Cell::Real(f32::from_bits(f)),
                Cell::Double(f64::from_bits(d))
            ]
        );
        assert_eq!(
            at("component/decimals", i)[2],
            Cell::Numeric {
                units: balance,
                scale: 6
            }
        );
    }
}

#[test]
fn orders_references_weights_clocks_and_uuid_order() {
    let orders = load("workloads/application/ecommerce_orders.toml");
    let v = single(&orders);
    let mut previous = [0; 16];
    for (i, customer, tenant, units, currency, notes) in [
        (1, 9447, 64, 458786, "USD", Some(1941)),
        (7, 3911, 16, 731351, "EUR", None),
        (100000, 9739, 5, 425983, "EUR", Some(1656)),
    ] {
        let row = v.row(i).unwrap();
        let delta = i64::from(i - 1);
        assert_eq!(row[0], uuid(0x6b7123814b574b71, i.into()));
        let Cell::Uuid(current) = row[0] else {
            panic!()
        };
        assert!(current > previous);
        previous = current;
        assert_eq!(row[1], uuid(0xa18fd63215bb97ee, customer));
        assert_eq!(
            at("application/saas", i)[1],
            uuid(0x3ce28cdc9f55a171, tenant)
        );
        assert_eq!(
            row[2],
            Cell::Timestamptz(1704067200000000 + delta * 1000000)
        );
        assert_eq!(row[3], Cell::Text("shipped".into()));
        assert_eq!(row[4], Cell::Numeric { units, scale: 2 });
        assert_eq!(row[5], Cell::Text(currency.into()));
        assert_eq!(
            match &row[7] {
                Cell::Text(s) => Some(s.len()),
                Cell::Null => None,
                _ => panic!(),
            },
            notes
        );
        assert_eq!(
            row[8],
            Cell::Timestamptz(1704067260000000 + delta * 1000000)
        );
        assert_eq!(
            at("component/temporal", i),
            [
                Cell::Bigint(i.into()),
                Cell::Date(11016 + delta as i32),
                Cell::Timestamp(1704067200123456 - delta),
                row[2].clone()
            ]
        );
    }
}

#[test]
fn bytes_text_and_null_streams() {
    let matrix = load(GRID);
    for (i, mask, length, ascii, first) in [
        (
            1,
            439085,
            260,
            "QbQQmMJ+",
            [0xd0, 0x5b, 0x10, 0xd0, 0xe6, 0x0c, 0xc9, 0x3e],
        ),
        (
            7,
            953889,
            99,
            "Hh8cgo1E",
            [0x47, 0x61, 0xbc, 0x5c, 0x60, 0x28, 0x75, 0xc4],
        ),
        (
            100000,
            41420,
            202,
            "ogjviShw",
            [0x68, 0x60, 0x63, 0x6f, 0xa2, 0x92, 0x61, 0xf0],
        ),
    ] {
        let row = at("component/text", i);
        let Cell::Text(text) = &row[1] else { panic!() };
        assert_eq!(text.len(), length);
        assert!(text.starts_with(ascii));
        let base = matrix.variants()[16].row(i).unwrap();
        let Cell::Bytea(bytes) = &base[1] else {
            panic!()
        };
        assert_eq!(&bytes[..8], first);
        if i == 1 {
            assert_eq!(
                &bytes[32..40],
                [0xb7, 0x8f, 0xe7, 0x0a, 0x6d, 0x7e, 0x8f, 0x63]
            )
        }
        for v in &matrix.variants()[16..32] {
            let row = v.row(i).unwrap();
            if mask < v.columns()[1].null_ppm {
                assert_eq!(row[1], Cell::Null)
            } else {
                let Cell::Bytea(b) = &row[1] else { panic!() };
                assert_eq!(&b[..64], bytes);
            }
        }
    }
    let text = load("matrices/text-fixed.toml");
    assert_eq!(
        text.variants()[0].row(1).unwrap()[1],
        Cell::Text("x".repeat(256))
    );
    assert_eq!(
        at("reference/heavy", 1)[1],
        Cell::Text("abcdefghijklmnopqrstuvwxyz".repeat(316)[..8192].into())
    );
}

#[test]
fn json_and_array_vectors_distinguish_nulls_and_empty_lists() {
    for (i, letter, nums, labels) in [
        (
            1,
            "a",
            vec![Some(1), Some(2), Some(3), Some(4), Some(5), None],
            vec![None, Some("v2"), Some("v3"), Some("v4")],
        ),
        (
            7,
            "g",
            vec![Some(7), Some(8), Some(9)],
            vec![Some("v7"), Some("v8"), None],
        ),
        (100000, "d", vec![Some(100000)], vec![]),
    ] {
        let docs = at("component/documents", i);
        let (Cell::Json(s), Cell::Jsonb(b)) = (&docs[1], &docs[2]) else {
            panic!()
        };
        assert_eq!(s, b);
        assert_eq!(s.len(), 512);
        let value: Value = serde_json::from_str(s).unwrap();
        assert_eq!(value["o"]["o"]["v"], json!([null, true, 1, "x"]));
        assert_eq!(value["o"]["o"]["pad"], letter.repeat(512 - 44));
        assert_eq!(
            at("component/arrays", i),
            [
                Cell::Bigint(i.into()),
                Cell::Int4Array(nums),
                Cell::TextArray(labels.into_iter().map(|s| s.map(String::from)).collect())
            ]
        );
    }
}

#[test]
fn historical_controls_have_one_based_exact_values_and_no_seed() {
    let arrays = load("matrices/arrays-1329.toml");
    for (index, width) in [0u16, 8, 32, 128].into_iter().enumerate() {
        let g =
            Selection::resolve(Source::Width(Workload::try_from(width).unwrap()), None).unwrap();
        let v = single(&g);
        assert_eq!(v.seed(), None);
        assert_eq!(v.columns().len(), 2);
        if width > 0 {
            assert_eq!(v.id(), arrays.variants()[index - 1].id())
        }
        for i in [1, 567, 100000] {
            let n = i as i32;
            let payload = if width == 0 {
                Cell::Int4(n)
            } else {
                Cell::Int4Array((n..n + i32::from(width)).map(Some).collect())
            };
            assert_eq!(v.row(i).unwrap(), [Cell::Bigint(i.into()), payload]);
        }
    }
    let historical = load("matrices/bytea-1312.toml");
    for (v, ppm) in historical.variants().iter().zip([900000, 100000]) {
        assert_eq!(v.columns()[1].null_ppm, ppm);
        assert!(matches!(
            v.columns()[1].rule,
            Rule::Binary {
                min_bytes: 64,
                max_bytes: 64,
                ..
            }
        ));
    }
}

#[test]
fn coverage_random_access_matches_iteration_out_of_order() {
    let s = load("suites/coverage.toml");
    for v in s.variants() {
        let first = v
            .iter_rows()
            .take(7)
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        for i in [7, 1, 6, 2, 5, 4, 3] {
            assert_eq!(v.row(i).unwrap(), first[i as usize - 1]);
        }
        assert!(v.row(v.rows()).is_ok());
        for position in [0, v.rows() + 1] {
            assert_eq!(
                v.row(position),
                Err(OracleError::PositionOutOfRange {
                    position,
                    rows: v.rows()
                })
            );
        }
    }
}

#[test]
fn exact_extremes_special_literals_and_nonleading_key() {
    let dir = tempdir().unwrap();
    let content = r#"format_version=1
[dataset]
name="edges"
version=1
family="component"
rows=3
[[dataset.columns]]
name="str"
type="text"
generator="choice"
values=["é'\\\n\t; $HOME"]
[[dataset.columns]]
name="key_col"
type="bigint"
primary_key=true
generator="sequence"
start=-9223372036854775808
step=9223372036854775807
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
"#;
    let s = load(write(dir.path(), "edge.toml", content));
    let v = single(&s);
    assert_eq!(v.sort_key(), "key_col");
    assert_eq!(
        v.row(3).unwrap(),
        [
            Cell::Text("é'\\\n\t; $HOME".into()),
            Cell::Bigint(i64::MAX - 1),
            Cell::Int4Array(vec![]),
            Cell::TextArray(vec![None, None]),
            Cell::Null
        ]
    );
}
