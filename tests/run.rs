//! Exercise the public parser and artifact protocol. No production executable
//! override is available, even to the opt-in test.
use etl_performance::Digest256;
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

const LAB: &str = env!("CARGO_BIN_EXE_etl-performance");
const REVISION: &str = "2f8ea8a4b5e17576470b25f6c2c44a2b9e55926f";

fn cli(path: &Path, args: &[&str], code: i32) -> Value {
    let output = Command::new(LAB)
        .arg("run")
        .arg(path)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(output.stderr.is_empty());
    assert_eq!(output.status.code(), Some(code), "{value}");
    value
}

#[test]
fn rejects_ambiguous_or_incompatible_inputs_before_preparation() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("plan.toml");
    let smoke = include_str!("../plans/smoke.toml").replace("../../etl", "checkout");
    fs::write(&path, &smoke).unwrap();
    for args in [
        &["--mode", "diagnostic"][..],
        &["--destination", "ducklake"],
        &["--matrix", "matrices/bytea-smoke.toml"],
        &[
            "--matrix",
            "matrices/bytea-smoke.toml",
            "--variant",
            "wrong",
        ],
        &["--variant", "invalid"],
        &["--workload", "matrices/bytea-smoke.toml"],
        &[
            "--width",
            "8",
            "--workload",
            "workloads/historical/int4-array.toml",
        ],
        &["--driver", "/tmp/fake"],
        &["--port", "5432"],
        &["--expected-row-count", "1"],
    ] {
        assert!(cli(&path, args, 2)["error"].is_object());
    }
    for plan in [
        smoke.replace("[8]", "[8,32]"),
        smoke.replace("[\"null\"]", "[\"null\",\"ducklake\"]"),
        format!("{smoke}\ncandidate='other'\npairs=2\n"),
    ] {
        fs::write(&path, plan).unwrap();
        assert!(cli(&path, &[], 2)["error"].is_object());
    }
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn failed_preparation_is_atomic_redacted_and_never_a_trial_sample() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("plan.toml");
    let smoke = include_str!("../plans/smoke.toml").replace("../../etl", "no-checkout");
    fs::write(&path, smoke).unwrap();
    let d = cli(
        &path,
        &["--workload", "workloads/historical/int4-array.toml"],
        3,
    );
    assert_eq!(d["stage"], "build");
    assert_eq!(d["passed"], false);
    assert_eq!(d["benchmark_sample"], false);
    assert_eq!(d["expected_rows"], 1000);
    assert_eq!(d["publication"], "published");
    assert!(d["driver"].is_null() && d["fixture"].is_null());
    assert!(!d.to_string().contains(root.path().to_str().unwrap()));
    let output = root.path().join("smoke-output");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(output.join("result.json")).unwrap()).unwrap(),
        d
    );
    assert!(!output.join("upstream.json").exists());
    assert!(!root.path().join(".etl-pg").exists());
    assert!(cli(&path, &[], 2)["error"].is_object());
}

fn real_evidence(doc: &Value) -> bool {
    doc["kind"] == "stock_null_qualification"
        && doc["passed"] == true
        && doc["publication"] == "published"
        && doc["expected_rows"] == 1000
        && doc["provenance"]["build"]["commit"] == REVISION
        && doc["provenance"]["build"]["mode"] == "stock"
        && doc["driver"]["process"]["group_released"] == true
        && doc["driver"]["process"]["exit_code"] == 0
        && doc["fixture"]["cluster"]["cleanup"] == "released"
        && doc["fixture"]["cluster"]["slots_at_release"] == json!({"active":0,"inactive":0})
        && doc["fixture"]["data_validated"] == true
        && doc["validation"]["completion"] == "passed"
}

#[test]
fn simulations_and_standalone_reports_cannot_qualify() {
    assert!(!real_evidence(&json!({"kind":"simulation","passed":true})));
    assert!(!real_evidence(
        &serde_json::from_str(include_str!("../docs/examples/stock-null.synthetic.json")).unwrap()
    ));
}

#[test]
#[ignore = "requires local pinned ETL dependencies and one explicitly selected isolated PG18 backend"]
fn real_stock_smoke_pair() {
    let checkout = fs::canonicalize(std::env::var("LAB_ETL_PATH").unwrap()).unwrap();
    let backend = std::env::var("LAB_STOCK_BACKEND").unwrap();
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("Private qualification root {}", root.display());
    let mut docs = Vec::new();
    for suffix in ["a", "b"] {
        let mut plan = include_str!("../plans/smoke.toml")
            .replace("../../etl", checkout.to_str().unwrap())
            .replace("smoke-output", suffix);
        let mut cmd = Command::new(LAB);
        let path = root.join(format!("{suffix}.toml"));
        cmd.arg("run").arg(&path).arg("--json");
        match backend.as_str() {
            "native" => {
                cmd.arg("--pg-bindir")
                    .arg(std::env::var("LAB_PG_BINDIR").unwrap());
            }
            "docker" => plan.push_str(&format!(
                "\nbackend='docker'\nimage_digest='{}'\n",
                std::env::var("LAB_PG_DIGEST").unwrap()
            )),
            _ => panic!("select native or docker"),
        }
        fs::write(path, plan).unwrap();
        let result = cmd.output().unwrap();
        let d: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert!(
            result.status.success() && real_evidence(&d),
            "failed at {}, see private output",
            d["stage"]
        );
        let output = root.join(suffix);
        let raw = fs::read(output.join("upstream.json")).unwrap();
        assert_eq!(d["driver"]["report_sha256"], Digest256::of(&raw).hex());
        let upstream: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(upstream["expected_row_count"], 1000);
        assert_eq!(upstream["copied_rows"], 1000);
        assert_eq!(upstream["destination_stats"]["table_rows"], 1000);
        assert_eq!(upstream["destination"], "null");
        assert_eq!(d["handoff"]["validation"], d["fixture"]["validation"]);
        assert_eq!(
            d,
            serde_json::from_slice::<Value>(&fs::read(output.join("result.json")).unwrap())
                .unwrap()
        );
        assert!(
            root.join(d["fixture"]["cluster"]["evidence"].as_str().unwrap())
                .join("release.json")
                .is_file()
        );
        docs.push(d);
    }
    for key in ["/trial_sha256", "/fixture/cluster/run_id"] {
        assert_ne!(docs[0].pointer(key), docs[1].pointer(key))
    }
    for key in [
        "/source/variant/variant_id",
        "/source/load_sql_sha256",
        "/fixture/validation/proof",
        "/provenance/build/executable_sha256",
        "/provenance/build/manifest_sha256",
    ] {
        assert!(docs[0].pointer(key).is_some());
        assert_eq!(docs[0].pointer(key), docs[1].pointer(key));
    }
}

#[test]
fn explicit_matrix_identity_and_rows_follow_the_resolved_plan() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("plan.toml");
    let smoke = include_str!("../plans/smoke.toml").replace("../../etl", "no-checkout");
    fs::write(&path, &smoke).unwrap();
    let matrix = root.path().join("matrix.toml");
    let source = fs::canonicalize("workloads/reference/narrow.toml").unwrap();
    fs::copy(source, root.path().join("recipe.toml")).unwrap();
    fs::write(
        &matrix,
        "format_version=1\n[workload]\nfile='recipe.toml'\n[matrix]\nrows=[23,2719]\n",
    )
    .unwrap();
    let file = matrix.to_str().unwrap();
    let inspect = |path: &Path| {
        let p = Command::new(LAB)
            .arg("plan")
            .arg(path)
            .args(["--workload", file, "--json"])
            .output()
            .unwrap();
        assert!(p.status.success());
        let d: Value = serde_json::from_slice(&p.stdout).unwrap();
        d["workload"]["variants"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["rows"] == 2719)
            .unwrap()["variant_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    fs::write(&path, format!("{smoke}\nexploratory=true\n")).unwrap();
    let selected = inspect(&path);
    let args = ["--matrix", file, "--variant", &selected];
    assert!(
        cli(
            &path,
            &["--matrix", file, "--variant", &selected, "--rows", "2719"],
            2
        )["error"]
            .is_object()
    );
    fs::write(&path, &smoke).unwrap();
    assert!(cli(&path, &args, 2)["error"].is_object());
    fs::write(&path, format!("{smoke}\nexploratory=true\n")).unwrap();
    let doc = cli(&path, &args, 3);
    assert_eq!(doc["source"]["plan_rows"], 1000);
    assert_eq!(doc["expected_rows"], 2719);
    assert_eq!(doc["source"]["variant"]["variant_id"], selected);
    assert_eq!(doc["stage"], "build");
}
