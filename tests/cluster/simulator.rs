//! Shared native simulator for CLI and private live callback tests.
use serde_json::Value;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

pub(super) fn fixture_bin(root: &Path) -> std::path::PathBuf {
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    fake_tools(&bin);
    fs::write(bin.join("case"), "ok").unwrap();
    fs::write(bin.join("catalog"), include_str!("catalog.json")).unwrap();
    fs::write(bin.join("system"), "333").unwrap();
    fs::write(
        bin.join("server"),
        server(333, "", "", 0, "127.0.0.1").to_string(),
    )
    .unwrap();
    bin
}

pub(super) fn scenario(bin: &Path, action: &str) {
    fs::write(bin.join("scenario"), action).unwrap();
    fs::write(bin.join("calls"), "").unwrap();
    fs::write(bin.join("commands"), "").unwrap();
}

// Same public contract for the CLI and the private callback test.
pub(super) fn assert_certification(
    bin: &Path,
    doc: &Value,
    action: &str,
    stage: &str,
    error: Option<&str>,
) {
    use serde_json::json;
    let cluster = &doc["cluster"];
    let validated = error.is_none();
    let passed = validated && !action.ends_with("-cleanup");
    assert_eq!(doc["stage"], stage, "{action}: {cluster}");
    assert_eq!(cluster["error"], json!(error), "{action}");
    assert_eq!(cluster["passed"], passed);
    assert_eq!(doc["passed"], passed);
    assert_eq!(cluster["benchmark_sample"], false);
    assert_eq!(doc["benchmark_sample"], false);
    assert_eq!(doc["materialized"], true);
    assert_eq!(doc["client_completed"], validated);
    assert_eq!(doc["data_validated"], validated);
    assert_eq!(doc["validation"].is_object(), validated);
    assert_eq!(
        doc["certification"],
        if validated {
            "certified"
        } else {
            "uncertified"
        }
    );
    if validated {
        assert_eq!(
            doc["validation"]["proof"]["observed_sha256"],
            "51da7e07a1931b14695f4bdf4afd02bc33a13f3b71da8197fd3da9cfeb6f8c2e"
        );
    } else {
        assert_eq!(doc["validation"], Value::Null);
    }
    if action == "copy-commit-error" {
        assert_eq!(cluster["sqlstate"], "40001");
    }
    let difference = match action {
        "copy-edit" | "copy-edit-cleanup" => {
            json!({"position":37, "column":"payload", "category":"value", "element":2})
        }
        "copy-incomplete" => {
            json!({"position":1000, "column":null, "category":"row_count", "element":null})
        }
        _ => Value::Null,
    };
    assert_eq!(doc["difference"], difference);
    assert!(cluster.get("finalization_error").is_none());
    if !action.ends_with("-cleanup") {
        assert_eq!(cluster["cleanup"], "released");
        assert_eq!(cluster["failures"], json!([]));
    }
    let sql = fs::read_to_string(bin.join("commands")).unwrap();
    assert_eq!(
        sql.matches("COPY (").count(),
        usize::from(stage != "catalog")
    );
    // The second COMMIT can only follow the single successful live callback.
    assert_eq!(
        sql.matches("COMMIT;").count(),
        1 + usize::from(matches!(stage, "commit" | "close"))
    );
    assert_eq!(sql.contains("\\q"), stage == "close");
}

pub(super) fn server(system: u64, data: &str, socket: &str, port: u16, listen: &str) -> Value {
    serde_json::json!({"system_identifier":system.to_string(),"start_epoch_s":1234,"slots":0,"active_slots":0,
        "database":{"name":"postgres","oid":5,"block_size":8192,"fixture_absent":true},
        "proof":{"pid":1,"pidfile_epoch_s":1234,"start_epoch_us":1_234_000_001},
        "settings":{"server_version":"18.7","server_version_num":"180007","data_directory":data,
        "unix_socket_directories":socket,"listen_addresses":listen,"port":port.to_string(),
        "collate":"C","ctype":"C","server_encoding":"UTF8","timezone":"UTC","wal_level":"logical",
        "fsync":"on","full_page_writes":"on","synchronous_commit":"on","jit":"off","max_connections":"32",
        "max_wal_senders":"8","max_replication_slots":"8","shared_buffers":"128MB","max_wal_size":"256MB",
        "min_wal_size":"80MB","password_encryption":"scram-sha-256"}})
}

pub(super) fn script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

pub(super) fn fake_tools(dir: &Path) {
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
if scenario.exists() and scenario.read_text().endswith('-cleanup') and (root/'calls').read_text().count('psql')==4:
    obj['slots']=1
    obj['active_slots']=1
print(json.dumps(obj),flush=True)
if prepare:
    import time
    action=scenario.read_text()
    catalogs=0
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
            catalogs+=1
            catalog=json.loads((root/'catalog').read_text())
            if action=='copy-stale' and catalogs==2: catalog['oid']+=1
            print(json.dumps(catalog),flush=True)
        if line.startswith('COPY ('):
            import struct
            assert catalogs==2
            assert 'ORDER BY "id" ASC' in line and 'TO STDOUT (FORMAT binary)' in line
            out=sys.stdout.buffer
            out.write(b'PGCOPY\n\xff\r\n'+bytes(9))
            if action in ('copy-timeout','copy-cancel'):
                (root/'copy-started').touch()
                out.flush()
                time.sleep(20)
            rows=999 if action=='copy-incomplete' else 1000
            for i in range(1,rows+1):
                out.write(struct.pack('>hiqiiiiii',2,8,i,84,1,0,23,8,1))
                for j in range(8):
                    out.write(struct.pack('>ii',4,i+j+int(action.startswith('copy-edit') and i==37 and j==2)))
            if action=='copy-short': sys.exit(0)
            out.write(b'\xff\xff')
            out.flush()
            if action=='copy-error':
                print('psql:<stdin>:4: ERROR:  22003',file=sys.stderr)
                sys.exit(3)
        if line.startswith("SELECT 'copy_complete'"):
            print('copy_invalid!' if action=='copy-ack' else 'copy_complete',flush=True)
        if line.startswith('COMMIT;') and catalogs==2 and action=='copy-commit-error':
            print('psql:<stdin>:8: ERROR:  40001',file=sys.stderr)
            sys.exit(3)
        if line.startswith("SELECT 'finished'"):
            if action in ('unfinished','copy-unfinished'): sys.exit(0)
            print('finished',flush=True)
        if line.startswith('\\q'):
            if action=='copy-extra': print('extra')
            if action=='copy-late-error': print('psql:<stdin>:9: ERROR:  22003',file=sys.stderr)
            if action=='stderr-overflow':
                sys.stderr.write('x'*(16*1024+1))
                sys.exit(0)
            if action.startswith(('writer-','copy-writer-')):
                (root/action).write_text(str(os.getpid()))
                while not (root/(action+'-ready')).exists(): time.sleep(0.002)
                sys.exit(0)
            if action=='prepare-ok' or (action.startswith('copy-') and action!='copy-exit'): sys.exit(0)
            sys.exit(3)
    sys.exit(1)
if '-f' in sys.argv and sys.stdin.read()=='\\q\n':
    (root/'handoff').touch()
"#,
    );
}
