// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Connection admission and shutdown for one invocation.

#[cfg(test)]
#[path = "workers_tests.rs"]
mod tests;

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

/// Bound both live worker threads and the socket copies used to stop them.
const MAX_CONNECTIONS: usize = 16;
const REQUEST_LIMIT: Duration = Duration::from_secs(60);
const ACCEPT_INTERVAL: Duration = Duration::from_millis(10);
const OVERLOAD_REPLY: &[u8] =
    b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 1\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";

#[derive(Default)]
pub(super) struct Connections {
    stopped: AtomicBool,
    sockets: Mutex<[Option<TcpStream>; MAX_CONNECTIONS]>,
}

impl Connections {
    pub(super) const fn stopped(&self) -> &AtomicBool {
        &self.stopped
    }

    fn register(&self, stream: TcpStream, deadline: Instant) -> io::Result<Option<Connection<'_>>> {
        let mut sockets = self.sockets.lock().unwrap_or_else(PoisonError::into_inner);
        if self.stopped.load(Ordering::Acquire) {
            return Ok(None);
        }
        let Some((slot, socket)) = sockets
            .iter_mut()
            .enumerate()
            .find(|(_, item)| item.is_none())
        else {
            drop(sockets);
            // Refuse before reading a request or starting a worker. A slow
            // client must not block the listener or the worker-slot lock.
            let mut stream = stream;
            if stream.set_nonblocking(true).is_ok() {
                let _ = stream.write_all(OVERLOAD_REPLY);
                let _ = stream.shutdown(Shutdown::Write);
            }
            return Ok(None);
        };
        stream.set_nonblocking(false)?;
        *socket = Some(stream.try_clone()?);
        Ok(Some(Connection {
            stream,
            slot,
            connections: self,
            deadline,
        }))
    }

    fn close(&self) {
        self.stopped.store(true, Ordering::Release);
        let sockets = self.sockets.lock().unwrap_or_else(PoisonError::into_inner);
        for stream in sockets.iter().flatten() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

/// Stop admitting work and wake both the listener and any blocked client I/O.
pub(super) struct Stop<'a> {
    connections: &'a Connections,
    accept: Thread,
}

impl<'a> Stop<'a> {
    pub(super) fn new(connections: &'a Connections, accept: &Thread) -> Self {
        Self {
            connections,
            accept: accept.clone(),
        }
    }
}

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.connections.close();
        self.accept.unpark();
    }
}

pub(super) fn accept<'a>(
    listener: &TcpListener,
    connections: &'a Connections,
    mut serve: impl FnMut(Connection<'a>),
) {
    while !connections.stopped.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                if let Ok(Some(connection)) =
                    connections.register(stream, Instant::now() + REQUEST_LIMIT)
                {
                    serve(connection);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::park_timeout(ACCEPT_INTERVAL);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// One worker slot. Its entire request and response share the deadline set on accept.
pub(super) struct Connection<'a> {
    stream: TcpStream,
    slot: usize,
    connections: &'a Connections,
    deadline: Instant,
}

impl<'a> Connection<'a> {
    pub(super) const fn stopped(&self) -> &'a AtomicBool {
        self.connections.stopped()
    }

    pub(super) const fn deadline(&self) -> Instant {
        self.deadline
    }

    fn remaining(&self) -> io::Result<Duration> {
        if self.stopped().load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "The Helm endpoint stopped.",
            ));
        }
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The Helm request deadline elapsed.",
                )
            })
    }
}

impl Drop for Connection<'_> {
    fn drop(&mut self) {
        let mut sockets = self
            .connections
            .sockets
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(socket) = sockets.get_mut(self.slot) {
            *socket = None;
        }
    }
}

impl Read for Connection<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(output)
    }
}

impl Write for Connection<'_> {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(input)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
