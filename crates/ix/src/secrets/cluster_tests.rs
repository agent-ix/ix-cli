// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Shared-age policy through the real bootstrap preflight boundary.

use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::net::SocketAddr;
use std::time::Duration;

use ix_cluster::{
    ApiConnection, ApiReadiness, BootstrapCapabilities, BootstrapConfig, BootstrapRequest,
    BootstrapServices, Cluster, CommandRequest, CommandResult, Context, CredentialBroker,
    DeploymentGuard, Environment, Error, ErrorCode, Executor, ManifestSource, Mount, Program,
    Target,
};
use ix_secrets::{AgeStores, BackendMode, SecretsErrorCode, Session, SystemKeyring};
use ix_trace_rs::trace;

use super::{GHCR, InvocationSecrets, preflight_ghcr};

#[derive(Default)]
struct RecordingExecutor(RefCell<Vec<&'static str>>);

impl Executor for RecordingExecutor {
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, Error> {
        let action = request.args.first().and_then(|arg| arg.to_str());
        let (event, stdout) = match (request.program, action) {
            (Program::Docker, Some("info")) => ("docker info", b"fixture-daemon".as_slice()),
            (Program::Kind, Some("version")) => ("kind version", b"fixture-kind".as_slice()),
            (Program::Kubectl, Some("version")) => {
                ("kubectl version", b"fixture-kubectl".as_slice())
            }
            _ => {
                self.0.borrow_mut().push("unexpected provider call");
                return Err(Error::new(
                    ErrorCode::Provider,
                    "Unexpected bootstrap provider call.",
                ));
            }
        };
        self.0.borrow_mut().push(event);
        Ok(CommandResult {
            code: Some(0),
            stdout: stdout.to_vec(),
            stderr: Vec::new(),
        })
    }

    fn connect_api(
        &self,
        _endpoint: SocketAddr,
        _timeout: Duration,
    ) -> Result<ApiConnection, Error> {
        self.0.borrow_mut().push("unexpected API call");
        Err(Error::new(
            ErrorCode::Provider,
            "Unexpected bootstrap API call.",
        ))
    }

    fn check_cancelled(&self) -> Result<(), Error> {
        Ok(())
    }

    fn api_readiness(&self, _context: &Context, _timeout: Duration) -> Result<ApiReadiness, Error> {
        self.0.borrow_mut().push("unexpected readiness call");
        Err(Error::new(
            ErrorCode::Provider,
            "Unexpected bootstrap readiness call.",
        ))
    }
}

struct SharedBroker<'a> {
    session: &'a InvocationSecrets,
    refusal: Option<SecretsErrorCode>,
}

impl CredentialBroker for SharedBroker<'_> {
    type Credential = ();

    fn resolve(&mut self, reconfigure: bool) -> Result<Self::Credential, Error> {
        let gate = GHCR.declaration().and_then(|declaration| {
            preflight_ghcr(self.session, &declaration, reconfigure, || Ok(false))
        });
        gate.map_err(|error| {
            self.refusal = Some(error.code());
            Error::new(ErrorCode::Unavailable, error.to_string())
        })
    }
}

#[derive(Default)]
struct RecordingServices(Vec<&'static str>);

impl BootstrapServices<SharedBroker<'_>> for RecordingServices {
    type Plan = ();

    fn preflight(
        &mut self,
        _target: &Target,
        _request: &BootstrapRequest,
        _credential: Option<()>,
    ) -> Result<(), Error> {
        self.0.push("plan");
        Ok(())
    }

    fn deploy_defaults(
        &mut self,
        (): &Self::Plan,
        _guard: &DeploymentGuard<'_>,
    ) -> Result<(), Error> {
        self.0.push("release deployment");
        Ok(())
    }

    fn deploy_identity(
        &mut self,
        (): &Self::Plan,
        _guard: &DeploymentGuard<'_>,
    ) -> Result<(), Error> {
        self.0.push("identity deployment");
        Ok(())
    }

    fn seed_admin(&mut self, (): &Self::Plan, _context: &Context) -> Result<(), Error> {
        self.0.push("administrator seed");
        Ok(())
    }
}

#[test]
#[trace("FR-067-AC-2", "FR-053-AC-5")]
fn shared_age_refuses_recording_bootstrap_before_any_provider_effect()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let user_root = temp.path().join("shared-age");
    let mount = temp.path().join("mounted");
    let lock = temp.path().join("lock");
    let session = Session::new(
        BackendMode::AgeFile,
        SystemKeyring,
        AgeStores::new(user_root.clone(), None),
        (|_| None) as fn(&str) -> Option<OsString>,
    );
    let config = BootstrapConfig {
        data_root: None,
        mounts: vec![Mount::try_new(mount.clone(), true)?],
        hosts: vec!["dev.ix".into()],
        ports: ix_cluster::HostPorts::default(),
        cert_manager: ManifestSource::cert_manager("v1.14.5")?,
        ingress: ManifestSource::ingress_nginx("v1.15.1")?,
        cert_manager_timeout: Duration::from_secs(1),
        ingress_timeout: Duration::from_secs(1),
        certificate_timeout: Duration::from_secs(1),
    };
    for reconfigure_credentials in [false, true] {
        let executor = RecordingExecutor::default();
        let cluster = Cluster::connect(
            &executor,
            Target::try_new(Some(OsStr::new("credential-fixture")))?,
            Environment {
                docker_context: None,
                docker_host: Some(OsStr::new("unix:///unreachable-fixture.sock")),
                kubeconfig: None,
                lock_root: &lock,
            },
        )?;
        let request = BootstrapRequest {
            reconfigure_credentials,
            ..BootstrapRequest::default()
        };
        let mut broker = SharedBroker {
            session: &session,
            refusal: None,
        };
        let mut services = RecordingServices::default();
        let result = cluster.init(
            &request,
            &config,
            BootstrapCapabilities {
                credentials: &mut broker,
                services: &mut services,
            },
            |_| {},
        );
        assert_eq!(
            result.err().map(|error| error.code()),
            Some(ErrorCode::Unavailable)
        );
        assert_eq!(broker.refusal, Some(SecretsErrorCode::SharedAgeReadOnly));
        assert_eq!(
            *executor.0.borrow(),
            ["docker info", "kind version", "kubectl version"]
        );
        assert_eq!(services.0, [] as [&str; 0]);
        assert!(!mount.exists());
        assert!(!user_root.exists());
    }
    Ok(())
}
