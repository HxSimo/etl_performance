//! The pinned image supplies libpq. Its private Unix socket connects to a
//! byte relay with exactly one destination, the inspected host publication.
//! Only libpq handles authentication. The relay treats the protocol as opaque.
use super::*;
use std::{
    io::{Read, Write},
    net::TcpStream,
    os::unix::net::{UnixListener, UnixStream},
    process::{ChildStdin, Stdio},
};

// Session use is scoped to the live, checked psql process. Task 5 must keep
// driving the relay while exchanging commands. No reconnect or DSN escapes.
pub(crate) struct Session<'a> {
    input: &'a mut ChildStdin,
}

impl Session<'_> {
    pub(super) fn close(self) -> Result<()> {
        self.input.write_all(b"\\q\n").map_err(|_| Fault::Transport)
    }
}

#[derive(Default)]
struct Direction {
    pending: Vec<u8>,
    transferred: usize,
}

impl Direction {
    fn pump(&mut self, mut from: impl Read, mut to: impl Write) -> io::Result<()> {
        if self.pending.is_empty() {
            let mut buf = [0; 8192];
            let n = from.read(&mut buf)?;
            if n == 0 || self.transferred + n > 512 * 1024 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            self.pending.extend_from_slice(&buf[..n]);
        }
        let n = to.write(&self.pending)?;
        self.pending.drain(..n);
        self.transferred += n;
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

    fn poll(&mut self, listener: &UnixListener) -> Result<()> {
        if self.client.is_none() {
            match listener.accept() {
                Ok((client, _)) => {
                    client.set_nonblocking(true)?;
                    self.client = Some(client);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(_) => return Err(Fault::Transport),
            }
        }
        let client = self.client.as_ref().ok_or(Fault::Transport)?;
        for result in [
            self.request.pump(client, &self.host),
            self.response.pump(&self.host, client),
        ] {
            if let Err(e) = result
                && e.kind() != io::ErrorKind::WouldBlock
            {
                return Err(Fault::Transport);
            }
        }
        Ok(())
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
        cmd.args(["-f", "-"]).stdin(Stdio::piped());
        let mut relay = if self.input.bindir.is_none() {
            if self.route.is_none() {
                self.route = Some(self.journal.bind_route()?);
            }
            Some(Relay::connect(self.journal.state.port, self.deadline)?)
        } else {
            None
        };
        let mut handoff = Some(use_session);
        self.observe_helper(&mut cmd, |lease, child, bytes| {
            if handoff.is_none() {
                return Ok(());
            }
            let ready = bytes.contains(&b'\n');
            if ready {
                let verified = lease.verify(bytes, &id)?;
                if Some(&verified) != lease.journal.state.server.as_ref() {
                    return Err(Fault::Settings);
                }
            }
            if let Some(bridge) = relay.as_mut() {
                bridge.poll(lease.route.as_ref().ok_or(Fault::Transport)?)?;
            }
            if ready {
                if relay.is_some() {
                    lease.record_listener()?;
                } else {
                    // The native postmaster may have started shutting down
                    // while psql returned the checked row.
                    lease.gate()?;
                }
                lease.guard()?;
                if process::finished(child)? || relay.as_ref().is_some_and(|r| !r.live()) {
                    return Err(Fault::Transport);
                }
                let mut input = child.stdin.take().ok_or(Fault::Helper)?;
                handoff.take().ok_or(Fault::Helper)?(Session { input: &mut input })?;
            }
            Ok(())
        })
        .map_err(|e| {
            if e == Fault::Helper {
                Fault::Transport
            } else {
                e
            }
        })?;
        if handoff.is_some() {
            return Err(Fault::Transport);
        }
        Ok(())
    }
}
