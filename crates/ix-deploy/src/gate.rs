// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Invocation-owned endpoint that admits the API requests of one Helm command (FR-160).

mod http;
mod narrow;
mod policy;
mod protobuf;

use std::path::Path;

#[cfg(unix)]
use std::fmt::Write as _;
#[cfg(unix)]
use std::fs::{OpenOptions, Permissions};
#[cfg(unix)]
use std::io::{self, Write as _};
#[cfg(unix)]
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(unix)]
use std::sync::{Mutex, PoisonError};
#[cfg(unix)]
use std::thread;

use ix_cluster::KubernetesApi;
use ix_trace_rs::implements;
#[cfg(unix)]
use serde_json::json;
#[cfg(unix)]
use tempfile::TempDir;
#[cfg(unix)]
use zeroize::Zeroizing;

#[cfg(unix)]
use policy::Policy;
pub(crate) use policy::{Admission, Operation, Verdict};
#[cfg(test)]
pub(crate) use protobuf::decode;

use crate::DeployError;
use crate::error::unavailable;

/// Check whether a guarded Helm command can protect its invocation kubeconfig.
#[cfg(unix)]
pub(crate) fn require_supported_platform() -> Result<(), DeployError> {
    Ok(())
}

/// Refuse before any live operation mutates cluster state when the temporary
/// kubeconfig cannot be kept private on this platform.
#[cfg(not(unix))]
#[implements("FR-160-AC-10")]
pub(crate) fn require_supported_platform() -> Result<(), DeployError> {
    Err(unavailable(
        "Guarded Helm commands are unavailable because private temporary configuration cannot be guaranteed on this platform.",
    ))
}

/// Run one command against an endpoint that forwards only its admitted requests.
///
/// The command receives the owner-only kubeconfig of the endpoint. Every thread of the
/// endpoint ended when this returns.
///
/// # Errors
/// Fails before the command starts when the endpoint cannot be created.
#[cfg(unix)]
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
        command(&config.path().join(CONFIG))
    });
    let policy = policy.into_inner().unwrap_or_else(PoisonError::into_inner);
    Ok((result, policy.verdict()))
}

/// Refuse to expose credential-bearing Helm configuration when the platform's
/// temporary-file API cannot establish the owner-only permissions used by the gate.
#[cfg(not(unix))]
#[implements("FR-160-AC-10")]
pub(crate) fn run<T>(
    _api: &dyn KubernetesApi,
    _admission: Admission<'_>,
    _context: &str,
    _command: impl FnOnce(&Path) -> T,
) -> Result<(T, Verdict), DeployError> {
    require_supported_platform()?;
    Err(unavailable(
        "Guarded Helm commands are unavailable because private temporary configuration cannot be guaranteed on this platform.",
    ))
}

/// Ends the accept loop, also when the command panics.
#[cfg(unix)]
struct Stop<'a> {
    flag: &'a AtomicBool,
    address: SocketAddr,
}

#[cfg(unix)]
impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::Release);
        // The accept loop reads the flag after each connection.
        let _ = TcpStream::connect(self.address);
    }
}

#[cfg(unix)]
fn serve(
    mut connection: TcpStream,
    policy: &Mutex<Policy<'_>>,
    api: &dyn KubernetesApi,
    token: &str,
) -> io::Result<()> {
    let answer = match http::Request::read(&mut connection)? {
        Some(mut request) => {
            if request.redeem(token) {
                policy::answer(policy, api, &request)
            } else {
                policy::Answer::refused(401, "The request has no invocation token.")
            }
        }
        None => policy::Answer::refused(400, "The request is outside the supported protocol."),
    };
    http::respond(&mut connection, answer)?;
    connection.flush()
}

#[cfg(unix)]
fn token() -> Option<Zeroizing<String>> {
    let mut bytes = Zeroizing::new([0_u8; 32]);
    aws_lc_rs::rand::fill(bytes.as_mut_slice()).ok()?;
    let mut token = Zeroizing::new(String::with_capacity(64));
    for byte in bytes.iter() {
        write!(token, "{byte:02x}").ok()?;
    }
    Some(token)
}

/// File name of the kubeconfig in its private directory.
#[cfg(unix)]
const CONFIG: &str = "config";

/// Name the endpoint with the token as its base path.
///
/// Kubernetes clients send user credentials only to a TLS server, but they keep the base
/// path of a plain one in every request.
/// The directory also takes the discovery cache of Helm and ends with the command.
#[cfg(unix)]
fn kubeconfig(address: SocketAddr, context: &str, token: &str) -> io::Result<TempDir> {
    const NAME: &str = "ix";
    let directory = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()?;
    let config = json!({
        "apiVersion": "v1",
        "kind": "Config",
        "current-context": context,
        "clusters": [{"name": NAME, "cluster": {"server": format!("http://{address}/{token}")}}],
        "contexts": [{"name": context, "context": {"cluster": NAME, "user": NAME}}],
        "users": [{"name": NAME, "user": {}}],
    });
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(directory.path().join(CONFIG))?;
    file.write_all(config.to_string().as_bytes())?;
    file.flush()?;
    Ok(directory)
}
