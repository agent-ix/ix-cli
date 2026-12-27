// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::net::Ipv4Addr;
use std::sync::mpsc;

use ix_trace_rs::trace;

use super::*;

type Test = Result<(), Box<dyn std::error::Error>>;

fn pair(listener: &TcpListener) -> io::Result<(TcpStream, TcpStream)> {
    let peer = TcpStream::connect(listener.local_addr()?)?;
    let (server, _) = listener.accept()?;
    Ok((server, peer))
}

#[test]
#[trace("FR-160-AC-7")]
fn a_worker_slot_can_be_reused_but_the_number_of_live_slots_is_bounded() -> Test {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let connections = Connections::default();
    let mut slots = Vec::new();
    let deadline = Instant::now() + REQUEST_LIMIT;
    for _ in 0..MAX_CONNECTIONS {
        let (server, peer) = pair(&listener)?;
        slots.push((
            connections
                .register(server, deadline)?
                .ok_or("expected a slot")?,
            peer,
        ));
    }
    let (server, mut peer) = pair(&listener)?;
    assert!(connections.register(server, deadline)?.is_none());
    peer.set_read_timeout(Some(Duration::from_secs(1)))?;
    let mut response = String::new();
    peer.read_to_string(&mut response)?;
    assert!(response.starts_with("HTTP/1.1 503 Service Unavailable\r\n"));
    assert!(response.ends_with("Content-Length: 0\r\n\r\n"));
    drop(slots.pop());
    let (server, _peer) = pair(&listener)?;
    assert!(connections.register(server, deadline)?.is_some());
    Ok(())
}

#[test]
#[trace("FR-160-AC-7")]
fn shutdown_closes_an_existing_client_stream_and_refuses_new_workers() -> Test {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let connections = Connections::default();
    let (server, mut peer) = pair(&listener)?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut connection = connections
        .register(server, deadline)?
        .ok_or("expected a slot")?;
    thread::scope(|scope| -> Test {
        let (ready, started) = mpsc::channel();
        let (done, ended) = mpsc::channel();
        scope.spawn(move || {
            let _ = ready.send(());
            let mut byte = [0];
            let _ = done.send(connection.read_exact(&mut byte));
        });
        started.recv_timeout(Duration::from_secs(1))?;
        drop(Stop::new(&connections, &thread::current()));
        assert!(ended.recv_timeout(Duration::from_secs(1))?.is_err());
        Ok(())
    })?;
    peer.set_read_timeout(Some(Duration::from_secs(1)))?;
    assert_eq!(peer.read(&mut [0])?, 0);
    let (server, _peer) = pair(&listener)?;
    assert!(connections.register(server, deadline)?.is_none());
    Ok(())
}

#[test]
#[trace("FR-160-AC-7")]
fn a_request_cannot_read_more_bytes_or_write_after_its_deadline() -> Test {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let connections = Connections::default();
    let (server, mut peer) = pair(&listener)?;
    peer.write_all(b"ready")?;
    let mut connection = connections
        .register(server, Instant::now())?
        .ok_or("expected a slot")?;
    for result in [connection.read(&mut [0]), connection.write(b"reply")] {
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::TimedOut));
    }
    Ok(())
}
