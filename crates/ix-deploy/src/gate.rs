// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Invocation-owned endpoint that admits the API requests of one Helm command (FR-160).

mod http;
mod narrow;
mod policy;
mod protobuf;
#[cfg(test)]
#[path = "gate/request_tests.rs"]
mod request_tests;
mod workers;

use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ix_cluster::{ApiReply, ApiRequest, Error, ErrorCode, KubernetesApi};
use ix_trace_rs::implements;
use serde_json::json;
use tempfile::TempDir;
use zeroize::Zeroizing;

use policy::Policy;
pub(crate) use policy::{Admission, Operation, Verdict};
#[cfg(test)]
pub(crate) use protobuf::decode;
use workers::{Connection, Connections, Stop};

use crate::DeployError;
use crate::error::unavailable;

/// Whether the temporary kubeconfig of a guarded Helm command can be kept private.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KubeconfigPrivacy {
    /// The file system API restricts the file to its owner.
    OwnerOnly,
    /// No such restriction can be guaranteed.
    Unavailable,
}

impl KubeconfigPrivacy {
    /// The guarantee of this platform. Only Unix file modes give one.
    pub(crate) const fn host() -> Self {
        if cfg!(unix) {
            Self::OwnerOnly
        } else {
            Self::Unavailable
        }
    }

    /// Admit guarded Helm commands only with a private kubeconfig.
    #[implements("FR-160-AC-10")]
    pub(crate) fn require(self) -> Result<(), DeployError> {
        match self {
            Self::OwnerOnly => Ok(()),
            Self::Unavailable => Err(unavailable(
                "Guarded Helm commands are unavailable because private temporary configuration cannot be guaranteed on this platform.",
            )),
        }
    }
}

/// Run one command against an endpoint that forwards only its admitted requests.
///
/// The command receives the owner-only kubeconfig of the endpoint. Every thread of the
/// endpoint ended when this returns.
///
/// # Errors
/// Fails before the command starts when the platform is unsupported or the endpoint
/// cannot be created.
#[implements("FR-160-AC-1", "FR-160-AC-7")]
pub(crate) fn run<T>(
    api: &dyn KubernetesApi,
    admission: Admission<'_>,
    context: &str,
    command: impl FnOnce(&Path) -> T,
) -> Result<(T, Verdict), DeployError> {
    KubeconfigPrivacy::host().require()?;
    let failure = || unavailable("Cannot open the guarded Helm endpoint.");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| failure())?;
    listener.set_nonblocking(true).map_err(|_| failure())?;
    let address = listener.local_addr().map_err(|_| failure())?;
    let token = token().ok_or_else(failure)?;
    let config = kubeconfig(address, context, &token).map_err(|_| failure())?;
    let connections = Connections::default();
    let policy = Mutex::new(Policy::new(
        RequestApi::new(api, connections.stopped(), Instant::now()),
        admission,
    ));
    let result = thread::scope(|scope| {
        let live = &connections;
        let (policy, token) = (&policy, token.as_str());
        let accept = scope.spawn(move || {
            workers::accept(&listener, live, |connection| {
                scope.spawn(move || {
                    // A broken client connection has no reader for a diagnostic.
                    let _ = serve(connection, policy, api, token);
                });
            });
        });
        let _stop = Stop::new(&connections, accept.thread());
        command(&config.path().join(CONFIG))
    });
    let policy = policy.into_inner().unwrap_or_else(PoisonError::into_inner);
    Ok((result, policy.verdict()))
}

fn serve<'a>(
    mut connection: Connection<'a>,
    policy: &Mutex<Policy<'a>>,
    api: &'a dyn KubernetesApi,
    token: &str,
) -> io::Result<()> {
    let answer = match http::Request::read(&mut connection)? {
        Some(mut request) => {
            if request.redeem(token) {
                let api = RequestApi::new(api, connection.stopped(), connection.deadline());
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

/// Once shutdown starts, no subsequent retry may reach the API. An already issued
/// request has a short transport budget and still settles before the guard is released.
#[derive(Clone, Copy)]
struct RequestApi<'a> {
    api: &'a dyn KubernetesApi,
    stopped: &'a AtomicBool,
    deadline: Instant,
}

impl<'a> RequestApi<'a> {
    const fn new(api: &'a dyn KubernetesApi, stopped: &'a AtomicBool, deadline: Instant) -> Self {
        Self {
            api,
            stopped,
            deadline,
        }
    }
}

impl KubernetesApi for RequestApi<'_> {
    fn send(&self, request: ApiRequest<'_>) -> Result<ApiReply, Error> {
        const UPSTREAM_LIMIT: Duration = Duration::from_secs(10);
        if self.stopped.load(Ordering::Acquire) {
            return Err(Error::new(
                ErrorCode::Interrupted,
                "The Helm endpoint has stopped.",
            ));
        }
        let now = Instant::now();
        if now >= self.deadline {
            return Err(Error::new(
                ErrorCode::Timeout,
                "The Helm request deadline elapsed.",
            ));
        }
        self.api
            .send_until(request, self.deadline.min(now + UPSTREAM_LIMIT))
    }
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

/// File name of the kubeconfig in its private directory.
const CONFIG: &str = "config";

/// Name the endpoint with the token as its base path.
///
/// Kubernetes clients send user credentials only to a TLS server, but they keep the base
/// path of a plain one in every request.
/// The directory also takes the discovery cache of Helm and ends with the command.
fn kubeconfig(address: SocketAddr, context: &str, token: &str) -> io::Result<TempDir> {
    const NAME: &str = "ix";
    let config = json!({
        "apiVersion": "v1",
        "kind": "Config",
        "current-context": context,
        "clusters": [{"name": NAME, "cluster": {"server": format!("http://{address}/{token}")}}],
        "contexts": [{"name": context, "context": {"cluster": NAME, "user": NAME}}],
        "users": [{"name": NAME, "user": {}}],
    });
    private_directory(&config.to_string())
}

/// Write the kubeconfig as an owner-only file in an owner-only temporary directory.
#[cfg(unix)]
fn private_directory(config: &str) -> io::Result<TempDir> {
    use std::fs::{OpenOptions, Permissions};
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    let directory = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(directory.path().join(CONFIG))?;
    file.write_all(config.as_bytes())?;
    file.flush()?;
    Ok(directory)
}

/// Write nothing where the file system API cannot restrict access to the owner.
#[cfg(not(unix))]
fn private_directory(_config: &str) -> io::Result<TempDir> {
    Err(io::ErrorKind::Unsupported.into())
}
