//! Test-only foreground process with real Linux listener, socket and pid file.
//! No PostgreSQL protocol. The test drives read-only responses separately.
use std::{
    env, fs,
    net::TcpListener,
    os::unix::net::UnixListener,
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
    let value = |key| args[args.iter().position(|v| v == key).unwrap() + 1].as_str();
    let data = value("-D");
    let socket = value("-k");
    let port = value("-p");
    let case = fs::read_to_string("data/case").unwrap();
    if case == "startup" {
        process::exit(1)
    }
    env::set_current_dir(data).unwrap();
    let _listener = TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
    let path = PathBuf::from(socket).join(format!(".s.PGSQL.{port}"));
    let _socket = UnixListener::bind(&path).unwrap();
    let status = if case == "timeout" {
        "starting"
    } else {
        "ready"
    };
    let pid = process::id();
    fs::write(
        "postmaster.pid",
        format!("{pid}\n{data}\n1234\n{port}\n{socket}\n127.0.0.1\n0 0\n{status}\n"),
    )
    .unwrap();
    let exe = env::current_exe().unwrap();
    let bin = exe.parent().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !done.load(Ordering::Acquire)
        && !bin.join("finish").exists()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10))
    }
    if done.load(Ordering::Acquire) {
        fs::write(bin.join("signals"), "SIGINT").unwrap();
    }
    fs::remove_file("postmaster.pid").unwrap();
    fs::remove_file(path).unwrap();
    fs::write(bin.join("gone"), "").unwrap();
}
