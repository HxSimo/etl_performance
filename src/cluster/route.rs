//! The pinned image supplies libpq. Its private Unix socket connects to a
//! byte relay with exactly one destination, the inspected host publication.
//! Only libpq handles authentication. The relay treats the protocol as opaque.
use super::*;
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use std::{
    io::{Read, Write},
    net::TcpStream,
    os::unix::net::{UnixListener, UnixStream},
    process::Stdio,
};

// The only public operation on a checked session takes a sealed fixture
// command. No client, connection information or arbitrary SQL escapes.
pub(crate) struct Session<'a> {
    pub(super) database: sql::Database,
    channel: Channel<'a>,
}

enum Tick<'a, 'b> {
    Io(Option<u64>),
    Driver(&'a Child, &'a mut driver::Job<'b>),
}

struct Channel<'a> {
    child: &'a mut Child,
    progress: &'a mut dyn FnMut(Tick<'_, '_>) -> Result<bool>,
    remaining: usize,
}

impl Session<'_> {
    pub(super) fn run(&mut self, job: &mut driver::Job<'_>) -> Result<()> {
        (self.channel.progress)(Tick::Driver(self.channel.child, job)).map(|_| ())
    }

    pub(super) fn close(self) -> Result<()> {
        self.channel
            .child
            .stdin
            .take()
            .ok_or(Fault::Transport)?
            .write_all(b"\\q\n")
            .map_err(|_| Fault::Transport)
    }

    pub(super) fn exchange(&mut self, command: fixture::Command<'_>) -> Result<Vec<u8>> {
        self.channel.control(command.bytes())
    }
    pub(super) fn copy(
        &mut self,
        command: fixture::Command<'_>,
        reader: &mut fixture::Reader<'_>,
    ) -> Result<()> {
        self.channel
            .drive(command.bytes(), Some(reader.relay_limit()), |chunk| {
                reader.feed(chunk)
            })
    }
}

impl Channel<'_> {
    // Control and COPY share nonblocking progress, never a capture buffer.
    fn control(&mut self, request: &[u8]) -> Result<Vec<u8>> {
        let mut line = Vec::new();
        self.drive(request, None, |chunk| {
            line.extend_from_slice(chunk);
            if let Some(end) = chunk.iter().position(|b| *b == b'\n') {
                if end + 1 != chunk.len() {
                    return Err(Fault::Transport);
                }
                line.pop();
                return Ok(true);
            }
            Ok(false)
        })?;
        Ok(line)
    }

    fn drive(
        &mut self,
        mut request: &[u8],
        data: Option<u64>,
        mut receive: impl FnMut(&[u8]) -> Result<bool>,
    ) -> Result<()> {
        let mut chunk = [0; 8192];
        loop {
            let mut advanced = (self.progress)(Tick::Io(data))?;
            if !request.is_empty() {
                let input = self.child.stdin.as_mut().ok_or(Fault::Transport)?;
                match input.write(request) {
                    Ok(0) => return Err(Fault::Transport),
                    Ok(n) => {
                        request = &request[n..];
                        advanced = true;
                    }
                    Err(e) if retry(&e) => (),
                    Err(_) => return Err(Fault::Transport),
                }
            }
            let output = self.child.stdout.as_mut().ok_or(Fault::Transport)?;
            match output.read(&mut chunk) {
                Ok(0) => return Err(Fault::Transport),
                Ok(n) => {
                    if data.is_none() {
                        self.remaining = self.remaining.checked_sub(n).ok_or(Fault::Transport)?;
                    }
                    if receive(&chunk[..n])? {
                        return if request.is_empty() {
                            Ok(())
                        } else {
                            Err(Fault::Transport)
                        };
                    }
                }
                Err(e) if retry(&e) => {
                    if process::finished(self.child)? {
                        return Err(Fault::Transport);
                    }
                    if !advanced {
                        thread::sleep(Duration::from_millis(2));
                    }
                }
                Err(_) => return Err(Fault::Transport),
            }
        }
    }
}

fn retry(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

pub(super) fn nonblocking(fd: impl std::os::fd::AsFd) -> Result<()> {
    let flags = fcntl_getfl(&fd).map_err(|_| Fault::Transport)?;
    fcntl_setfl(fd, flags | OFlags::NONBLOCK).map_err(|_| Fault::Transport)
}

// Never persist server text, SQL, file names or connection diagnostics. Retain
// at most one SQLSTATE from psql's terse, nonlocalized error format.
#[derive(Default)]
struct Diagnostic {
    bytes: Vec<u8>,
}

impl Diagnostic {
    fn drain(&mut self, stderr: &mut std::process::ChildStderr) -> Result<()> {
        let mut buf = [0; 4096];
        loop {
            match stderr.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) if self.bytes.len() + n <= 16 * 1024 => {
                    self.bytes.extend_from_slice(&buf[..n])
                }
                Err(e) if retry(&e) => return Ok(()),
                _ => return Err(Fault::Transport),
            }
        }
    }

    fn sqlstate(&self) -> Option<String> {
        std::str::from_utf8(&self.bytes)
            .ok()?
            .lines()
            .find_map(|line| {
                let code = line.rsplit_once("ERROR:")?.1.trim();
                (code.len() == 5
                    && code
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
                .then(|| code.to_owned())
            })
    }
}

#[derive(Default)]
struct Direction {
    pending: Vec<u8>,
    transferred: u64,
    data_bytes: u64,
}

impl Direction {
    fn pump(
        &mut self,
        mut from: impl Read,
        mut to: impl Write,
        data: Option<u64>,
    ) -> io::Result<()> {
        let (counter, limit) = match data {
            Some(max) => (&mut self.data_bytes, max),
            None => (&mut self.transferred, 512 * 1024),
        };
        if self.pending.is_empty() {
            let mut buf = [0; 8192];
            let n = from.read(&mut buf)?;
            if n == 0 || n as u64 > limit.saturating_sub(*counter) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            // Charge the read once, even if a short write spans two phases.
            *counter += n as u64;
            self.pending.extend_from_slice(&buf[..n]);
        }
        let n = to.write(&self.pending)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.pending.drain(..n);
        Ok(())
    }
}

struct Relay {
    host: TcpStream,
    client: Option<UnixStream>,
    request: Direction,
    response: Direction,
}

impl Relay {
    fn connect(port: u16, deadline: Instant) -> Result<Self> {
        let limit = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(2));
        let host = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), limit)
            .map_err(|_| Fault::Transport)?;
        host.set_nonblocking(true)?;
        Ok(Self {
            host,
            client: None,
            request: Direction::default(),
            response: Direction::default(),
        })
    }

    fn poll(&mut self, listener: &UnixListener, data: Option<u64>) -> Result<bool> {
        if self.client.is_none() {
            match listener.accept() {
                Ok((client, _)) => {
                    client.set_nonblocking(true)?;
                    self.client = Some(client);
                }
                Err(e) if retry(&e) => return Ok(false),
                Err(_) => return Err(Fault::Transport),
            }
        }
        let client = self.client.as_ref().ok_or(Fault::Transport)?;
        let mut moved = false;
        for result in [
            self.request.pump(client, &self.host, None),
            self.response.pump(&self.host, client, data),
        ] {
            match result {
                Ok(()) => moved = true,
                Err(e) if retry(&e) => (),
                Err(_) => return Err(Fault::Transport),
            }
        }
        Ok(moved)
    }

    fn live(&self) -> bool {
        self.request.transferred > 0
            && self.response.transferred > 0
            && self
                .host
                .peek(&mut [0])
                .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
    }
}

impl Lease<'_> {
    pub(super) fn loopback(
        &mut self,
        use_session: impl FnOnce(Session<'_>) -> Result<()>,
    ) -> Result<()> {
        let id = self.gate()?;
        let mut cmd = self.client(&id, true)?;
        // -c runs the inspection. -f - then waits for commands on this same
        // connection until we close stdin. Noninteractive psql never resets it.
        cmd.args(["-v", "VERBOSITY=sqlstate", "-f", "-"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped());
        let mut relay = if self.input.bindir.is_none() {
            if self.route.is_none() {
                self.route = Some(self.journal.bind_route()?);
            }
            Some(Relay::connect(self.journal.state.port, self.deadline)?)
        } else {
            None
        };
        self.supervise(&mut cmd, |lease, child| {
            nonblocking(child.stdin.as_ref().ok_or(Fault::Transport)?)?;
            nonblocking(child.stdout.as_ref().ok_or(Fault::Transport)?)?;
            let mut stderr = child.stderr.take().ok_or(Fault::Transport)?;
            nonblocking(&stderr)?;
            let mut diagnostic = Diagnostic::default();
            let mut progress = |lease: &mut Self, relay: &mut Option<Relay>, data| {
                diagnostic.drain(&mut stderr)?;
                lease.guard()?;
                match relay {
                    Some(r) => r.poll(lease.route.as_ref().ok_or(Fault::Transport)?, data),
                    None => Ok(false),
                }
            };
            let mut tick =
                |lease: &mut Self, relay: &mut Option<Relay>, event: Tick<'_, '_>| match event {
                    Tick::Io(data) => progress(lease, relay, data),
                    Tick::Driver(control, job) => {
                        lease.drive(job, |lease| {
                            if process::finished(control)? {
                                return Err(Fault::Transport);
                            }
                            progress(lease, relay, None).map(|_| ())
                        })?;
                        Ok(false)
                    }
                };
            let mut inspection = Channel {
                child,
                progress: &mut |event| tick(lease, &mut relay, event),
                remaining: 256 * 1024,
            };
            let bytes = inspection.control(&[])?;
            let remaining = inspection.remaining;
            let verified = lease.verify(&bytes, &id)?;
            if Some(&verified) != lease.journal.state.server.as_ref() {
                return Err(Fault::Settings);
            }
            if relay.is_some() {
                lease.record_listener()?;
            } else {
                lease.gate()?;
                require_capacity(free(&lease.journal.root), lease.load_bytes)?;
            }
            lease.guard()?;
            if process::finished(child)? || relay.as_ref().is_some_and(|r| !r.live()) {
                return Err(Fault::Transport);
            }
            let result = use_session(Session {
                database: verified.database.ok_or(Fault::Catalog)?,
                channel: Channel {
                    child,
                    progress: &mut |event| tick(lease, &mut relay, event),
                    remaining,
                },
            });
            if let Err(e) = result {
                let _ = diagnostic.drain(&mut stderr);
                lease.report.sqlstate = diagnostic.sqlstate();
                return Err(
                    if e == Fault::Transport && lease.report.sqlstate.is_some() {
                        Fault::Fixture
                    } else {
                        e
                    },
                );
            }
            child.stdin.take();
            // The final control record cannot substitute for EOF and a
            // successful direct child status (checked by supervise).
            process::capture(child, |_, extra| {
                lease.guard()?;
                diagnostic.drain(&mut stderr)?;
                if let Some(code) = diagnostic.sqlstate() {
                    lease.report.sqlstate = Some(code);
                    return Err(Fault::Fixture);
                }
                if !extra.is_empty() {
                    return Err(Fault::Transport);
                }
                Ok(())
            })?;
            Ok(())
        })
        .map_err(|e| {
            if e == Fault::Helper {
                Fault::Transport
            } else {
                e
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_retains_short_writes_and_enforces_one_cumulative_limit() {
        let mut d = Direction::default();
        let mut sink = [0; 3];
        d.pump(&b"abcdef"[..], &mut sink[..], None).unwrap();
        assert_eq!(&sink, b"abc");
        d.pump(io::empty(), &mut sink[..], None).unwrap();
        assert_eq!(&sink, b"def");
        d.transferred = 512 * 1024 - 1;
        d.pump(&b"x"[..], io::sink(), None).unwrap();
        assert!(d.pump(&b"x"[..], io::sink(), None).is_err());
        let mut partial = Direction {
            transferred: 512 * 1024,
            ..Direction::default()
        };
        partial
            .pump(&b"ab"[..], &mut [0u8; 1][..], Some(2))
            .unwrap();
        partial.pump(io::empty(), io::sink(), None).unwrap();
        assert_eq!((partial.transferred, partial.data_bytes), (512 * 1024, 2));
        assert!(partial.pump(&b"x"[..], io::sink(), Some(2)).is_err());
        assert!(
            Direction::default()
                .pump(io::empty(), io::sink(), None)
                .is_err()
        );
    }

    #[test]
    fn data_response_budget_never_replenishes_control_quota() {
        let mut d = Direction {
            transferred: 512 * 1024 - 1,
            ..Direction::default()
        };
        let block = [1u8; 8192];
        let limit = 65 * 8192;
        for _ in 0..65 {
            d.pump(&block[..], io::sink(), Some(limit)).unwrap();
        }
        assert_eq!(d.data_bytes, limit);
        assert!(d.pump(&b"x"[..], io::sink(), Some(limit)).is_err());
        d.pump(&b"x"[..], io::sink(), None).unwrap();
        assert!(d.pump(&b"x"[..], io::sink(), None).is_err());
    }

    #[test]
    fn diagnostics_only_export_a_sqlstate() {
        for (text, code) in [
            ("psql:<stdin>:5: ERROR:  22003\n", Some("22003")),
            ("ERROR:  22003 secret", None),
            ("ERROR:  postgresql://user:password", None),
            ("untrusted", None),
        ] {
            let diagnostic = Diagnostic { bytes: text.into() };
            assert_eq!(diagnostic.sqlstate().as_deref(), code);
        }
    }
}

#[cfg(test)]
mod completion {
    use super::*;
    use std::{
        os::fd::OwnedFd,
        process::{ChildStdout, Command},
    };

    struct Client(Child);

    impl Drop for Client {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn read_ack(child: &mut Child, budget: Budget<'_>) {
        nonblocking(child.stdout.as_ref().unwrap()).unwrap();
        let mut channel = Channel {
            child,
            progress: &mut |_| budget.check().map(|_| false),
            remaining: 256 * 1024,
        };
        assert_eq!(channel.control(&[]).unwrap(), b"finished");
    }

    #[test]
    fn exited_client_with_an_open_writer_still_needs_eof() {
        let (reader, writer) = io::pipe().unwrap();
        let mut client = Client(
            Command::new("/usr/bin/printf")
                .arg("finished\n")
                .stdout(writer.try_clone().unwrap())
                .spawn()
                .unwrap(),
        );
        let child = &mut client.0;
        let budget = Budget {
            deadline: Instant::now() + Duration::from_secs(5),
            cancel: None,
        };
        child.stdout = Some(ChildStdout::from(OwnedFd::from(reader)));
        let mut writer = Some(writer);
        while !process::finished(child).unwrap() {
            budget.check().unwrap();
            thread::sleep(Duration::from_millis(2));
        }
        read_ack(child, budget);
        assert_eq!(
            child
                .stdout
                .as_mut()
                .unwrap()
                .read(&mut [0])
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        // Keep the empty pipe open through both exit observation and a retry.
        let mut polls = 0;
        let result = process::capture(child, |_, _| {
            budget.check()?;
            polls += 1;
            if polls == 3 {
                writer.take();
            }
            Ok(())
        });
        assert!(
            writer.is_none(),
            "capture returned {result:?} before stdout EOF"
        );
        assert_eq!(result, Ok(String::new()));
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn stdout_eof_still_needs_client_exit() {
        let mut client = Client(
            Command::new("/bin/sh")
                .args(["-c", r#"printf 'finished\n'; exec 1>&-; read -r gate"#])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let child = &mut client.0;
        let budget = Budget {
            deadline: Instant::now() + Duration::from_secs(5),
            cancel: None,
        };
        read_ack(child, budget);
        loop {
            budget.check().unwrap();
            match child.stdout.as_mut().unwrap().read(&mut [0]) {
                Ok(0) => break,
                Err(e) if retry(&e) => thread::sleep(Duration::from_millis(2)),
                other => panic!("unexpected trailer: {other:?}"),
            }
        }
        assert!(!process::finished(child).unwrap());
        let mut polls = 0;
        process::capture(child, |child, _| {
            budget.check()?;
            polls += 1;
            if polls == 2 {
                child.stdin.take().unwrap().write_all(b"exit\n")?;
            }
            Ok(())
        })
        .unwrap();
        assert!(process::finished(child).unwrap());
        assert!(child.wait().unwrap().success());
    }
}
