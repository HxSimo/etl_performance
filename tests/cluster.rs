use serde_json::Value;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

const SECRET: &str = "DO_NOT_RETAIN_FROM_POSTGRES_1557";

fn plan(dir: &Path, extra: &str) {
    fs::write(dir.join("plan.toml"), format!(
        "schema_version=1\netl_path='missing'\nrevision='HEAD'\noutput_root='unused'\nrows=1000\n{extra}\n"
    )).unwrap();
}

fn cycle(dir: &Path, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_etl-performance"))
        .current_dir(dir)
        .env("PGPASSWORD", SECRET)
        .env("PGHOST", SECRET)
        .env("COMPOSE_FILE", SECRET)
        .env("DOCKER_HOST", SECRET)
        .args(["cluster", "plan.toml", "--json"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&output.stdout).contains(SECRET));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report["cluster"].is_object(), "{report}");
    assert_eq!(
        output.status.success(),
        report["cluster"]["passed"] == true,
        "{report}"
    );
    assert_eq!(report["cluster"]["benchmark_sample"], false);
    assert!(!dir.join("unused").exists());
    report["cluster"].clone()
}

#[test]
fn missing_tools_and_untrusted_paths_cannot_start_a_cluster() {
    let dir = tempfile::tempdir().unwrap();
    plan(dir.path(), "pg_bindir='bin'");
    fs::create_dir(dir.path().join("bin")).unwrap();
    let tool = dir.path().join("bin/postgres");
    fs::write(
        &tool,
        format!("#!/bin/sh\ntouch {}/ran\n", dir.path().display()),
    )
    .unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
    for args in [&[][..], &["--pg-bindir", "absent"]] {
        let report = cycle(dir.path(), args);
        assert_eq!(report["execution"], "missing_capability");
        assert!(!dir.path().join("ran").exists());
    }
}

#[test]
fn wrong_version_and_sensitive_diagnostics_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    plan(dir.path(), "");
    fs::create_dir(dir.path().join("bin")).unwrap();
    for name in ["postgres", "initdb", "psql"] {
        let tool = dir.path().join("bin").join(name);
        fs::write(
            &tool,
            format!("#!/bin/sh\necho {SECRET} >&2\necho '{name} (PostgreSQL) 19.0 {SECRET}'\n"),
        )
        .unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let report = cycle(dir.path(), &["--pg-bindir", "bin"]);
    assert_eq!(report["error"], "wrong_version");
    assert_ne!(report["cleanup"], "unverified");
}

fn twice(extra: &str, args: &[&str]) {
    let dir = tempfile::tempdir().unwrap().keep();
    eprintln!("Retained lifecycle evidence in {}", dir.display());
    plan(&dir, extra);
    let mut previous = Value::Null;
    for _ in 0..2 {
        let report = cycle(&dir, args);
        eprintln!("{report}");
        assert_eq!(report["passed"], true, "{report}");
        assert_eq!(report["cleanup"], "released");
        assert_eq!(report["server"]["slots"], 0);
        assert_eq!(report["server"]["settings"]["server_version_num"], "180007");
        assert_ne!(
            previous["server"]["system_identifier"],
            report["server"]["system_identifier"]
        );
        assert_ne!(previous["run_id"], report["run_id"]);
        assert!(
            !dir.join(report["evidence"].as_str().unwrap())
                .join("work")
                .exists()
        );
        previous = report;
    }
}

#[test]
#[ignore = "set LAB_PG_BINDIR to a trusted PostgreSQL 18.7 bin directory"]
fn real_native() {
    twice(
        "",
        &["--pg-bindir", &std::env::var("LAB_PG_BINDIR").unwrap()],
    );
}

#[test]
#[ignore = "set LAB_PG_DIGEST to an already local postgres repository digest including sha256:"]
fn real_compose() {
    twice(
        &format!(
            "backend='docker'\nimage_digest='{}'",
            std::env::var("LAB_PG_DIGEST").unwrap()
        ),
        &[],
    );
}

#[path = "cluster/docker.rs"]
mod docker;

fn fake_docker(root: &Path, case: &str, port: u16) -> Value {
    plan(
        root,
        &format!(
            "backend='docker'\nimage_digest='sha256:{}'\nsetup_timeout_s={}",
            "1".repeat(64),
            if case == "wait" { 2 } else { 60 }
        ),
    );
    fs::write(root.join("docker"), docker::CLI).unwrap();
    fs::set_permissions(root.join("docker"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(root.join("case"), case).unwrap();
    fs::write(root.join("port"), port.to_string()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_etl-performance"))
        .current_dir(root)
        .env("PATH", root)
        .env("PGPASSWORD", SECRET)
        .env("DOCKER_HOST", SECRET)
        .env("COMPOSE_FILE", SECRET)
        .args(["cluster", "plan.toml", "--json"])
        .output()
        .unwrap();
    assert!(output.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&output.stdout).contains(SECRET));
    serde_json::from_slice::<Value>(&output.stdout).unwrap()["cluster"].clone()
}

#[test]
fn reconcile_partial_compose_and_cancellation_without_host_postgres() {
    for case in [
        "partial",
        "cancel-network",
        "cancel-volume",
        "cancel-container",
        "cancel-started",
        "wait",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let report = fake_docker(dir.path(), case, 54321);
        assert_eq!(
            report["execution"],
            match case {
                "partial" => "failed",
                "wait" => "timed_out",
                _ => "cancelled",
            },
            "{case} {report}"
        );
        assert_eq!(report["cleanup"], "released", "{case} {report}");
        assert_eq!(fs::read_to_string(dir.path().join("state")).unwrap(), "{}");
    }
}

#[test]
fn wrong_compose_identity_never_authorizes_stop_or_deletion() {
    for case in ["wrong-mount", "wrong-image", "fail-cleanup"] {
        let dir = tempfile::tempdir().unwrap();
        let report = fake_docker(dir.path(), case, 54321);
        assert_eq!(report["passed"], false);
        assert_eq!(
            report["error"],
            match case {
                "wrong-mount" => "mount",
                "wrong-image" => "identity",
                _ => "helper",
            },
            "{report}"
        );
        assert!(
            report["failures"].as_array().unwrap().len() >= 2,
            "{report}"
        );
        let state = fs::read_to_string(dir.path().join("state")).unwrap();
        assert!(state.contains("network") && state.contains("volume"));
        assert_eq!(state.contains("container"), case != "fail-cleanup");
        let blocked = cycle(dir.path(), &[]);
        assert_eq!(blocked["error"], "pending_recovery");
    }
}

fn server(system: u64, data: &str, socket: &str, port: u16, listen: &str) -> Value {
    serde_json::json!({"system_identifier":system.to_string(),"start_epoch_s":1234,"slots":0,
        "settings":{"server_version":"18.7","server_version_num":"180007","data_directory":data,
        "unix_socket_directories":socket,"listen_addresses":listen,"port":port.to_string(),
        "collate":"C","ctype":"C","server_encoding":"UTF8","timezone":"UTC","wal_level":"logical",
        "fsync":"on","full_page_writes":"on","synchronous_commit":"on","jit":"off","max_connections":"32",
        "max_wal_senders":"8","max_replication_slots":"8","shared_buffers":"128MB","max_wal_size":"256MB",
        "min_wal_size":"80MB","password_encryption":"scram-sha-256"}})
}

#[test]
#[ignore = "uses a disposable loopback listener for the simulated Docker transport"]
fn simulated_compose_cycles() {
    use std::io::{Read, Write};
    let dir = tempfile::tempdir().unwrap();
    for system in [111, 222, 333] {
        let socket = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = socket.local_addr().unwrap().port();
        let responder = std::thread::spawn(move || {
            let (mut stream, _) = socket.accept().unwrap();
            let mut request = [0; 8];
            stream.read_exact(&mut request).unwrap();
            assert_eq!(request, [0, 0, 0, 8, 4, 210, 22, 47]);
            stream.write_all(b"N").unwrap();
        });
        fs::write(dir.path().join("system"), system.to_string()).unwrap();
        fs::write(
            dir.path().join("server"),
            server(
                system,
                "/var/lib/postgresql/18/docker",
                "/var/run/postgresql",
                5432,
                "*",
            )
            .to_string(),
        )
        .unwrap();
        let case = if system == 333 { "fail-stop" } else { "ok" };
        let report = fake_docker(dir.path(), case, port);
        assert_eq!(report["execution"], "succeeded", "{report}");
        if case == "fail-stop" {
            assert_eq!(report["passed"], false);
            assert_eq!(report["cleanup"]["failed"]["first"], "container");
            fs::write(dir.path().join("case"), "ok").unwrap();
            let recovered = Command::new(env!("CARGO_BIN_EXE_etl-performance"))
                .current_dir(dir.path())
                .env("PATH", dir.path())
                .args([
                    "cluster",
                    "plan.toml",
                    "--json",
                    "--recover",
                    report["run_id"].as_str().unwrap(),
                ])
                .output()
                .unwrap();
            let value: Value = serde_json::from_slice(&recovered.stdout).unwrap();
            assert_eq!(value["cluster"]["cleanup"], "released", "{value}");
            assert_eq!(fs::read_to_string(dir.path().join("state")).unwrap(), "{}");
        } else {
            assert_eq!(report["passed"], true, "{report}");
        }
        assert_eq!(report["server"]["system_identifier"], system.to_string());
        responder.join().unwrap();
    }
}

fn script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn fake_tools(dir: &Path) {
    let deps = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned();
    let hook = fs::read_dir(&deps)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("libsignal_hook-")
                && p.extension().is_some_and(|s| s == "rlib")
        })
        .unwrap();
    let status = Command::new("rustc")
        .args(["--edition=2024", "tests/cluster/postmaster.rs", "-L"])
        .arg(format!("dependency={}", deps.display()))
        .arg("--extern")
        .arg(format!("signal_hook={}", hook.display()))
        .arg("-o")
        .arg(dir.join("postgres"))
        .status()
        .unwrap();
    assert!(status.success());
    fs::set_permissions(dir.join("postgres"), fs::Permissions::from_mode(0o700)).unwrap();
    script(
        &dir.join("initdb"),
        r#"#!/usr/bin/python3
import pathlib, sys, os, time
if sys.argv[1]=='--version':
    print('initdb (PostgreSQL) 18.7')
    sys.exit()
assert 'PGPASSWORD' not in os.environ and 'PGHOST' not in os.environ
root=pathlib.Path(__file__).parent
case=(root/'case').read_text()
assert '--auth-host=scram-sha-256' in sys.argv
assert pathlib.Path('pass').stat().st_mode & 0o777==0o600
pathlib.Path('data/case').write_text(case)
pathlib.Path('data/global').mkdir()
pathlib.Path('data/global/pg_control').write_bytes(int((root/'system').read_text()).to_bytes(8,'little'))
if case=='fail':
    print(pathlib.Path('pass').read_text(),file=sys.stderr)
    sys.exit(1)
if case=='cancel':
    os.kill(os.getppid(),2)
    time.sleep(20)
if case=='hang':
    (root/'active').write_text(str(os.getpid()))
    time.sleep(20)
"#,
    );
    script(
        &dir.join("psql"),
        r#"#!/usr/bin/python3
import pathlib,sys,json,os
if sys.argv[1]=='--version':
    print('psql (PostgreSQL) 18.7')
    sys.exit()
assert 'PGPASSWORD' not in os.environ and 'PGHOST' not in os.environ
assert all(v in sys.argv for v in ['-X','-w','ON_ERROR_STOP=1'])
assert 'BEGIN READ ONLY' in sys.argv[-1]
root=pathlib.Path(__file__).parent
case=(root/'case').read_text()
obj=json.loads((root/'server').read_text())
obj['settings'].update(port=sys.argv[sys.argv.index('-p')+1],data_directory=str(pathlib.Path('data').absolute()),unix_socket_directories=str(pathlib.Path('socket').absolute()))
if case=='wrong-data': obj['settings']['data_directory']='/unrelated'
if case=='wrong-server' and sys.argv[sys.argv.index('-h')+1]=='127.0.0.1': obj['system_identifier']='9999'
if case=='wrong-version':obj['settings']['server_version_num']='190000'
if case=='wrong-start':obj['start_epoch_s']=1235
if case=='slots':obj['slots']=1
if case=='cancel-sql':os.kill(os.getppid(),15)
print(json.dumps(obj))
"#,
    );
}

#[test]
#[ignore = "uses a disposable foreground test process, Unix socket and loopback listener"]
fn simulated_native_cycles_and_failures() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("bin")).unwrap();
    fake_tools(&root.join("bin"));
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let sentinel = listener.local_addr().unwrap();
    for (i, case) in [
        "ok",
        "ok",
        "startup",
        "timeout",
        "wrong-data",
        "wrong-server",
        "wrong-version",
        "wrong-start",
        "slots",
        "cancel-sql",
    ]
    .iter()
    .enumerate()
    {
        let system = 100 + i as u64;
        plan(
            root,
            if *case == "timeout" {
                "setup_timeout_s=2"
            } else {
                ""
            },
        );
        fs::write(root.join("bin/case"), case).unwrap();
        fs::write(root.join("bin/system"), system.to_string()).unwrap();
        fs::write(
            root.join("bin/server"),
            server(system, "", "", 0, "127.0.0.1").to_string(),
        )
        .unwrap();
        let report = cycle(root, &["--pg-bindir", "bin"]);
        assert_eq!(report["cleanup"], "released", "{case} {report}");
        assert_eq!(report["passed"], *case == "ok", "{case} {report}");
        let expected = match *case {
            "ok" => {
                assert_eq!(report["server"]["system_identifier"], system.to_string());
                continue;
            }
            "startup" => "startup",
            "timeout" => "deadline",
            "wrong-version" => "wrong_version",
            "slots" => "slots",
            "cancel-sql" => "cancelled",
            _ => "identity",
        };
        assert_eq!(report["error"], expected, "{case} {report}");
        assert_eq!(listener.local_addr().unwrap(), sentinel);
    }
}

#[test]
#[ignore = "uses the installed Compose CLI offline to check the generated project"]
fn render_private_compose_file() {
    let dir = tempfile::tempdir().unwrap();
    let report = fake_docker(dir.path(), "wrong-mount", 12345);
    let work = dir
        .path()
        .join(report["evidence"].as_str().unwrap())
        .join("work");
    let password = fs::read_to_string(work.join("pass")).unwrap();
    let output = Command::new("docker")
        .current_dir(&work)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/nonexistent")
        .env("DOCKER_CONFIG", "/nonexistent")
        .env("COMPOSE_DISABLE_ENV_FILE", "1")
        .args([
            "--host",
            "unix:///var/run/docker.sock",
            "compose",
            "--project-directory",
            ".",
            "--env-file",
            "/dev/null",
            "-f",
            "compose.json",
            "-p",
            "testpg",
            "config",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains(password.trim()));
    let rendered: Value = serde_json::from_slice(&output.stdout).unwrap();
    let pg = &rendered["services"]["pg"];
    assert_eq!(pg["pull_policy"], "never");
    assert_eq!(pg["ports"][0]["host_ip"], "127.0.0.1");
    assert_eq!(pg["volumes"].as_array().unwrap().len(), 3);
}

fn setup_helpers(root: &Path, case: &str) {
    plan(root, "");
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    script(
        &bin.join("postgres"),
        "#!/bin/sh\necho 'postgres (PostgreSQL) 18.7'\n",
    );
    script(
        &bin.join("psql"),
        "#!/bin/sh\necho 'psql (PostgreSQL) 18.7'\n",
    );
    script(
        &bin.join("initdb"),
        &format!(
            r#"#!/bin/sh
if test "$1" = --version; then echo 'initdb (PostgreSQL) 18.7'; exit; fi
test -z "$PGHOST$PGPASSWORD$PGSERVICE$PGSERVICEFILE" || exit 1
cat pass >&2
echo $$ > "{}/active"
{case}
"#,
            root.display()
        ),
    );
}

fn launch(root: &Path) -> std::process::Child {
    let mut child = Command::new(env!("CARGO_BIN_EXE_etl-performance"))
        .current_dir(root)
        .env("PGSERVICE", SECRET)
        .env("PGSERVICEFILE", SECRET)
        .args(["cluster", "plan.toml", "--pg-bindir", "bin", "--json"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    for _ in 0..500 {
        if root.join("active").is_file() {
            return child;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let _ = child.kill();
    child.wait().unwrap();
    panic!("initdb did not start")
}

fn run_folder(root: &Path) -> std::path::PathBuf {
    fs::read_dir(root.join(".etl-pg"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.is_dir())
        .unwrap()
}

#[test]
fn active_owner_abandonment_recovery_and_repeated_release() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    setup_helpers(
        root,
        "for i in $(seq 1 400); do test -f ../../../finish && break; sleep 0.02; done",
    );
    let mut child = launch(root);
    let run = run_folder(root);
    let id = run.file_name().unwrap().to_str().unwrap();
    let recover = ["--pg-bindir", "bin", "--recover", id];
    assert_eq!(cycle(root, &recover)["error"], "active_owner");
    let password = fs::read_to_string(run.join("work/pass")).unwrap();
    let journal = fs::read_to_string(run.join("journal.jsonl")).unwrap();
    assert!(!journal.contains(password.trim()) && !journal.contains(SECRET));
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(
        cycle(root, &["--pg-bindir", "bin"])["error"],
        "pending_recovery"
    );
    let active = cycle(root, &recover);
    assert!(!active["passed"].as_bool().unwrap());
    assert!(run.join("work").is_dir());
    fs::write(root.join("finish"), "").unwrap();
    for _ in 0..100 {
        let r = cycle(root, &recover);
        if r["passed"] == true {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(cycle(root, &recover)["cleanup"], "released");
    assert!(!run.join("work").exists());
    assert_eq!(cycle(root, &recover)["cleanup"], "released");
}

#[test]
fn interrupted_journal_and_replaced_paths_are_never_deleted() {
    use std::{io::Write, os::unix::fs::symlink};
    for case in ["truncate", "rename", "symlink", "file", "token"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        setup_helpers(
            root,
            "for i in $(seq 1 400); do test -f ../../../finish && break; sleep 0.02; done; exit 1",
        );
        let mut child = launch(root);
        let run = run_folder(root);
        let work = run.join("work");
        let sentinel = root.join("sentinel");
        fs::create_dir(&sentinel).unwrap();
        fs::write(sentinel.join("keep"), SECRET).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        fs::write(root.join("finish"), "").unwrap();
        match case {
            "truncate" => fs::OpenOptions::new()
                .append(true)
                .open(run.join("journal.jsonl"))
                .unwrap()
                .write_all(b"[1,")
                .unwrap(),
            "rename" => fs::rename(&work, run.join("moved")).unwrap(),
            "symlink" => {
                fs::rename(&work, run.join("moved")).unwrap();
                symlink(&sentinel, &work).unwrap()
            }
            "file" => {
                fs::rename(work.join("pass"), run.join("moved")).unwrap();
                symlink(sentinel.join("keep"), work.join("pass")).unwrap()
            }
            _ => fs::write(work.join("token"), "different").unwrap(),
        }
        let report = cycle(
            root,
            &[
                "--pg-bindir",
                "bin",
                "--recover",
                run.file_name().unwrap().to_str().unwrap(),
            ],
        );
        assert_eq!(report["passed"], false);
        if case == "truncate" {
            assert_eq!(report["error"], "interrupted_journal")
        }
        assert_eq!(fs::read_to_string(sentinel.join("keep")).unwrap(), SECRET);
        assert!(run.join("moved").exists() || work.is_dir());
    }
}

#[test]
fn init_failure_interrupt_and_sentinel_redaction() {
    for (script, why) in [
        ("exit 7", "helper"),
        ("kill -INT $PPID; sleep 20", "cancelled"),
        ("kill -TERM $PPID; sleep 20", "cancelled"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        setup_helpers(dir.path(), script);
        let child = launch(dir.path());
        let output = child.wait_with_output().unwrap();
        assert!(output.stderr.is_empty());
        let report = serde_json::from_slice::<Value>(&output.stdout).unwrap();
        assert_eq!(report["cluster"]["error"], why);
        assert_eq!(report["cluster"]["cleanup"], "released");
        let pid = fs::read_to_string(dir.path().join("active")).unwrap();
        assert!(!Path::new("/proc").join(pid.trim()).exists());
        let journal = fs::read_to_string(run_folder(dir.path()).join("journal.jsonl")).unwrap();
        assert!(!journal.contains(SECRET));
    }
}

#[test]
fn unknown_scope_and_collision_block_acquisition() {
    for symlink in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        plan(dir.path(), "");
        let scope = dir.path().join(".etl-pg");
        if symlink {
            std::os::unix::fs::symlink(dir.path(), &scope).unwrap()
        } else {
            fs::create_dir(&scope).unwrap()
        }
        fs::write(scope.join("keep"), SECRET).unwrap();
        assert_eq!(cycle(dir.path(), &[])["passed"], false);
        assert_eq!(fs::read_to_string(scope.join("keep")).unwrap(), SECRET);
    }
}
