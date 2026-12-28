// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::{
    io::{self, Read, Write},
    net::{IpAddr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustls::{AlertDescription, ClientConnection};
use socket2::{Domain, Protocol, SockRef, Socket, TcpKeepalive, Type};
use zeroize::{Zeroize, Zeroizing};

use crate::{ProviderError, Result, Step};

static RESOLVERS: AtomicUsize = AtomicUsize::new(0);
const MAX_RESOLVERS: usize = 8;

struct ResolverSlot;

impl Drop for ResolverSlot {
    fn drop(&mut self) {
        RESOLVERS.fetch_sub(1, Ordering::Release);
    }
}

fn resolve(host: &str, port: u16, step: &Step<'_>) -> Result<Vec<SocketAddr>> {
    step.check()?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    // The OS resolver can block in NSS. Bound both caller waits and the
    // number of OS calls still running after callers have cancelled.
    RESOLVERS
        .try_update(Ordering::AcqRel, Ordering::Acquire, |active| {
            (active < MAX_RESOLVERS).then_some(active + 1)
        })
        .map_err(|_| ProviderError::Unavailable)?;
    let slot = ResolverSlot;
    let (send, recv) = mpsc::sync_channel(1);
    let host = host.to_owned();
    thread::Builder::new()
        .name("ftps-resolve".into())
        .spawn(move || {
            let _slot = slot;
            let addresses = (host.as_str(), port)
                .to_socket_addrs()
                .map(|addresses| addresses.take(32).collect());
            let _ = send.send(addresses);
        })
        .map_err(|_| ProviderError::Unavailable)?;
    wait_for_resolver(&recv, step)
}

pub(super) fn wait_for_resolver(
    recv: &mpsc::Receiver<io::Result<Vec<SocketAddr>>>,
    step: &Step<'_>,
) -> Result<Vec<SocketAddr>> {
    loop {
        let result = recv.recv_timeout(step.network_wait()?);
        step.check()?;
        match result {
            Ok(addresses) => return addresses.map_err(|_| ProviderError::Unavailable),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(ProviderError::Unavailable),
        }
    }
}

pub(super) fn connect_host(host: &str, port: u16, step: &Step<'_>) -> Result<TcpStream> {
    for address in resolve(host, port, step)? {
        match connect(address, step) {
            Err(ProviderError::Unavailable) => continue,
            other => return other,
        }
    }
    Err(ProviderError::Unavailable)
}

pub(super) fn connect(address: SocketAddr, step: &Step<'_>) -> Result<TcpStream> {
    step.check()?;
    let socket = Socket::new(
        Domain::for_address(address),
        Type::STREAM,
        Some(Protocol::TCP),
    )
    .map_err(|_| ProviderError::Unavailable)?;
    socket
        .set_nonblocking(true)
        .map_err(|_| ProviderError::Unavailable)?;
    if let Err(error) = socket.connect(&address.into()) {
        if !matches!(
            rustix::io::Errno::from_io_error(&error),
            Some(
                rustix::io::Errno::INPROGRESS | rustix::io::Errno::INTR | rustix::io::Errno::AGAIN
            )
        ) {
            return Err(ProviderError::Unavailable);
        }
        loop {
            let wait = step.network_wait()?;
            let timeout = poll_timeout(wait);
            let ready = poll(&mut [PollFd::new(&socket, PollFlags::OUT)], Some(&timeout));
            step.check()?;
            match ready {
                Ok(0) | Err(rustix::io::Errno::INTR) => continue,
                Ok(_) => break,
                Err(_) => return Err(ProviderError::Unavailable),
            }
        }
        if socket
            .take_error()
            .map_err(|_| ProviderError::Unavailable)?
            .is_some()
        {
            return Err(ProviderError::Unavailable);
        }
    }
    socket
        .set_nonblocking(false)
        .map_err(|_| ProviderError::Unavailable)?;
    socket
        .set_tcp_nodelay(true)
        .map_err(|_| ProviderError::Unavailable)?;
    step.check()?;
    Ok(socket.into())
}

pub(super) fn poll_timeout(wait: std::time::Duration) -> Timespec {
    Timespec {
        tv_sec: i64::try_from(wait.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(wait.subsec_nanos()),
    }
}

fn retry(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

pub(super) struct Wire {
    tcp: TcpStream,
    tls: Option<Box<ClientConnection>>,
    tls_eof: bool,
}

pub(super) enum HandshakeError {
    VersionAlert,
    Provider(ProviderError),
}

impl From<ProviderError> for HandshakeError {
    fn from(error: ProviderError) -> Self {
        Self::Provider(error)
    }
}

impl HandshakeError {
    pub fn into_provider(self) -> ProviderError {
        match self {
            Self::VersionAlert => ProviderError::ProtectionRequired,
            Self::Provider(error) => error,
        }
    }
}

impl Wire {
    pub(super) fn keepalive(&self) -> Result<()> {
        let interval = std::time::Duration::from_secs(5);
        SockRef::from(&self.tcp)
            .set_tcp_keepalive(
                &TcpKeepalive::new()
                    .with_time(interval)
                    .with_interval(interval),
            )
            .map_err(|_| ProviderError::Unavailable)
    }

    pub fn new(tcp: TcpStream) -> Self {
        Self {
            tcp,
            tls: None,
            tls_eof: false,
        }
    }

    pub fn peer(&self) -> Result<SocketAddr> {
        self.tcp
            .peer_addr()
            .map_err(|_| ProviderError::Disconnected)
    }

    pub fn upgrade(
        &mut self,
        mut tls: ClientConnection,
        step: &Step<'_>,
    ) -> std::result::Result<(), HandshakeError> {
        tls.set_buffer_limit(Some(64 * 1024));
        while tls.is_handshaking() {
            Self::flush(&self.tcp, &mut tls, step, &mut false)?;
            if tls.is_handshaking() && Self::receive(&self.tcp, &mut tls, step)? == 0 {
                return Err(ProviderError::Disconnected.into());
            }
        }
        Self::flush(&self.tcp, &mut tls, step, &mut false)?;
        self.tls = Some(Box::new(tls));
        Ok(())
    }

    pub fn tls(&self) -> Result<&ClientConnection> {
        self.tls.as_deref().ok_or(ProviderError::ProtectionRequired)
    }

    fn receive(
        tcp: &TcpStream,
        tls: &mut ClientConnection,
        step: &Step<'_>,
    ) -> std::result::Result<usize, HandshakeError> {
        loop {
            tcp.set_read_timeout(Some(step.network_wait()?))
                .map_err(|_| ProviderError::Io)?;
            let result = tls.read_tls(&mut &*tcp);
            step.check()?;
            match result {
                Ok(n) => {
                    tls.process_new_packets().map_err(|error| match error {
                        rustls::Error::AlertReceived(AlertDescription::ProtocolVersion) => {
                            HandshakeError::VersionAlert
                        }
                        _ => ProviderError::ProtectionRequired.into(),
                    })?;
                    return Ok(n);
                }
                Err(ref error) if retry(error) => {}
                Err(_) => return Err(ProviderError::Disconnected.into()),
            }
        }
    }

    fn flush(
        tcp: &TcpStream,
        tls: &mut ClientConnection,
        step: &Step<'_>,
        sent: &mut bool,
    ) -> Result<()> {
        while tls.wants_write() {
            tcp.set_write_timeout(Some(step.network_wait()?))
                .map_err(|_| ProviderError::Io)?;
            *sent = true;
            let result = tls.write_tls(&mut &*tcp);
            step.check()?;
            match result {
                Ok(0) => return Err(ProviderError::Disconnected),
                Ok(_) => {}
                Err(ref error) if retry(error) => {}
                Err(_) => return Err(ProviderError::Disconnected),
            }
        }
        Ok(())
    }

    pub fn read(&mut self, bytes: &mut [u8], step: &Step<'_>) -> Result<usize> {
        if let Some(tls) = &mut self.tls {
            loop {
                step.check()?;
                match tls.reader().read(bytes) {
                    Ok(n) => return Ok(n),
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                        self.tls_eof = true;
                        return Ok(0);
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        Self::flush(&self.tcp, tls, step, &mut false)?;
                        Self::receive(&self.tcp, tls, step)
                            .map_err(HandshakeError::into_provider)?;
                    }
                    Err(_) => return Err(ProviderError::Io),
                }
            }
        }
        loop {
            self.tcp
                .set_read_timeout(Some(step.network_wait()?))
                .map_err(|_| ProviderError::Io)?;
            let result = (&self.tcp).read(bytes);
            step.check()?;
            match result {
                Ok(n) => return Ok(n),
                Err(ref error) if retry(error) => {}
                Err(_) => return Err(ProviderError::Disconnected),
            }
        }
    }

    pub fn write(&mut self, mut bytes: &[u8], step: &Step<'_>, sent: &mut bool) -> Result<()> {
        if let Some(tls) = &mut self.tls {
            while !bytes.is_empty() {
                step.check()?;
                let n = tls.writer().write(bytes).map_err(|_| ProviderError::Io)?;
                if n == 0 {
                    return Err(ProviderError::Io);
                }
                Self::flush(&self.tcp, tls, step, sent)?;
                bytes = &bytes[n..];
            }
            return Ok(());
        }
        while !bytes.is_empty() {
            self.tcp
                .set_write_timeout(Some(step.network_wait()?))
                .map_err(|_| ProviderError::Io)?;
            *sent = true;
            let result = (&self.tcp).write(bytes);
            step.check()?;
            match result {
                Ok(0) => return Err(ProviderError::Disconnected),
                Ok(n) => bytes = &bytes[n..],
                Err(ref error) if retry(error) => {}
                Err(_) => return Err(ProviderError::Disconnected),
            }
        }
        Ok(())
    }

    pub fn clean_eof(&self) -> bool {
        self.tls.is_some() && !self.tls_eof
    }

    pub fn finish_read(&mut self, step: &Step<'_>) -> Result<bool> {
        let clean = self.clean_eof();
        if clean {
            match self.finish_write(step) {
                Ok(()) | Err(ProviderError::Disconnected) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(clean)
    }

    pub fn finish_write(&mut self, step: &Step<'_>) -> Result<()> {
        if let Some(tls) = &mut self.tls {
            tls.send_close_notify();
            Self::flush(&self.tcp, tls, step, &mut false)?;
        }
        step.check()?;
        self.tcp
            .shutdown(Shutdown::Write)
            .map_err(|_| ProviderError::Disconnected)
    }
}

pub(super) struct Lines {
    pub wire: Wire,
    buf: Zeroizing<[u8; 8192]>,
    start: usize,
    end: usize,
}

impl Lines {
    pub fn new(wire: Wire) -> Self {
        Self {
            wire,
            buf: Zeroizing::new([0; 8192]),
            start: 0,
            end: 0,
        }
    }

    pub fn upgrade(
        &mut self,
        tls: ClientConnection,
        step: &Step<'_>,
    ) -> std::result::Result<(), HandshakeError> {
        if self.start != self.end {
            return Err(ProviderError::Protocol.into());
        }
        self.wire.upgrade(tls, step)
    }

    pub fn line(&mut self, limit: usize, step: &Step<'_>) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let mut line = Zeroizing::new(Vec::new());
        loop {
            step.check()?;
            if self.start == self.end {
                self.end = self.wire.read(&mut self.buf[..], step)?;
                self.start = 0;
                if self.end == 0 {
                    return if line.is_empty() {
                        Ok(None)
                    } else {
                        Err(ProviderError::Protocol)
                    };
                }
            }
            let bytes = &self.buf[self.start..self.end];
            let newline = bytes.iter().position(|&b| b == b'\n');
            let len = newline.map_or(bytes.len(), |i| i + 1);
            if line.len() + len > limit {
                return Err(ProviderError::Protocol);
            }
            if line.is_empty() && newline.is_none() {
                // A server can echo PASS. Never reallocate a partly read reply line.
                line.reserve_exact(limit);
            }
            line.extend_from_slice(&bytes[..len]);
            self.buf[self.start..self.start + len].zeroize();
            self.start += len;
            if newline.is_some() {
                return Ok(Some(line));
            }
        }
    }
}
