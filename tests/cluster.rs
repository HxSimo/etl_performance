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
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    eprintln!("Retained lifecycle evidence in {}", dir.display());
    plan(&dir, extra);
    let mut previous = Value::Null;
    for _ in 0..2 {
        let report = cycle(&dir, args);
        eprintln!("{report}");
        assert_eq!(report["passed"], true, "{report}");
        assert_eq!(report["cleanup"], "released");
        assert_eq!(report["server"]["slots"], 0);
        assert_eq!(report["server"]["database"]["fixture_absent"], true);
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

#[path = "cluster/shutdown.rs"]
mod shutdown;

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
    if root.join("pressure.toml").exists() {
        return fixture::compose_child(root);
    }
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
        if case == "partial" {
            assert_eq!(counts(dir.path()), [0, 0, 0, 0, 2]);
        }
    }
}

#[test]
fn wrong_compose_identity_never_authorizes_stop_or_deletion() {
    for case in ["wrong-mount", "wrong-image", "fail-cleanup"] {
        let dir = scope::lab();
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
        if case != "fail-cleanup" {
            assert!(calls(dir.path()).is_empty());
            assert_eq!(last_snapshot(dir.path())["conflict"], "ownership");
        }
        let blocked = cycle(dir.path(), &[]);
        assert_eq!(blocked["error"], "pending_recovery");
    }
}

fn server(system: u64, data: &str, socket: &str, port: u16, listen: &str) -> Value {
    serde_json::json!({"system_identifier":system.to_string(),"start_epoch_s":1234,"slots":0,
        "database":{"name":"postgres","oid":5,"block_size":8192,"fixture_absent":true},
        "proof":{"pid":1,"pidfile_epoch_s":1234,"start_epoch_us":1_234_000_001},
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
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (system, clock) in [
        (111, 1_234_000_001),
        (222, 1_235_003_559),
        (332, 1_249_000_000),
        (333, 1_249_000_000),
    ] {
        fs::write(root.join("calls"), "").unwrap();
        docker_server(root, system, 1234);
        set_sql_clock(root, clock);
        let case = if system == 333 { "fail-stop" } else { "ok" };
        let report = served(root, case, Route::Good);
        assert_eq!(report["execution"], "succeeded", "{report}");
        assert!(calls(root).iter().any(|s| s == "handoff"));
        assert_eq!(report["server"]["system_identifier"], system.to_string());
        assert_eq!(report["server"]["proof"]["start_epoch_us"], clock);
        assert_eq!(
            counts(root),
            [4, 2, 2, 1, if system == 333 { 0 } else { 3 }]
        );
        if case == "fail-stop" {
            assert_eq!(report["passed"], false);
            assert_eq!(report["cleanup"]["failed"]["first"], "container");
            fs::write(root.join("case"), "ok").unwrap();
            fs::write(root.join("calls"), "").unwrap();
            for _ in 0..2 {
                let recovered = docker_recover(root, &report);
                assert_eq!(recovered["cleanup"], "released", "{recovered}");
                assert_eq!(counts(root), [1, 1, 0, 1, 3]);
            }
        } else {
            assert_eq!(report["passed"], true, "{report}");
        }
        assert_eq!(fs::read_to_string(root.join("state")).unwrap(), "{}");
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
        .args([
            "--edition=2024",
            "-C",
            "strip=symbols",
            "tests/cluster/postmaster.rs",
            "-L",
        ])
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
assert 'BEGIN READ ONLY' in sys.argv[sys.argv.index('-c')+1]
assert os.environ['PGREQUIREAUTH']=='scram-sha-256'
root=pathlib.Path(__file__).parent
case=(root/'case').read_text()
with (root/'calls').open('a') as f: print('psql',file=f)
if (root/'stopping').exists(): (root/'late-sql').touch()
obj=json.loads((root/'server').read_text())
obj['proof']['pid']=int(pathlib.Path('data/postmaster.pid').read_text().splitlines()[0])
obj['settings'].update(port=sys.argv[sys.argv.index('-p')+1],data_directory=str(pathlib.Path('data').absolute()),unix_socket_directories=str(pathlib.Path('socket').absolute()))
if case=='wrong-data': obj['settings']['data_directory']='/unrelated'
if case=='wrong-server' and sys.argv[sys.argv.index('-h')+1]=='127.0.0.1': obj['system_identifier']='9999'
if case=='wrong-version':obj['settings']['server_version_num']='190000'
if case=='wrong-start':obj['proof']['pidfile_epoch_s']+=1
if case=='wrong-pid':obj['proof']['pid']+=1
if (root/'calls').read_text().count('psql')=={'tcp-us':2,'handoff-us':3,'release-us':4}.get(case):
    obj['proof']['start_epoch_us']+=1
if case=='slots':obj['slots']=1
if case=='cancel-sql':os.kill(os.getppid(),15)
if case=='handoff-stopping' and (root/'calls').read_text().count('psql')==3:
    assert '-f' in sys.argv
    p=pathlib.Path('data/postmaster.pid')
    p.write_text(p.read_text().replace('ready','stopping'))
    (root/'stopping').write_text(p.read_text().splitlines()[7])
if case=='changed-proof' or (case=='before-signal' and (root/'calls').read_text().count('psql')==4):
    p=pathlib.Path('data/postmaster.pid')
    p.write_text(p.read_text().replace('\n1234\n','\n1235\n'))
scenario=root/'scenario'
prepare=scenario.exists() and '-f' in sys.argv and (root/'calls').read_text().count('psql')==3
if prepare and scenario.read_text()=='invalid': obj['slots']=1
if scenario.exists() and scenario.read_text()=='copy-cleanup' and (root/'calls').read_text().count('psql')==4:
    obj['slots']=1
print(json.dumps(obj),flush=True)
if prepare:
    import time
    action=scenario.read_text()
    for line in sys.stdin:
        with (root/'commands').open('a') as f: f.write(line)
        if action=='eof':
            sys.stdout.write('committed:4')
            sys.exit(0)
        if action in ('cancel','timeout'): time.sleep(20)
        if line.startswith('INSERT') and action=='transaction':
            print('psql:<stdin>:4: ERROR:  23505',file=sys.stderr)
            sys.exit(3)
        if line.startswith("SELECT 'committed:"):
            print('committed:42',flush=True)
        if line.startswith('VACUUM') and action=='vacuum': sys.exit(3)
        if line.startswith("SELECT 'analyzed'"): print('analyzed',flush=True)
        if line.startswith('CREATE PUBLICATION') and action=='publication': sys.exit(3)
        if line.startswith("SELECT 'published:"): print('published:43',flush=True)
        if line.startswith("WHERE ns.nspname="):
            print(json.dumps(json.loads((root/'catalog').read_text())),flush=True)
        if line.startswith('COPY ('):
            import struct
            assert 'ORDER BY "id" ASC' in line and 'TO STDOUT (FORMAT binary)' in line
            out=sys.stdout.buffer
            out.write(b'PGCOPY\n\xff\r\n'+bytes(9))
            if action in ('copy-timeout','copy-cancel'):
                (root/'copy-started').touch()
                out.flush()
                time.sleep(20)
            for i in range(1,1001):
                out.write(struct.pack('>hiqiiiiii',2,8,i,84,1,0,23,8,1))
                for j in range(8):
                    out.write(struct.pack('>ii',4,i+j+int(action=='copy-edit' and i==37 and j==2)))
            if action=='copy-short': sys.exit(0)
            out.write(b'\xff\xff')
            out.flush()
            if action=='copy-error':
                print('psql:<stdin>:4: ERROR:  22003',file=sys.stderr)
                sys.exit(3)
        if line.startswith("SELECT 'copy_complete'"): print('copy_complete',flush=True)
        if line.startswith("SELECT 'finished'"):
            if action=='unfinished': sys.exit(0)
            print('finished',flush=True)
        if line.startswith('\\q'):
            if action=='copy-extra': print('extra')
            if action=='copy-late-error': print('psql:<stdin>:9: ERROR:  22003',file=sys.stderr)
            if action.startswith('copy-') and action!='copy-exit': sys.exit(0)
            if action=='stderr-overflow':
                sys.stderr.write('x'*(16*1024+1))
                sys.exit(0)
            if action.startswith('writer-'):
                (root/action).write_text(str(os.getpid()))
                while not (root/(action+'-ready')).exists(): time.sleep(0.002)
                sys.exit(0)
            sys.exit(3)
    sys.exit(1)
if '-f' in sys.argv and sys.stdin.read()=='\\q\n':
    (root/'handoff').touch()
"#,
    );
}

#[test]
#[ignore = "uses a disposable foreground test process, Unix socket and loopback listener"]
fn simulated_native_cycles_and_failures() {
    let dir = scope::lab();
    let root = dir.path();
    fs::create_dir(root.join("bin")).unwrap();
    fake_tools(&root.join("bin"));
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let sentinel = listener.local_addr().unwrap();
    for (i, case) in [
        "ok",
        "ok",
        "next-second",
        "later",
        "startup",
        "timeout",
        "wrong-data",
        "wrong-server",
        "wrong-version",
        "wrong-start",
        "wrong-pid",
        "tcp-us",
        "handoff-us",
        "release-us",
        "changed-proof",
        "before-signal",
        "slots",
        "cancel-sql",
    ]
    .iter()
    .enumerate()
    {
        let trial = scope::lab();
        let tools = root.join("bin");
        let root = trial.path();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        for name in ["postgres", "psql", "initdb"] {
            fs::copy(tools.join(name), bin.join(name)).unwrap();
        }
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
        let clock = match *case {
            "next-second" => 1_235_003_559,
            "later" => 1_249_000_000,
            _ => 1_234_000_001,
        };
        set_sql_clock(&bin, clock);
        let report = cycle(root, &["--pg-bindir", "bin"]);
        let success = matches!(*case, "ok" | "next-second" | "later");
        assert_eq!(report["passed"], success, "{case} {report}");
        if matches!(
            *case,
            "wrong-data"
                | "wrong-start"
                | "wrong-pid"
                | "tcp-us"
                | "handoff-us"
                | "release-us"
                | "wrong-server"
                | "changed-proof"
                | "before-signal"
        ) {
            // The test process exits voluntarily only after the refusal.
            let recover = cycle(
                root,
                &[
                    "--pg-bindir",
                    "bin",
                    "--recover",
                    report["run_id"].as_str().unwrap(),
                ],
            );
            assert_eq!(recover["error"], "identity_conflict", "{recover}");
            if matches!(*case, "before-signal" | "release-us") {
                assert_eq!(report["failures"][0]["cause"], "identity_conflict");
                assert_eq!(calls(&bin).len(), 4);
                assert!(bin.join("handoff").exists());
            } else {
                assert_eq!(report["error"], "identity_conflict", "{report}");
                assert_eq!(
                    calls(&bin).len(),
                    match *case {
                        "wrong-server" | "tcp-us" => 2,
                        "handoff-us" => 3,
                        _ => 1,
                    }
                );
                assert!(!bin.join("handoff").exists());
            }
            assert!(!bin.join("signals").exists());
            assert_eq!(
                last_snapshot(root)["reference"]["system_identifier"],
                system
            );
            assert_eq!(
                cycle(root, &["--pg-bindir", "bin"])["error"],
                "pending_recovery"
            );
            assert!(run_folder(root).join("work/data/postmaster.pid").exists());
            fs::write(bin.join("finish"), "").unwrap();
            for _ in 0..200 {
                if bin.join("gone").exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(bin.join("gone").exists());
            assert!(!bin.join("signals").exists());
            continue;
        }
        assert_eq!(report["cleanup"], "released", "{case} {report}");
        if matches!(*case, "wrong-version" | "slots" | "cancel-sql") {
            assert_eq!(calls(&bin).len(), 1);
        }
        assert_eq!(
            bin.join("signals").exists(),
            report["native"]["postmaster"].is_object() && *case != "startup",
            "{case} {report}"
        );
        if success {
            assert_eq!(calls(&bin).len(), 4);
            assert!(bin.join("handoff").exists());
            assert_eq!(report["server"]["system_identifier"], system.to_string());
            assert_eq!(report["server"]["proof"]["start_epoch_us"], clock);
            assert_eq!(
                report["server"]["proof"]["pid"],
                report["native"]["postmaster"]["pid"]
            );
            assert_eq!(
                fs::read_to_string(bin.join("signals"))
                    .unwrap()
                    .lines()
                    .count(),
                1
            );
            continue;
        }
        let expected = match *case {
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
    let dir = scope::lab();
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
    assert_eq!(pg["volumes"].as_array().unwrap().len(), 4);
    assert!(
        pg["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["target"] == "/run/lab.socket" && m["read_only"] == true)
    );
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
    launch_until(root, "active")
}

fn launch_until(root: &Path, marker: &str) -> std::process::Child {
    let mut child = Command::new(env!("CARGO_BIN_EXE_etl-performance"))
        .current_dir(root)
        .env("PGSERVICE", SECRET)
        .env("PGSERVICEFILE", SECRET)
        .args(["cluster", "plan.toml", "--pg-bindir", "bin", "--json"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    for _ in 0..500 {
        if root.join(marker).is_file() {
            return child;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let _ = child.kill();
    child.wait().unwrap();
    panic!("test barrier {marker} not reached")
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
        let dir = scope::lab();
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

fn docker_server(root: &Path, system: u64, started: u64) {
    fs::write(root.join("system"), system.to_string()).unwrap();
    fs::write(root.join("started"), started.to_string()).unwrap();
    let mut reply = server(
        system,
        "/var/lib/postgresql/18/docker",
        "/var/run/postgresql",
        5432,
        "*",
    );
    reply["start_epoch_s"] = started.into();
    reply["proof"]["pidfile_epoch_s"] = started.into();
    reply["proof"]["start_epoch_us"] = (started * 1_000_000 + 1).into();
    fs::write(root.join("server"), reply.to_string()).unwrap();
}

fn set_sql_clock(root: &Path, micros: u64) {
    let path = root.join("server");
    let mut reply: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    reply["start_epoch_s"] = (micros / 1_000_000).into();
    reply["proof"]["start_epoch_us"] = micros.into();
    fs::write(path, reply.to_string()).unwrap();
}

#[test]
fn pid_file_and_sql_clocks_can_cross_a_second() {
    let dir = scope::lab();
    let root = dir.path();
    docker_server(root, 333, 1234);
    set_sql_clock(root, 1_235_003_559);
    // Fail the next independent gate so this test needs no TCP listener.
    let first = fake_docker(root, "offline-fail-stop", 54321);
    assert_eq!(first["error"], "helper");
    assert_eq!(first["server"]["start_epoch_s"], 1235);
    assert_eq!(last_snapshot(root)["reference"]["started"], 1234);
    assert_eq!(counts(root), [2, 2, 0, 1, 0]);
    fs::write(root.join("case"), "ok").unwrap();
    assert_eq!(docker_recover(root, &first)["cleanup"], "released");
    assert_eq!(counts(root), [3, 3, 0, 2, 3]);
}

fn calls(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join("calls"))
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

fn docker_recover(root: &Path, report: &Value) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_etl-performance"))
        .current_dir(root)
        .env("PATH", root)
        .args([
            "cluster",
            "plan.toml",
            "--json",
            "--recover",
            report["run_id"].as_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(output.stderr.is_empty());
    serde_json::from_slice::<Value>(&output.stdout).unwrap()["cluster"].clone()
}

// Counts psql invocations, returned private and host inspections, stop and rm.
fn counts(root: &Path) -> [usize; 5] {
    let calls = calls(root);
    ["psql", "private", "host", "stop", "rm "]
        .map(|s| calls.iter().filter(|v| v.starts_with(s)).count())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Route {
    Good,
    Closed,
    Denied,
    Gone,
    Reassigned,
    AuthRequest(u8),
}

fn served(root: &Path, case: &str, route: Route) -> Value {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        time::{Duration, Instant},
    };
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let reply = fs::read_to_string(root.join("server")).unwrap();
    let pressure = root.join("pressure.toml").exists();
    let responder = std::thread::spawn(move || {
        let mut listener = Some(listener);
        for n in 0..2 {
            let socket = listener.as_ref().unwrap();
            socket.set_nonblocking(true).unwrap();
            let limit = Instant::now() + Duration::from_secs(20);
            let mut stream = loop {
                match socket.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < limit =>
                    {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    _ => panic!("missing host connection {n}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            if n == 1 || route != Route::Good {
                drop(listener.take());
            }
            if route == Route::Reassigned && n == 0 {
                listener = Some(TcpListener::bind(addr).unwrap());
            }
            if let Route::AuthRequest(method) = route {
                let mut header = [0; 4];
                stream.read_exact(&mut header).unwrap();
                let len = u32::from_be_bytes(header) as usize;
                assert!((8..8192).contains(&len));
                let mut startup = vec![0; len - 4];
                stream.read_exact(&mut startup).unwrap();
                assert!(startup.starts_with(&[0, 3, 0]));
                // An impostor requests trust or a plaintext password.
                stream
                    .write_all(&[b'R', 0, 0, 0, 8, 0, 0, 0, method])
                    .unwrap();
                assert_eq!(stream.read(&mut header).unwrap(), 0);
                return;
            }
            let mut request = [0; 8];
            stream.read_exact(&mut request).unwrap();
            assert_eq!(request, [0, 0, 0, 8, 4, 210, 22, 47]);
            stream.write_all(b"N").unwrap();
            if route == Route::Closed {
                return;
            }
            let mut marker = [0; 11];
            stream.read_exact(&mut marker).unwrap();
            assert_eq!(&marker, b"test-client");
            if route == Route::Denied {
                stream.write_all(b"denied\n").unwrap();
                return;
            }
            let mut data: Value = serde_json::from_str(&reply).unwrap();
            if route == Route::Reassigned && n == 1 {
                data["system_identifier"] = "444".into();
            }
            writeln!(stream, "verified {data}").unwrap();
            if pressure && n == 1 {
                let mut request = vec![0; 192 * 1024];
                stream.read_exact(&mut request).unwrap();
                assert!(request.iter().all(|&b| b == b'Q'));
                stream.write_all(&vec![b'R'; request.len()]).unwrap();
            }
            let mut rest = Vec::new();
            stream.read_to_end(&mut rest).unwrap();
            assert!(rest.is_empty());
            if route == Route::Gone {
                return;
            }
        }
    });
    let r = fake_docker(root, case, addr.port());
    responder.join().unwrap();
    r
}

#[test]
#[ignore = "uses a disposable loopback listener"]
fn regression_closed_listener_is_not_endpoint_proof() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    docker_server(root, 333, 1234);
    let r = served(root, "ok", Route::Closed);
    eprintln!(
        "closed listener: passed={}, cleanup={}, calls={:?}",
        r["passed"],
        r["cleanup"],
        calls(root)
    );
    assert_eq!(r["passed"], false);
    assert_eq!(r["error"], "transport");
    assert_eq!(r["cleanup"], "released");
    assert_eq!(counts(root), [3, 2, 0, 1, 3]);
}

#[test]
#[ignore = "uses a disposable loopback listener"]
fn regression_recovery_checks_history_before_sql_and_stop() {
    for (system, started) in [(444, 1234), (333, 1235)] {
        let dir = scope::lab();
        let root = dir.path();
        docker_server(root, 333, 1234);
        let first = served(root, "fail-stop", Route::Good);
        assert_eq!(first["execution"], "succeeded");
        assert_eq!(first["cleanup"]["failed"]["first"], "container");
        fs::write(root.join("case"), "ok").unwrap();
        fs::write(root.join("calls"), "").unwrap();
        let objects = fs::read(root.join("state")).unwrap();
        docker_server(root, system, started);
        let recovery = docker_recover(root, &first);
        let remaining = fs::read(root.join("state")).unwrap();
        let second = docker_recover(root, &first);
        eprintln!(
            "(333,1234) to ({system},{started}): passed={}, cleanup={}, calls={:?}, intact={}, second passed={}",
            recovery["passed"],
            recovery["cleanup"],
            calls(root),
            objects == remaining,
            second["passed"]
        );
        assert_eq!(recovery["passed"], false);
        assert!(calls(root).is_empty());
        assert_eq!(objects, remaining);
        assert_eq!(second["passed"], false);
        assert_eq!(
            last_snapshot(root)["conflict"]["independent"],
            serde_json::json!({"system_identifier":system,"started":started})
        );
        assert_frozen(root, &recovery);
    }
}

fn last_snapshot(root: &Path) -> Value {
    let journal = fs::read_to_string(run_folder(root).join("journal.jsonl")).unwrap();
    let password = fs::read_to_string(run_folder(root).join("work/pass")).unwrap();
    assert!(!journal.contains(password.trim()) && !journal.contains(SECRET));
    serde_json::from_str::<Value>(journal.lines().last().unwrap()).unwrap()[2].clone()
}

fn assert_frozen(root: &Path, r: &Value) {
    assert_eq!(r["passed"], false);
    assert!(r["cleanup"]["failed"].is_object(), "{r}");
    let snapshot = last_snapshot(root);
    assert!(!snapshot["conflict"].is_null());
    assert_eq!(snapshot["phase"], "unresolved");
    assert_eq!(snapshot["reference"]["system_identifier"], 333);
    assert_eq!(snapshot["reference"]["started"], 1234);
    assert_eq!(snapshot["released"], r["released"]);
    assert_eq!(snapshot["helper"], Value::Null);
    assert_eq!(snapshot["helper_intent"], false);
    let mut objects: Value =
        serde_json::from_str(&fs::read_to_string(root.join("state")).unwrap()).unwrap();
    assert_eq!(objects.as_object().unwrap().len(), 3);
    assert_eq!(objects["container"]["State"]["Running"], true);
    let before = calls(root);
    for missing in [false, true] {
        if missing {
            objects.as_object_mut().unwrap().remove("container");
            fs::write(root.join("state"), objects.to_string()).unwrap();
        }
        let repeated = docker_recover(root, r);
        assert_eq!(repeated["passed"], false);
        assert_eq!(repeated["error"], "identity_conflict");
        assert_eq!(repeated["original_error"], snapshot["primary"]);
        assert_eq!(repeated["released"], snapshot["released"]);
        assert_eq!(last_snapshot(root), snapshot);
        assert_eq!(calls(root), before);
        assert_eq!(cycle(root, &[])["error"], "pending_recovery");
    }
}

#[test]
fn first_sql_and_between_inspections_conflicts_freeze_every_dependent_object() {
    for case in ["first", "between", "first-pid", "first-line3"] {
        let dir = scope::lab();
        let root = dir.path();
        docker_server(root, 333, 1234);
        if case == "first" {
            let path = root.join("server");
            let mut wrong: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            wrong["system_identifier"] = "444".into();
            wrong["settings"]["server_version_num"] = "190000".into();
            fs::write(path, wrong.to_string()).unwrap();
        }
        let r = fake_docker(root, case, 54321);
        assert_eq!(r["error"], "identity_conflict", "{r}");
        assert_eq!(counts(root), [1, 1, 0, 0, 0]);
        assert_eq!(r["released"], serde_json::json!(["child"]));
        let source = if case == "between" {
            "independent"
        } else {
            "sql"
        };
        assert_eq!(
            last_snapshot(root)["conflict"][source]["system_identifier"],
            if case.starts_with("first-") { 333 } else { 444 }
        );
        assert_frozen(root, &r);
    }
}

#[test]
fn unavailable_session_proof_never_grants_a_lease() {
    for case in ["missing", "truncated", "denied"] {
        let dir = scope::lab();
        let root = dir.path();
        docker_server(root, 333, 1234);
        let r = fake_docker(root, case, 54321);
        assert_eq!(
            r["error"],
            if case == "denied" {
                "helper"
            } else {
                "identity"
            }
        );
        assert!(r["server"].is_null());
        assert_eq!(r["passed"], false);
        // No validated session. Cleanup still has independent ownership.
        assert_eq!(r["cleanup"], "released");
        assert_eq!(counts(root), [1, 1, 0, 1, 3]);
    }
}

#[test]
fn recovery_rejects_a_one_microsecond_change_before_stop() {
    let dir = scope::lab();
    let root = dir.path();
    docker_server(root, 333, 1234);
    let first = fake_docker(root, "offline-fail-stop", 54321);
    assert_eq!(first["error"], "helper");
    fs::write(root.join("calls"), "").unwrap();
    fs::write(root.join("case"), "ok").unwrap();
    set_sql_clock(root, 1_234_000_002);
    let r = docker_recover(root, &first);
    assert_eq!(r["error"], "identity_conflict");
    assert_eq!(r["server"], first["server"]);
    let state = last_snapshot(root);
    assert_eq!(state["server"]["proof"]["start_epoch_us"], 1_234_000_001);
    assert_eq!(
        state["conflict"]["sql"]["proof"]["start_epoch_us"],
        1_234_000_002
    );
    assert_eq!(counts(root), [1, 1, 0, 0, 0]);
    assert_frozen(root, &r);
}

#[test]
fn interrupted_and_legacy_inspections_cannot_establish_a_new_baseline() {
    for case in ["reference", "before-persist", "legacy", "legacy-conflict"] {
        let dir = scope::lab();
        let root = dir.path();
        docker_server(root, 333, 1234);
        let conflict = case == "legacy-conflict";
        let r = fake_docker(
            root,
            if conflict {
                "first-line3"
            } else {
                "offline-fail-stop"
            },
            54321,
        );
        let path = run_folder(root).join("journal.jsonl");
        // Test objects only. Cut at an actual durable boundary or recreate
        // pre-F9 wire bytes and checksums outside the current serializer.
        let status = Command::new("python3")
            .args([
                "-c",
                r#"
import hashlib,json,pathlib,sys
path,case=pathlib.Path(sys.argv[1]),sys.argv[2]
digest=lambda b:hashlib.sha256(b).hexdigest()
encode=lambda v:json.dumps(v,ensure_ascii=False,separators=(',',':')).encode()
lines=path.read_bytes().splitlines(keepends=True)
states=[json.loads(line)[2] for line in lines]
if case=='reference':
    n=next(i for i,s in enumerate(states) if s.get('reference'))
    assert states[n]['phase']=='waiting'
    lines=lines[:n+1]
elif case=='before-persist':
    n=next(i for i,s in enumerate(states) if s['server'])
    assert states[n-1]['phase']=='inspect' and not states[n-1]['helper']
    lines=lines[:n]
else:
    lines=[]
    prev=digest(b'etl-pg-v1')
    for s in states:
        if s['server']:del s['server']['proof']
        if s.get('conflict'):
            assert case=='legacy-conflict'
            s['conflict']['sql']={'system_identifier':333,'started':1235}
        line=encode([prev,digest(encode(s)),s])+b'\n'
        lines.append(line)
        prev=digest(line)
    assert b'"proof"' not in b''.join(lines)
path.write_bytes(b''.join(lines))
"#,
            ])
            .arg(&path)
            .arg(case)
            .status()
            .unwrap();
        assert!(status.success());
        let original = fs::read(&path).unwrap();
        let before = counts(root);
        if conflict {
            assert_eq!(last_snapshot(root)["conflict"]["sql"]["started"], 1235);
            assert_frozen(root, &r);
        } else {
            for _ in 0..2 {
                let retry = docker_recover(root, &r);
                assert_eq!(retry["error"], "unverified_history", "{case} {retry}");
                assert_eq!(retry["cleanup"], "unverified");
                assert!(run_folder(root).join("work").is_dir());
            }
        }
        assert_eq!(counts(root), before);
        assert_eq!(fs::read(path).unwrap(), original);
        assert!(!run_folder(root).join("release.json").exists());
    }
}

#[test]
fn recovery_pins_both_control_fields_and_retries_only_missing_proof() {
    for (sys, started) in [(444, 1234), (333, 1235), (333, 1234)] {
        let dir = scope::lab();
        let root = dir.path();
        docker_server(root, 333, 1234);
        // Interrupt the second gate before any need for TCP in the default suite.
        let first = fake_docker(root, "offline-fail-stop", 54321);
        assert_eq!(first["error"], "helper", "{first}");
        assert_eq!(first["cleanup"]["failed"]["first"], "container", "{first}");
        assert_eq!(first["server"]["system_identifier"], "333");
        assert_eq!(counts(root), [2, 2, 0, 1, 0]);
        fs::write(root.join("calls"), "").unwrap();
        docker_server(root, sys, started);
        let retry = (sys, started) == (333, 1234);
        fs::write(root.join("case"), if retry { "unproven" } else { "ok" }).unwrap();
        let recovery = docker_recover(root, &first);
        assert_eq!(recovery["original_error"], "helper");
        assert_eq!(recovery["previous_failures"], first["failures"]);
        assert_eq!(recovery["server"], first["server"]);
        assert!(calls(root).is_empty());
        if retry {
            assert_eq!(recovery["passed"], false);
            assert!(last_snapshot(root)["conflict"].is_null());
            fs::write(root.join("case"), "ok").unwrap();
            for _ in 0..2 {
                let retry = docker_recover(root, &first);
                assert_eq!(retry["cleanup"], "released", "{retry}");
                assert_eq!(counts(root), [1, 1, 0, 1, 3]);
            }
        } else {
            assert_eq!(recovery["error"], "identity_conflict");
            assert_frozen(root, &recovery);
        }
    }
}

#[test]
#[ignore = "uses disposable host loopback listeners"]
fn simulated_route_refusal_reassignment_and_last_stop_gate() {
    for (route, case, expected) in [
        (Route::Denied, "ok", [3, 2, 0, 1, 3]),
        (Route::Gone, "ok", [3, 2, 1, 1, 3]),
        (Route::Reassigned, "ok", [3, 1, 2, 0, 0]),
        (Route::Good, "before-stop", [4, 2, 2, 0, 0]),
        (Route::Good, "handoff-us", [3, 1, 2, 0, 0]),
        (Route::Good, "release-us", [4, 2, 2, 0, 0]),
    ] {
        let dir = scope::lab();
        let root = dir.path();
        docker_server(root, 333, 1234);
        let r = served(root, case, route);
        assert_eq!(r["passed"], false, "{route:?} {r}");
        assert_eq!(counts(root), expected, "{route:?} {r}");
        assert_eq!(
            calls(root).iter().any(|s| s == "handoff"),
            matches!(case, "before-stop" | "release-us")
        );
        if expected[3] == 0 {
            assert_frozen(root, &r);
        } else {
            assert_eq!(r["error"], "transport");
            assert_eq!(r["cleanup"], "released");
            assert_eq!(fs::read_to_string(root.join("state")).unwrap(), "{}");
        }
    }
}

#[test]
#[ignore = "set LAB_PSQL to a trusted local 18.7 client for a test-only loopback peer"]
fn libpq_rejects_plaintext_and_unauthenticated_peers() {
    let exe = std::env::var("LAB_PSQL").unwrap();
    let version = Command::new(&exe)
        .env_clear()
        .arg("--version")
        .output()
        .unwrap();
    assert!(version.stdout.starts_with(b"psql (PostgreSQL) 18.7 "));
    for method in [3, 0] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        docker_server(root, 333, 1234);
        fs::write(root.join("psql"), &exe).unwrap();
        let r = served(root, "libpq", Route::AuthRequest(method));
        assert_eq!(r["error"], "transport", "{r}");
        assert_eq!(counts(root), [3, 2, 0, 1, 3]);
        assert_eq!(r["cleanup"], "released");
        assert!(!calls(root).iter().any(|s| s == "handoff"));
    }
}

#[test]
fn already_stopped_recovery_checks_last_container_start_before_removal() {
    for changed in [false, true] {
        let dir = scope::lab();
        let root = dir.path();
        docker_server(root, 333, 1234);
        let first = fake_docker(root, "offline-fail-stop", 54321);
        assert_eq!(first["server"]["system_identifier"], "333");
        let path = root.join("state");
        let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        state["network"]["Containers"] = serde_json::json!({});
        state["container"]["State"] = serde_json::json!({"Running":false,"Pid":0,"Status":"exited","StartedAt":if changed {"tomorrow"} else {"today"}});
        fs::write(&path, state.to_string()).unwrap();
        fs::write(root.join("calls"), "").unwrap();
        fs::write(root.join("case"), "ok").unwrap();
        let r = docker_recover(root, &first);
        if changed {
            assert_eq!(r["error"], "identity_conflict", "{r}");
            assert_eq!(fs::read_to_string(path).unwrap(), state.to_string());
            assert!(calls(root).is_empty());
        } else {
            assert_eq!(r["cleanup"], "released", "{r}");
            assert_eq!(counts(root), [0, 0, 0, 0, 3]);
            assert_eq!(fs::read_to_string(path).unwrap(), "{}");
        }
    }
}

#[path = "cluster/scope.rs"]
mod scope;

#[path = "cluster/fixture.rs"]
mod fixture;
