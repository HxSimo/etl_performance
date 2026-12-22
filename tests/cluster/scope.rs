use super::*;

fn configure(root: &Path, output: &str) {
    script(&root.join("docker"), docker::CLI);
    fs::write(root.join("case"), "fail-cleanup").unwrap();
    fs::write(root.join("plan.toml"),format!(
        "schema_version=1\netl_path='missing'\nrevision='HEAD'\noutput_root='{output}'\nrows=1000\nbackend='docker'\nimage_digest='sha256:{}'\n",
        "1".repeat(64))).unwrap();
}

fn invoke(root: &Path, plan: &str, id: Option<&str>) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_etl-performance"));
    cmd.current_dir(root)
        .env("PATH", root)
        .args(["cluster", plan, "--json"]);
    if let Some(id) = id {
        cmd.args(["--recover", id]);
    }
    let output = cmd.output().unwrap();
    assert!(output.stderr.is_empty());
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!json.to_string().contains(root.to_str().unwrap()));
    if json["cluster"].is_object() {
        let r = &json["cluster"];
        assert_eq!(r["benchmark_sample"], false);
        assert_eq!(output.status.success(), r["passed"] == true);
        return r.clone();
    }
    assert!(!output.status.success());
    json
}

fn start(root: &Path) -> Value {
    invoke(root, "plan.toml", None)
}
fn allocations(root: &Path) -> usize {
    fs::read_to_string(root.join("allocations"))
        .unwrap()
        .lines()
        .count()
}
fn pending(root: &Path) -> Value {
    let first = start(root);
    assert_eq!(first["error"], "helper", "{first}");
    assert!(first["cleanup"]["failed"].is_object());
    assert_eq!(allocations(root), 1);
    fs::write(root.join("forbid-allocation"), "").unwrap();
    first
}

#[test]
fn mkdir_does_not_hide_unresolved_scope() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    configure(root, "results/benchmark-001");
    let first = pending(root);
    let id = first["run_id"].as_str().unwrap();
    let log = root
        .join(first["evidence"].as_str().unwrap())
        .join("journal.jsonl");
    let journal = fs::read(&log).unwrap();
    let objects = fs::read(root.join("state")).unwrap();
    let initial_block = start(root);
    assert_eq!(initial_block["error"], "pending_recovery");
    assert_eq!(initial_block["run_id"], id);
    assert!(!root.join("results").exists());
    fs::create_dir(root.join("results")).unwrap();
    let blocked = start(root);
    let untouched =
        fs::read(&log).unwrap() == journal && fs::read(root.join("state")).unwrap() == objects;
    fs::write(root.join("case"), "ok").unwrap();
    let recover = invoke(root, "plan.toml", Some(id));
    eprintln!(
        "first {id}, same plan={}, after mkdir error={} id={} allocations={}, original proof intact={}, recovery={} error={}",
        first["plan_sha256"] == blocked["plan_sha256"],
        blocked["error"],
        blocked["run_id"],
        allocations(root),
        untouched,
        recover["passed"],
        recover["error"]
    );
    assert_eq!(blocked["plan_sha256"], first["plan_sha256"]);
    assert_eq!(blocked["error"], "pending_recovery");
    assert_eq!(blocked["run_id"], id);
    assert_eq!(allocations(root), 1);
    assert!(untouched);
    assert!(!root.join("results/.etl-pg").exists());
    assert_eq!(
        fs::read_dir(root.join(".etl-pg"))
            .unwrap()
            .filter(|e| e.as_ref().unwrap().path().is_dir())
            .count(),
        1
    );
    assert_eq!(recover["cleanup"], "released", "{recover}");
    assert_eq!(fs::read_to_string(root.join("state")).unwrap(), "{}");
    let prior = calls(root);
    assert_eq!(invoke(root, "plan.toml", Some(id))["passed"], true);
    assert_eq!(calls(root), prior);
    fs::remove_file(root.join("forbid-allocation")).unwrap();
    fs::write(root.join("case"), "partial").unwrap();
    let next = start(root);
    assert_ne!(next["run_id"], id);
    assert_eq!(next["cleanup"], "released");
    assert_eq!(allocations(root), 2);
    assert!(!root.join("results/benchmark-001").exists());
}

// Some fault tests deliberately leave the laboratory quarantined. Remove only
// the extra witness that names this disposable test directory's exact inode.
pub(super) struct Lab(tempfile::TempDir);
impl Lab {
    pub(super) fn path(&self) -> &Path {
        self.0.path()
    }
}
pub(super) fn lab() -> Lab {
    Lab(tempfile::tempdir().unwrap())
}
impl Drop for Lab {
    fn drop(&mut self) {
        remove_test_witness(self.path());
    }
}

fn remove_test_witness(parent: &Path) {
    use std::os::unix::fs::MetadataExt;
    let Ok(m) = parent.join(".etl-pg").symlink_metadata() else {
        return;
    };
    if !m.is_dir() {
        return;
    }
    let path = Path::new("/tmp").join(format!(
        ".etl-pg-{}-{}",
        m.uid(),
        etl_performance::Digest256::of(parent.as_os_str().as_encoded_bytes()).hex()
    ));
    let Ok(meta) = path.symlink_metadata() else {
        return;
    };
    assert!(meta.is_file() && meta.uid() == m.uid() && meta.nlink() == 1);
    let pin: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(pin["scope"]["dev"], m.dev());
    assert_eq!(pin["scope"]["ino"], m.ino());
    fs::remove_file(path).unwrap();
}

#[test]
fn nested_aliases_changed_plans_and_existing_result() {
    let dir = lab();
    let root = dir.path();
    configure(root, "results/a/b/final");
    let r = pending(root);
    let id = r["run_id"].as_str().unwrap();
    let original = fs::read_to_string(root.join("plan.toml")).unwrap();
    fs::create_dir(root.join("plans")).unwrap();
    let alias = original.replace("'missing'", "'../missing'").replace(
        "results/a/b/final",
        root.join("results/a/./b/final").to_str().unwrap(),
    );
    fs::write(root.join("plans/moved.toml"), alias).unwrap();
    fs::write(
        root.join("changed.toml"),
        original.replace("rows=1000", "rows=100000"),
    )
    .unwrap();
    fs::write(
        root.join("peer.toml"),
        original.replace("results/a/b/final", "results/sibling"),
    )
    .unwrap();
    for level in ["results", "results/a", "results/a/b"] {
        fs::create_dir(root.join(level)).unwrap();
        for path in ["plan.toml", "plans/moved.toml", "changed.toml", "peer.toml"] {
            let blocked = invoke(root, path, None);
            assert_eq!(blocked["error"], "pending_recovery", "{path} {blocked}");
            assert_eq!(blocked["run_id"], id);
            if path == "plans/moved.toml" {
                assert_eq!(blocked["plan_sha256"], r["plan_sha256"]);
            }
            if path == "plan.toml" {
                assert_eq!(blocked["evidence_parent_levels"], serde_json::json!([4]));
            }
        }
        assert!(!root.join(level).join(".etl-pg").exists());
    }
    assert_eq!(invoke(root, "changed.toml", Some(id))["error"], "identity");
    let result = root.join("results/a/b/final");
    fs::create_dir(&result).unwrap();
    fs::write(result.join("keep"), SECRET).unwrap();
    assert_eq!(start(root)["error"]["field"], "output_root");
    fs::write(root.join("case"), "ok").unwrap();
    for _ in 0..2 {
        let released = invoke(root, "plans/moved.toml", Some(id));
        assert_eq!(released["passed"], true, "{released}");
        assert_eq!(released["evidence_parent_levels"], serde_json::json!([4]));
        assert_eq!(start(root)["error"]["field"], "output_root");
    }
    assert_eq!(fs::read_to_string(result.join("keep")).unwrap(), SECRET);
    assert_eq!(allocations(root), 1);
}

fn native_plan(root: &Path, output: &str) {
    let config = fs::read_to_string(root.join("plan.toml"))
        .unwrap()
        .replace("'unused'", &format!("'{output}'"));
    fs::write(root.join("plan.toml"), config).unwrap();
}

#[test]
fn consecutive_process_owners_exclude_contenders_without_allocating() {
    let dir = lab();
    let root = dir.path();
    setup_helpers(
        root,
        "for i in $(seq 1 400); do test -f ../../../finish && break; sleep 0.02; done; exit 1",
    );
    for generation in 1..=2 {
        let owner = launch(root); // Wait for this owner's initdb barrier.
        let before = fs::read(root.join("active")).unwrap();
        let refused = cycle(root, &["--pg-bindir", "bin"]);
        let after = fs::read(root.join("active")).unwrap();
        fs::write(root.join("finish"), "").unwrap();
        let out = owner.wait_with_output().unwrap();
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["cluster"]["error"], "helper");
        assert_eq!(report["cluster"]["cleanup"], "released");
        assert_eq!(refused["error"], "active_owner");
        assert!(refused["run_id"].is_null());
        assert_eq!(before, after);
        // One scope index plus exactly one run per successful acquisition.
        assert_eq!(
            fs::read_dir(root.join(".etl-pg")).unwrap().count(),
            generation + 1
        );
        fs::remove_file(root.join("active")).unwrap();
        fs::remove_file(root.join("finish")).unwrap();
    }
}

#[test]
fn overlapping_owners_discover_original_lock_even_after_mkdir() {
    for abandoned in [false, true] {
        let dir = lab();
        let root = dir.path();
        setup_helpers(
            root,
            "for i in $(seq 1 800); do test -f ../../../finish && break; sleep 0.02; done; exit 1",
        );
        native_plan(root, "results/new");
        let mut first = launch(root); // initdb's file is the barrier, not a timing assumption.
        let run = run_folder(root);
        let id = run.file_name().unwrap().to_str().unwrap();
        let original_helper = fs::read(root.join("active")).unwrap();
        fs::create_dir(root.join("results")).unwrap();
        let args = ["--pg-bindir", "bin"];
        let recover = ["--pg-bindir", "bin", "--recover", id];
        for attempt in [&args[..], &recover[..]] {
            let denied = cycle(root, attempt);
            assert_eq!(denied["error"], "active_owner", "{denied}");
            assert_eq!(denied["evidence_parent_levels"], serde_json::json!([2]));
        }
        assert_eq!(fs::read(root.join("active")).unwrap(), original_helper);
        assert!(!root.join("results/.etl-pg").exists());
        if abandoned {
            first.kill().unwrap();
            first.wait().unwrap();
            assert_eq!(cycle(root, &args)["error"], "pending_recovery");
            assert_eq!(cycle(root, &recover)["passed"], false);
            fs::write(root.join("finish"), "").unwrap();
        } else {
            fs::write(root.join("finish"), "").unwrap();
            let done = first.wait_with_output().unwrap();
            let json: Value = serde_json::from_slice(&done.stdout).unwrap();
            assert_eq!(json["cluster"]["cleanup"], "released", "{json}");
        }
        for _ in 0..100 {
            if cycle(root, &recover)["passed"] == true {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(cycle(root, &recover)["passed"], true);
        assert!(!run.join("work").exists());
    }
}

// Build an actual native init failure with valid device/inode and owner
// records. Omit only the new binding field and re-chain the test snapshots in
// their original field order. No server, relay or post-1C fields are present.
fn legacy_fixture(root: &Path, parent: &Path) -> String {
    let r = cycle(root, &["--pg-bindir", "bin"]);
    assert_eq!(r["error"], "helper", "{r}");
    assert!(r["cleanup"]["failed"].is_object());
    let run = run_folder(parent);
    remove_test_witness(parent);
    let status = Command::new("python3")
        .args([
            "-c",
            r#"
import hashlib,json,sys,pathlib
path=pathlib.Path(sys.argv[1])
digest=lambda data:hashlib.sha256(data).hexdigest()
encode=lambda v:json.dumps(v,ensure_ascii=False,separators=(',',':')).encode()
chain=digest(b'etl-pg-v1')
records=[]
for record in path.read_bytes().splitlines():
    state=json.loads(record)[2]
    del state['binding']
    assert not {'reference','conflict','route'}.intersection(state)
    line=encode([chain,digest(encode(state)),state])+b'\n'
    records.append(line)
    chain=digest(line)
path.write_bytes(b''.join(records))
"#,
        ])
        .arg(run.join("journal.jsonl"))
        .status()
        .unwrap();
    assert!(status.success());
    fs::remove_file(run.join("work/test-blocker")).unwrap();
    r["run_id"].as_str().unwrap().into()
}

#[test]
fn legacy_journal_and_two_plausible_locations() {
    for duplicate in [false, true] {
        let dir = lab();
        let root = dir.path();
        setup_helpers(root, "touch test-blocker; exit 1");
        native_plan(root, "results/deep/last");
        let id = legacy_fixture(root, root);
        let log = run_folder(root).join("journal.jsonl");
        let before = fs::read(&log).unwrap();
        fs::create_dir(root.join("results")).unwrap();
        if duplicate {
            fs::rename(root.join(".etl-pg"), root.join("parked")).unwrap();
            legacy_fixture(root, &root.join("results"));
            fs::rename(root.join("parked"), root.join(".etl-pg")).unwrap();
        }
        for level in ["results", "results/deep"] {
            fs::create_dir_all(root.join(level)).unwrap();
            let denied = cycle(root, &["--pg-bindir", "bin"]);
            if duplicate {
                assert_eq!(denied["error"], "ambiguous_scope", "{denied}");
                assert_eq!(denied["evidence_parent_levels"], serde_json::json!([3, 2]));
            } else {
                assert_eq!(denied["error"], "pending_recovery", "{denied}");
                assert_eq!(denied["run_id"], id);
            }
            assert_eq!(fs::read(&log).unwrap(), before);
        }
        let recover = cycle(root, &["--pg-bindir", "bin", "--recover", &id]);
        if duplicate {
            assert_eq!(recover["error"], "ambiguous_scope");
            assert_eq!(fs::read(&log).unwrap(), before);
            assert!(run_folder(&root.join("results")).join("work").exists());
        } else {
            assert_eq!(recover["cleanup"], "released", "{recover}");
            assert!(fs::read(log).unwrap().starts_with(&before));
        }
    }
}

#[test]
fn displaced_scope_symlink_and_replaced_parent_cannot_authorize_work() {
    use std::os::unix::fs::symlink;
    let dir = lab();
    let root = dir.path();
    let parent = root.join("parent");
    fs::create_dir(&parent).unwrap();
    configure(root, "parent/results/out");
    let r = pending(root);
    let id = r["run_id"].as_str().unwrap();
    let sentinel = root.join("foreign");
    fs::create_dir(&sentinel).unwrap();
    fs::write(sentinel.join("keep"), SECRET).unwrap();
    let calls_before = calls(root);
    let refuse = || {
        for recover in [None, Some(id)] {
            let r = invoke(root, "plan.toml", recover);
            assert!(r["passed"] != true && !r["error"].is_null(), "{r}");
        }
        assert_eq!(calls(root), calls_before);
        assert_eq!(allocations(root), 1);
    };
    fs::rename(&parent, root.join("old")).unwrap();
    refuse();
    fs::create_dir(&parent).unwrap();
    refuse();
    fs::rename(root.join("old/.etl-pg"), parent.join(".etl-pg")).unwrap();
    refuse(); // The scope inode survived, its original parent did not.
    fs::rename(parent.join(".etl-pg"), root.join("old/.etl-pg")).unwrap();
    fs::remove_dir(&parent).unwrap();
    fs::rename(root.join("old"), &parent).unwrap();
    symlink(&sentinel, parent.join("results")).unwrap();
    refuse();
    fs::remove_file(parent.join("results")).unwrap();
    fs::create_dir(parent.join("results")).unwrap();
    symlink(&sentinel, parent.join("results/.etl-pg")).unwrap();
    refuse();
    fs::remove_file(parent.join("results/.etl-pg")).unwrap();
    symlink(&sentinel, parent.join("results/out")).unwrap();
    refuse();
    fs::remove_file(parent.join("results/out")).unwrap();
    fs::write(parent.join("results/out"), SECRET).unwrap();
    fs::write(root.join("case"), "ok").unwrap();
    assert_eq!(invoke(root, "plan.toml", Some(id))["passed"], true);
    for path in [parent.join("results/out"), sentinel.join("keep")] {
        assert_eq!(fs::read_to_string(path).unwrap(), SECRET);
    }
}

#[test]
fn independent_sibling_scopes_can_run_concurrently_despite_common_history() {
    let dir = lab();
    let root = dir.path();
    setup_helpers(root, "exit 1");
    assert_eq!(cycle(root, &["--pg-bindir", "bin"])["cleanup"], "released");
    let left = root.join("left");
    let right = root.join("right");
    for path in [&left, &right] {
        fs::create_dir(path).unwrap();
        setup_helpers(
            path,
            "for i in $(seq 1 800); do test -f ../../../finish && break; sleep 0.02; done; exit 1",
        );
    }
    let one = launch(&left);
    let two = launch(&right);
    let a = run_folder(&left);
    let b = run_folder(&right);
    assert_ne!(a.file_name(), b.file_name());
    for path in [&left, &right] {
        fs::write(path.join("finish"), "").unwrap();
    }
    for child in [one, two] {
        let done = child.wait_with_output().unwrap();
        let json: Value = serde_json::from_slice(&done.stdout).unwrap();
        assert_eq!(json["cluster"]["cleanup"], "released", "{json}");
    }
    assert!(!a.join("work").exists() && !b.join("work").exists());
}

#[test]
fn new_directories_cannot_clear_a_recorded_identity_conflict() {
    let dir = lab();
    let root = dir.path();
    configure(root, "results/deep/out");
    docker_server(root, 333, 1234);
    fs::write(root.join("port"), "54321").unwrap();
    fs::write(root.join("case"), "between").unwrap();
    let first = start(root);
    assert_eq!(first["error"], "identity_conflict", "{first}");
    let id = first["run_id"].as_str().unwrap();
    let snapshot = last_snapshot(root);
    let objects = fs::read(root.join("state")).unwrap();
    let before = calls(root);
    fs::create_dir_all(root.join("results/deep")).unwrap();
    fs::write(root.join("case"), "ok").unwrap();
    docker_server(root, 333, 1234);
    assert_eq!(start(root)["error"], "pending_recovery");
    let again = invoke(root, "plan.toml", Some(id));
    assert_eq!(again["error"], "identity_conflict");
    assert_eq!(last_snapshot(root), snapshot);
    assert_eq!(fs::read(root.join("state")).unwrap(), objects);
    assert_eq!(calls(root), before);
    assert_eq!(allocations(root), 1);
    assert!(!root.join("results/deep/.etl-pg").exists());
}

#[test]
fn a_reused_scope_checks_the_longer_prefix_known_at_the_next_launch() {
    let dir = lab();
    let root = dir.path();
    configure(root, "results/out");
    fs::write(root.join("case"), "partial").unwrap();
    assert_eq!(start(root)["cleanup"], "released");
    let results = root.join("results");
    fs::create_dir(&results).unwrap();
    fs::write(root.join("case"), "fail-cleanup").unwrap();
    let second = start(root);
    assert_eq!(second["evidence_parent_levels"], serde_json::json!([2]));
    assert_eq!(allocations(root), 2);
    let id = second["run_id"].as_str().unwrap();
    fs::rename(&results, root.join("saved")).unwrap();
    fs::create_dir(&results).unwrap();
    fs::write(results.join("foreign"), SECRET).unwrap();
    let prior = calls(root);
    for recover in [None, Some(id)] {
        let refused = invoke(root, "plan.toml", recover);
        assert_eq!(refused["error"], "ambiguous_scope", "{refused}");
    }
    assert_eq!(allocations(root), 2);
    assert_eq!(calls(root), prior);
    assert_eq!(fs::read_to_string(results.join("foreign")).unwrap(), SECRET);
    fs::rename(&results, root.join("unrelated")).unwrap();
    fs::rename(root.join("saved"), &results).unwrap();
    fs::write(root.join("case"), "ok").unwrap();
    assert_eq!(invoke(root, "plan.toml", Some(id))["passed"], true);
}
