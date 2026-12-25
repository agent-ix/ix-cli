// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Invocation-owned endpoint that admits the API requests of one Helm command (FR-160).

mod http;
mod policy;

use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;

use ix_cluster::KubernetesApi;
use ix_trace_rs::implements;
use serde_json::json;
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

use policy::Policy;
pub(crate) use policy::{Admission, Operation, Verdict};

use crate::DeployError;
use crate::error::unavailable;

/// Run one command against an endpoint that forwards only its admitted requests.
///
/// The command receives the owner-only kubeconfig of the endpoint. Every thread of the
/// endpoint ended when this returns.
///
/// # Errors
/// Fails before the command starts when the endpoint cannot be created.
#[implements("FR-160-AC-1", "FR-160-AC-7")]
pub(crate) fn run<T>(
    api: &dyn KubernetesApi,
    admission: Admission<'_>,
    context: &str,
    command: impl FnOnce(&Path) -> T,
) -> Result<(T, Verdict), DeployError> {
    let failure = || unavailable("Cannot open the guarded Helm endpoint.");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| failure())?;
    let address = listener.local_addr().map_err(|_| failure())?;
    let token = token().ok_or_else(failure)?;
    let config = kubeconfig(address, context, &token).map_err(|_| failure())?;
    let policy = Mutex::new(Policy::new(api, admission));
    let stopped = AtomicBool::new(false);
    let result = thread::scope(|scope| {
        let _stop = Stop {
            flag: &stopped,
            address,
        };
        scope.spawn(|| {
            for connection in listener.incoming() {
                if stopped.load(Ordering::Acquire) {
                    return;
                }
                if let Ok(connection) = connection {
                    let (policy, token) = (&policy, token.as_str());
                    scope.spawn(move || {
                        // A broken client connection has no reader for a diagnostic.
                        let _ = serve(connection, policy, api, token);
                    });
                }
            }
        });
        command(config.path())
    });
    let policy = policy.into_inner().unwrap_or_else(PoisonError::into_inner);
    Ok((result, policy.verdict()))
}

/// Ends the accept loop, also when the command panics.
struct Stop<'a> {
    flag: &'a AtomicBool,
    address: SocketAddr,
}

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::Release);
        // The accept loop reads the flag after each connection.
        let _ = TcpStream::connect(self.address);
    }
}

fn serve(
    mut connection: TcpStream,
    policy: &Mutex<Policy<'_>>,
    api: &dyn KubernetesApi,
    token: &str,
) -> io::Result<()> {
    let answer = match http::Request::read(&mut connection)? {
        Some(request) if request.bears(token) => policy::answer(policy, api, &request),
        Some(_) => policy::Answer::refused(401, "The request has no invocation token."),
        None => policy::Answer::refused(400, "The request is outside the supported protocol."),
    };
    http::respond(&mut connection, answer)?;
    connection.flush()
}

fn token() -> Option<Zeroizing<String>> {
    let mut bytes = Zeroizing::new([0_u8; 32]);
    aws_lc_rs::rand::fill(bytes.as_mut_slice()).ok()?;
    let mut token = Zeroizing::new(String::with_capacity(64));
    for byte in bytes.iter() {
        write!(token, "{byte:02x}").ok()?;
    }
    Some(token)
}

fn kubeconfig(address: SocketAddr, context: &str, token: &str) -> io::Result<NamedTempFile> {
    const NAME: &str = "ix";
    let mut file = NamedTempFile::new()?;
    let config = json!({
        "apiVersion": "v1",
        "kind": "Config",
        "current-context": context,
        "clusters": [{"name": NAME, "cluster": {"server": format!("http://{address}")}}],
        "contexts": [{"name": context, "context": {"cluster": NAME, "user": NAME}}],
        "users": [{"name": NAME, "user": {"token": token}}],
    });
    file.write_all(config.to_string().as_bytes())?;
    file.flush()?;
    Ok(file)
}
