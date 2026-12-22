use super::*;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_etl-performance");
#[path = "tickets.rs"]
pub(super) mod tickets;
use tickets::TICKETS;

pub(super) fn invoke(dir: &Path, args: &[&str], code: i32) -> Value {
    let out = Command::new(BIN)
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/missing")
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(code),
        "{args:?} {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    if code != 0 {
        assert!(doc.get("error").is_some());
        assert!(doc.get("variants").is_none())
    }
    doc
}

#[test]
fn same_binary_discovers_new_recipe_and_observes_changes_only_on_reload() {
    let t = tempdir().unwrap();
    let dir = t.path();
    write(dir, "before.toml", BYTEA);
    let list = || invoke(dir, &["workload", "list", "--catalog", "."], 0);
    assert_eq!(list()["entries"].as_array().unwrap().len(), 1);
    let path = write(dir, "not-in-the-repository.toml", TICKETS);
    let inspect = || {
        invoke(
            dir,
            &["workload", "inspect", "not-in-the-repository.toml"],
            0,
        )
    };
    assert_eq!(list()["entries"][1]["name"], "support_tickets");
    let first = inspect();
    assert_eq!(first["variants"][0]["sort_key"], "ticket_no");
    let held = load(&path);
    let row = single(&held).row(7).unwrap();
    fs::write(&path, TICKETS.replace("size_bytes = 64", "size_bytes = 65")).unwrap();
    assert_ne!(
        inspect()["variants"][0]["variant_id"],
        first["variants"][0]["variant_id"]
    );
    assert_eq!(single(&held).row(7).unwrap(), row);
    assert_eq!(single(&held).id(), first["variants"][0]["variant_id"]);
}

#[test]
fn custom_names_column_order_and_independent_streams() {
    let t = tempdir().unwrap();
    let d = t.path();
    let path = write(d, "second.toml", TICKETS);
    let first = load(&path);
    let (a, b) = TICKETS
        .split_once("[[dataset.columns]]\nname = \"body\"")
        .unwrap();
    let (body, attachment) = b
        .split_once("[[dataset.columns]]\nname = \"attachment\"")
        .unwrap();
    let reordered = format!(
        "{a}[[dataset.columns]]\nname = \"attachment\"{attachment}\n[[dataset.columns]]\nname = \"body\"{body}"
    );
    fs::write(&path, &reordered).unwrap();
    let other = load(&path);
    assert_ne!(single(&first).id(), single(&other).id());
    for i in [1, 7, 1000] {
        let mut row = single(&first).row(i).unwrap();
        row.swap(1, 2);
        assert_eq!(single(&other).row(i).unwrap(), row);
    }
    fs::write(
        &path,
        reordered
            .replace("body", "reply")
            .replace("attachment", "file_bytes")
            .replace("support_tickets", "incoming"),
    )
    .unwrap();
    let result = invoke(d, &["workload", "inspect", "second.toml"], 0);
    assert_eq!(result["variants"][0]["columns"][1]["name"], "file_bytes");
    assert_eq!(result["variants"][0]["columns"][2]["name"], "reply");
    let longer = format!(
        "{}\n[[dataset.columns]]\nname='more'\ntype='INT4'\ngenerator='constant'\nvalue=7",
        TICKETS.replace("rows = 1000", "rows = 2000")
    );
    let extended = load(write(d, "other.toml", &longer));
    assert_ne!(single(&first).id(), single(&extended).id());
    for i in [1, 7, 1000] {
        assert_eq!(
            single(&first).row(i).unwrap(),
            single(&extended).row(i).unwrap()[..3]
        )
    }
}

#[test]
fn fresh_processes_agree_after_moving_the_directory() {
    if let Some(path) = std::env::var_os("WORKLOAD_VECTOR_CHILD") {
        let s = load(PathBuf::from(path));
        let v = single(&s);
        println!(
            "VECTOR {} {:?} {:?} {:?}",
            v.id(),
            v.row(1).unwrap(),
            v.row(7).unwrap(),
            v.row(1000).unwrap()
        );
        return;
    }
    let tmp = tempdir().unwrap();
    let before = tmp.path().join("before");
    let after = tmp.path().join("after");
    fs::create_dir(&before).unwrap();
    write(&before, "fresh.toml", TICKETS);
    matrix(
        &before,
        "fresh.toml",
        "grid.toml",
        "[matrix.columns.attachment]\nsize_bytes=[64]",
    );
    let probe = |d: &Path| {
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::fresh_processes_agree_after_moving_the_directory",
                "--nocapture",
            ])
            .env_clear()
            .env("WORKLOAD_VECTOR_CHILD", d.join("grid.toml"))
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .find(|line| line.starts_with("VECTOR "))
            .unwrap()
            .to_owned()
    };
    let a = probe(&before);
    let inspect = |d: &Path| invoke(d, &["workload", "inspect", "grid.toml"], 0);
    let doc = inspect(&before);
    fs::rename(&before, &after).unwrap();
    assert_eq!(a, probe(&after));
    assert_eq!(doc["variants"], inspect(&after)["variants"]);
    assert_ne!(
        doc["groups"][0]["recipe_file"]["path"],
        inspect(&after)["groups"][0]["recipe_file"]["path"]
    );
}

#[test]
fn plan_adapter_preserves_old_hash_and_rejects_explicit_conflicts() {
    let old = invoke(root(), &["plan", "plans/smoke.toml"], 0);
    let report = invoke(
        root(),
        &["plan", "plans/smoke.toml", "--workload", SMALL],
        0,
    );
    assert_eq!(old["plan"], report["plan"]);
    assert_eq!(report["workload"]["summary"]["variants"], 2);
    let aliases = invoke(
        root(),
        &["workload", "inspect", "--plan", "plans/smoke.toml"],
        0,
    );
    assert_eq!(aliases["groups"][0]["width"], 8);
    let array = invoke(root(), &["workload", "inspect", "--width", "32"], 0);
    assert_eq!(array["variants"][0]["columns"][1]["type"], "INT4[]");
    let grid = invoke(
        root(),
        &["workload", "inspect", GRID, "--plan", "plans/preview.toml"],
        0,
    );
    assert_eq!(grid["summary"]["executions"], 2304);
    let id = grid["variants"][4]["variant_id"].as_str().unwrap();
    let chosen = invoke(
        root(),
        &["workload", "inspect", GRID, "--variant-id", id],
        0,
    );
    assert_eq!(chosen["selected_variant_id"], id);
    for args in [
        vec![
            "plan",
            "plans/smoke.toml",
            "--workload",
            SMALL,
            "--width",
            "8",
        ],
        vec![
            "plan",
            "plans/preview.toml",
            "--workload",
            GRID,
            "--rows",
            "1000000",
        ],
        vec!["workload", "inspect", SMALL, "--width", "0"],
        vec!["workload", "inspect", GRID, "--family", "component"],
        vec!["workload", "inspect", SMALL, "--variant-id", id],
        vec!["workload", "inspect", "--reference", "bytea"],
        vec!["workload", "inspect", "--reference", "bytea@9"],
        vec![
            "workload",
            "inspect",
            "--reference",
            "bytea@1",
            "--reference",
            "bytea@1",
        ],
        vec!["workload", "inspect"],
    ] {
        invoke(root(), &args, 2);
    }
}

#[test]
fn catalog_family_references_and_suites_are_explicit() {
    let t = tempdir().unwrap();
    let d = t.path();
    let catalog = invoke(d, &["workload", "list"], 0);
    let entries = catalog["entries"].as_array().unwrap();
    assert!(entries.len() >= 22);
    assert!(
        entries
            .iter()
            .map(|e| e["file"]["path"].as_str().unwrap())
            .is_sorted()
    );
    for f in ["historical", "component", "reference", "application"] {
        let selected = invoke(d, &["workload", "inspect", "--family", f], 0);
        let expected = entries
            .iter()
            .filter(|e| e["family"] == f)
            .map(|e| &e["name"])
            .collect::<Vec<_>>();
        assert_eq!(selected["summary"]["variants"], expected.len());
        assert_eq!(
            selected["groups"]
                .as_array()
                .unwrap()
                .iter()
                .map(|g| &g["base"]["name"])
                .collect::<Vec<_>>(),
            expected
        );
    }
    let named = invoke(
        d,
        &[
            "workload",
            "inspect",
            "--reference",
            "narrow@1",
            "--reference",
            "bytea@1",
        ],
        0,
    );
    assert_eq!(named["groups"][0]["base"]["name"], "narrow");
    let s = invoke(
        root(),
        &[
            "workload",
            "inspect",
            "suites/smoke.toml",
            "--plan",
            "plans/smoke.toml",
        ],
        0,
    );
    assert_eq!(s["summary"]["variants"], 5);
    assert!(
        s["variants"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["rows"] == 1000)
    );
    let out = Command::new(BIN)
        .current_dir(root())
        .env_clear()
        .args(["workload", "inspect", GRID, "--plan", "plans/preview.toml"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success()
            && text.contains("2304 projected executions")
            && text.contains("#48 c6812d16")
    );
}

#[test]
fn cli_rows_preserve_explicit_exploration_and_plan_provenance() {
    for n in [
        1, 999, 1000, 1001, 10_000, 99_999, 100_000, 100_001, 1_000_000,
    ] {
        let rows = n.to_string();
        let args = [
            "plan",
            "plans/preview.toml",
            "--workload",
            "workloads/reference/key-only.toml",
            "--rows",
            &rows,
        ];
        let doc = invoke(root(), &args, 0);
        let workload = &doc["workload"];
        assert_eq!(doc["overrides"], json!(["rows"]));
        assert_eq!(doc["plan"]["experiment"]["dataset"]["scale"], "exploratory");
        assert_eq!(workload["summary"]["scale"], "exploratory");
        assert_eq!(workload["variants"][0]["rows"], n);
        assert_eq!(workload["variants"][0]["rows_source"], "plan.rows");
    }
    invoke(root(), &["plan", "plans/smoke.toml", "--rows", "10000"], 2);
    let tmp = tempdir().unwrap();
    write(tmp.path(), "base.toml", BYTEA);
    let fixed = matrix(
        tmp.path(),
        "base.toml",
        "fixed.toml",
        "[overrides]\nrows=10000",
    );
    let mut args = vec![
        "plan",
        "plans/preview.toml",
        "--workload",
        fixed.to_str().unwrap(),
    ];
    let doc = invoke(root(), &args, 0);
    assert_eq!(
        doc["workload"]["variants"][0]["rows_source"],
        "overrides.rows"
    );
    args.extend(["--rows", "10000"]);
    let conflict = invoke(root(), &args, 2);
    assert!(
        conflict["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--rows conflicts")
    );
    for n in ["0", "2147483648", "4294967296"] {
        invoke(root(), &["plan", "plans/preview.toml", "--rows", n], 2);
    }
}

#[test]
fn runtime_matrix_is_selected_by_id_after_reordering_both_axes() {
    let dir = tempdir().unwrap();
    let path = dir.path();
    write(path, "new.toml", TICKETS);
    let matrix = write(path, "m.toml", tickets::MATRIX);
    let first = invoke(path, &["workload", "inspect", "m.toml"], 0);
    let variants = first["variants"].as_array().unwrap();
    assert_eq!(variants.len(), 4);
    let chosen = variants
        .iter()
        .find(|v| {
            v["coordinates"]["columns.attachment.size_bytes"] == 128
                && v["coordinates"]["columns.body.null_ratio"] == 0.6
        })
        .unwrap();
    let id = chosen["variant_id"].as_str().unwrap();
    fs::write(
        &matrix,
        tickets::MATRIX
            .replace("[64, 128]", "[128, 64]")
            .replace("[0.1, 0.6]", "[0.6, 0.1]"),
    )
    .unwrap();
    let second = invoke(
        path,
        &["workload", "inspect", "m.toml", "--variant-id", id],
        0,
    );
    let s = load(&matrix);
    assert_eq!(second["selected_variant_id"], id);
    assert_ne!(
        s.single(Some(id)).unwrap().ordinal() as u64,
        chosen["ordinal"].as_u64().unwrap()
    );
    assert!(s.single(Some("4")).is_err());
    for v in s.variants() {
        let a = variants.iter().find(|a| a["variant_id"] == v.id()).unwrap();
        assert_eq!(a["columns"], json!(v.columns()));
        assert_eq!(a["coordinates"], json!(v.coordinates()));
    }
}

#[test]
fn fixture_rejects_conflicts_and_stale_ids_before_acquisition() {
    let t = tempdir().unwrap();
    let dir = t.path();
    write(
        dir,
        "plan.toml",
        "schema_version=1\netl_path='missing'\nrevision='HEAD'\noutput_root='unused'\nrows=1000\nwidths=[8]\n",
    );
    write(dir, "new.toml", TICKETS);
    write(dir, "m.toml", tickets::MATRIX);
    let s = load(dir.join("m.toml"));
    let plain = load(dir.join("new.toml"));
    assert_eq!(s.variants()[0].id(), single(&plain).id());
    let id = s
        .variants()
        .iter()
        .find(|v| v.id() != single(&plain).id())
        .unwrap()
        .id();
    for args in [
        vec!["--matrix", "m.toml"],
        vec!["--matrix", "m.toml", "--variant", "4"],
        vec!["--matrix", "m.toml", "--variant", id, "--width", "8"],
        vec!["--workload", "new.toml", "--width", "8"],
        vec![
            "--workload",
            "new.toml",
            "--matrix",
            "m.toml",
            "--variant",
            id,
        ],
        vec!["--matrix", "new.toml", "--variant", id],
        vec!["--matrix", "m.toml", "--variant", id, "--rows", "100000"],
        vec!["--workload", "m.toml"],
        vec!["--workload", "new.toml", "--variant", id],
    ] {
        let mut command = vec!["fixture", "plan.toml"];
        command.extend(args);
        invoke(dir, &command, 2);
        assert!(!dir.join(".etl-pg").exists());
    }
}
