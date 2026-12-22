use etl_performance::{
    config::{Config, Overrides, Resolved},
    plan::{Destination, Mode, Plan, Scale},
};
use std::path::Path;
const SMOKE: &str = include_str!("../plans/smoke.toml");
const REFERENCE: &str = include_str!("../plans/reference.toml");

fn resolve(text: &str, overrides: Overrides) -> Resolved {
    Config::parse(text)
        .unwrap()
        .resolve(Path::new("/lab/plans"), overrides)
        .unwrap()
}

#[test]
fn stock_smoke_and_reference_grid() {
    let smoke = resolve(SMOKE, Overrides::default());
    // Independently encoded [1, experiment] at the fixed /lab/plans base.
    assert_eq!(
        smoke.plan().digest().hex(),
        "5c44f9203507e297a32dc7d12c52f3d21c730c23efec1759a23bd9506f93acdb"
    );
    let e = smoke.plan().experiment();
    assert_eq!(e.mode, Mode::Stock);
    assert_eq!(e.dataset.scale, Scale::Smoke);
    assert_eq!(e.destinations, [Destination::Null]);
    assert_eq!(e.child_timeout_s.get(), 600);
    let reference = resolve(REFERENCE, Overrides::default());
    assert_eq!(
        reference.plan().digest().hex(),
        "a61613616db2be8a9779591c2328246bec07c24ee13a41e9aee61cc8f226b583"
    );
    let e = reference.plan().experiment();
    assert_eq!(e.dataset.scale, Scale::Reference);
    assert_eq!(e.destinations.len() * e.dataset.widths.len(), 8);
    assert_eq!(e.warmups, 1);
}

#[test]
fn canonical_across_order_defaults_and_overrides() {
    let original = resolve(REFERENCE, Overrides::default());
    let text = REFERENCE
        .replace("[0, 8, 32, 128]", "[128, 0, 32, 8]")
        .replace("\"null\", \"ducklake\"", "\"ducklake\", \"null\"");
    let other = resolve(
        &format!("mode = 'stock'\nbackend = 'native'\n{text}"),
        Overrides {
            rows: Some(100000),
            ..Overrides::default()
        },
    );
    assert_eq!(original.plan().digest(), other.plan().digest());
    let json = serde_json::to_string(original.plan()).unwrap();
    let decoded: Plan = serde_json::from_str(&json).unwrap();
    assert_eq!(serde_json::to_string(&decoded).unwrap(), json);
    assert!(
        serde_json::from_str::<Plan>(&json.replace("\"schema_version\":1", "\"schema_version\":2"))
            .is_err()
    );
    assert!(serde_json::from_str::<Plan>(&json.replace("stock", "diagnostic")).is_err());
}

#[test]
fn meaningful_changes_are_hashed() {
    let stock = resolve(SMOKE, Overrides::default());
    for text in [
        SMOKE.replace("1000", "100000"),
        SMOKE.replace("[8]", "[32]"),
        SMOKE.replace("2f8e", "1f8e"),
        format!("{SMOKE}mode = 'diagnostic'\n"),
        format!("{SMOKE}child_timeout_s = 9\n"),
    ] {
        let changed = resolve(&text, Overrides::default());
        assert_ne!(changed.plan().digest(), stock.plan().digest());
    }
}

#[test]
fn invalid_inputs_are_rejected() {
    for text in [
        SMOKE.replace("schema_version = 1", "schema_version = 9"),
        SMOKE.replace("1000", "-1"),
        SMOKE.replace("1000", "999"),
        SMOKE.replace("1000", "9999999999999999999999999"),
        SMOKE.replace("1000", "0"),
        SMOKE.replace("[8]", "[1]"),
        SMOKE.replace("[8]", "[]"),
        SMOKE.replace("[8]", "[8, 8]"),
        SMOKE.replace("null", "bigquery"),
        SMOKE.replace("revision", "ref"),
        SMOKE.replace("../../etl", "https://example.com/etl"),
        SMOKE.replace("smoke-output", "../etl"),
        SMOKE.replace("smoke-output", "../../etl/unsafe"),
        SMOKE.replace("smoke-output", "some/../file"),
    ] {
        assert!(
            Config::parse(&text)
                .and_then(|c| c.resolve(Path::new("/lab/plans"), Overrides::default()))
                .is_err(),
            "{text}"
        );
    }
    for option in [
        "password = 'secret'",
        "postgres_version = '19'",
        "platform = 'macos'",
        "backend = 'docker'",
        "image_digest = 'sha256:bad'",
        "mode = 'profile'",
        "child_timeout_s = 0",
        "shutdown_grace_s = -1",
        "pairs = 6",
        "warmups = 1.2",
        "extension_root = 'ext'",
        "exploratory = 1",
        "bogus",
    ] {
        let text = format!("{SMOKE}{option}\n");
        assert!(
            Config::parse(&text)
                .and_then(|c| c.resolve(Path::new("/lab/plans"), Overrides::default()))
                .is_err(),
            "{option}"
        );
    }
}

#[test]
fn larger_exploratory_cells_require_int4_headroom() {
    let text = format!("exploratory = true\n{}", SMOKE.replace("[8]", "[128]"));
    let max = (i32::MAX - 127) as u32;
    assert_eq!(
        resolve(
            &text,
            Overrides {
                rows: Some(max),
                ..Overrides::default()
            }
        )
        .plan()
        .experiment()
        .dataset
        .scale,
        Scale::Exploratory
    );
    assert!(
        Config::parse(&text)
            .unwrap()
            .resolve(
                Path::new("/lab/plans"),
                Overrides {
                    rows: Some(max + 1),
                    ..Overrides::default()
                }
            )
            .is_err()
    );
}

#[test]
fn missing_required_keys_have_context_and_parse_errors_are_sanitized() {
    for key in [
        "schema_version",
        "revision",
        "etl_path",
        "rows",
        "output_root",
    ] {
        let partial = SMOKE
            .lines()
            .filter(|s| !s.starts_with(key))
            .collect::<Vec<_>>()
            .join("\n");
        let err = Config::parse(&partial)
            .unwrap()
            .resolve(Path::new("/lab/plans"), Overrides::default())
            .err()
            .unwrap();
        assert_eq!(err.field, key);
    }
    let err = Config::parse("extra = 'do-not-display'").err().unwrap();
    assert!(err.message.contains("Unknown field"));
    assert_eq!(err.line, Some(1));
    assert!(!format!("{err:?}").contains("do-not-display"));
}

#[test]
fn candidate_order_and_backend_identity_are_explicit() {
    let source = format!("{SMOKE}candidate = 'main'\n");
    let paired = resolve(&source, Overrides::default());
    let pairing = paired.plan().experiment().pairing.as_ref().unwrap();
    assert_eq!(pairing.pairs.get(), 12);
    assert_eq!(pairing.order_seed, 1329);
    assert_eq!(paired.local_refs().1, Some("main"));
    for addition in [
        "pairs = 6",
        "order_seed = 0",
        "backend = 'docker'\nimage_digest = 'sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'",
    ] {
        let other = resolve(&format!("{source}{addition}"), Overrides::default());
        assert_ne!(other.plan().digest(), paired.plan().digest());
    }
}

#[test]
fn positive_exploratory_rows_are_explicit_in_toml_and_overrides() {
    let exploratory = format!("exploratory = true\n{SMOKE}");
    for n in [
        1, 999, 1000, 1001, 10_000, 99_999, 100_000, 100_001, 1_000_000,
    ] {
        let config = exploratory.replace("rows = 1000", &format!("rows = {n}"));
        let direct = resolve(&config, Overrides::default());
        let overridden = resolve(
            &exploratory,
            Overrides {
                rows: Some(n),
                ..Overrides::default()
            },
        );
        let exp = direct.plan().experiment();
        assert_eq!(
            (exp.dataset.scale, exp.dataset.rows),
            (Scale::Exploratory, n)
        );
        assert_eq!(exp.warmups, 1);
        assert_eq!(direct.plan().digest(), overridden.plan().digest());
        assert_eq!(overridden.overrides(), ["rows"]);
        let strict = Config::parse(SMOKE).unwrap().resolve(
            Path::new("/lab/plans"),
            Overrides {
                rows: Some(n),
                ..Overrides::default()
            },
        );
        match n {
            1000 => assert_eq!(
                strict.unwrap().plan().experiment().dataset.scale,
                Scale::Smoke
            ),
            100_000 => assert_eq!(
                strict.unwrap().plan().experiment().dataset.scale,
                Scale::Reference
            ),
            _ => assert!(strict.is_err()),
        }
    }
    for n in ["-1", "0", "2147483648", "4294967296"] {
        let config = exploratory.replace("rows = 1000", &format!("rows = {n}"));
        assert!(
            Config::parse(&config)
                .and_then(|c| c.resolve(Path::new("/lab/plans"), Overrides::default()))
                .is_err()
        );
    }
    assert!(
        Config::parse(&format!("warmups = 0\n{exploratory}"))
            .unwrap()
            .resolve(Path::new("/lab/plans"), Overrides::default())
            .is_err()
    );
}
