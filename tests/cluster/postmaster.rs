//! Test-only foreground process with real Linux listener, socket and pid file.
//! No PostgreSQL protocol. The test drives read-only responses separately.
use std::{
    env, fs,
    io::Write,
    net::TcpListener,
    os::unix::{
        fs::{FileExt, MetadataExt},
        net::UnixListener,
        process::CommandExt,
    },
    path::PathBuf,
    process,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
fn main() {
    let args: Vec<_> = env::args().collect();
    if args[1] == "--version" {
        println!("postgres (PostgreSQL) 18.7");
        return;
    }
    let done = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, done.clone()).unwrap();
    let quit = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGQUIT, quit.clone()).unwrap();
    let value = |key| args[args.iter().position(|v| v == key).unwrap() + 1].as_str();
    let data = value("-D");
    let socket = value("-k");
    let port = value("-p");
    let case = fs::read_to_string(PathBuf::from(data).join("case")).unwrap();
    if case == "startup" {
        process::exit(1)
    }
    env::set_current_dir(data).unwrap();
    let exe = env::current_exe().unwrap();
    let bin = exe.parent().unwrap();
    let address = format!("127.0.0.1:{port}");
    let path = PathBuf::from(socket).join(format!(".s.PGSQL.{port}"));
    let pid = process::id();
    let mut listener = None;
    let mut unix = None;
    if args.last().unwrap() != "reexec" {
        listener = Some(TcpListener::bind(&address).unwrap());
        unix = Some(UnixListener::bind(&path).unwrap());
        let status = if matches!(case.as_str(), "timeout" | "cancel-starting") {
            "starting"
        } else {
            "ready"
        };
        fs::write(
            "postmaster.pid",
            format!("{pid}\n{data}\n1234\n{port}\n{socket}\n127.0.0.1\n0 0\n{status}\n"),
        )
        .unwrap();
        if case == "cancel-starting" {
            fs::write(bin.join("starting"), "").unwrap();
        }
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let inode = fs::metadata("postmaster.pid").unwrap().ino();
    let record = |name| {
        let text = fs::read_to_string("postmaster.pid").unwrap();
        let status = text.lines().nth(7).unwrap();
        let mut events = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(bin.join("signals"))
            .unwrap();
        writeln!(events, "{name} {status} {pid} {inode}").unwrap();
    };
    let mut first = None;
    while !bin.join("finish").exists() && std::time::Instant::now() < deadline {
        if done.swap(false, Ordering::AcqRel) {
            record("SIGINT");
            if matches!(
                case.as_str(),
                "ok" | "next-second" | "later" | "timeout"
                    | "cancel-starting"
                    | "cancel-sql"
                    | "wrong-version"
                    | "slots"
                    | "handoff-stopping"
            ) {
                break;
            }
            if first.replace(std::time::Instant::now()).is_some() {
                continue;
            }
            let file = fs::read_to_string("postmaster.pid").unwrap();
            let offset = file.find("ready").unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open("postmaster.pid")
                .unwrap()
                .write_all_at(b"stopping\n", offset as u64)
                .unwrap();
            assert_eq!(fs::metadata("postmaster.pid").unwrap().ino(), inode);
            fs::write(
                bin.join("stopping"),
                fs::read_to_string("postmaster.pid")
                    .unwrap()
                    .lines()
                    .nth(7)
                    .unwrap(),
            )
            .unwrap();
            match case.as_str() {
                "closed" => {
                    drop(listener.take());
                    drop(unix.take());
                    fs::remove_file(&path).unwrap();
                }
                "replaced" => {
                    drop(listener.take());
                    listener = Some(TcpListener::bind(&address).unwrap());
                }
                "changed-pidfile" => {
                    fs::copy("postmaster.pid", "replacement").unwrap();
                    fs::rename("replacement", "postmaster.pid").unwrap();
                }
                "changed-start" => {
                    fs::write(
                        "postmaster.pid",
                        file.replace("ready", "stopping")
                            .replacen("\n1234\n", "\n1235\n", 1),
                    )
                    .unwrap();
                }
                "changed-control" => fs::write("global/pg_control", 9999u64.to_ne_bytes()).unwrap(),
                "changed-token" => {
                    let err = process::Command::new(&exe)
                        .args(&args[1..])
                        .arg("reexec")
                        .env("ETL_PG_OWNER", "different")
                        .exec();
                    panic!("{err}");
                }
                "incomplete" => fs::write("postmaster.pid", &file[..offset]).unwrap(),
                _ => (),
            }
        }
        if quit.swap(false, Ordering::AcqRel) {
            record("SIGQUIT");
            fs::write(
                bin.join("elapsed"),
                first.unwrap().elapsed().as_millis().to_string(),
            )
            .unwrap();
            if !matches!(case.as_str(), "kill" | "recover-kill") {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(5))
    }
    fs::remove_file("postmaster.pid").unwrap();
    if case != "closed" {
        fs::remove_file(path).unwrap();
    }
    fs::write(bin.join("gone"), "").unwrap();
}
