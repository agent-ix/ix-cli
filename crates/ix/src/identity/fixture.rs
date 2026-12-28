// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Recorded Kubernetes API for identity tests.

use std::ffi::OsStr;
use std::io::Cursor;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use ix_cluster::{
    ApiConnection, ApiMethod, ApiReadiness, ApiReply, ApiRequest, Cluster, CommandRequest,
    CommandResult, Context, Environment, Error, ErrorCode, Executor, KubernetesApi, Program,
    Target,
};

use super::Failure;
use super::principal::{OPERATOR, Principals};

/// One request as the fixture received it.
#[derive(Clone)]
pub(super) struct Call {
    /// The candidate bearer, or `None` for the selected principal.
    pub(super) bearer: Option<String>,
    pub(super) method: ApiMethod,
    pub(super) path: String,
    pub(super) operator: Option<String>,
    pub(super) body: String,
}

/// Status and body, or `None` for a transport failure.
type Handler = dyn Fn(&Call) -> Option<(u16, String)> + Send + Sync;

#[derive(Clone)]
pub(super) struct Fake {
    handler: Arc<Handler>,
    calls: Arc<Mutex<Vec<Call>>>,
}

impl Fake {
    pub(super) fn new(
        handler: impl Fn(&Call) -> Option<(u16, String)> + Send + Sync + 'static,
    ) -> Self {
        Self {
            handler: Arc::new(handler),
            calls: Arc::default(),
        }
    }

    /// A selected cluster administrator.
    pub(super) fn elevated() -> Self {
        Self::new(|_| Some(subject_reply("kubernetes-admin")))
    }

    /// A selected operator principal.
    pub(super) fn operator() -> Self {
        Self::new(|_| Some(subject_reply(OPERATOR)))
    }

    pub(super) fn calls(&self) -> Vec<Call> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn api(&self, bearer: Option<&str>) -> Box<dyn KubernetesApi> {
        Box::new(Api {
            fake: self.clone(),
            bearer: bearer.map(str::to_owned),
        })
    }
}

pub(super) fn subject_reply(username: &str) -> (u16, String) {
    (
        201,
        serde_json::json!({
            "apiVersion":"authentication.k8s.io/v1",
            "kind":"SelfSubjectReview",
            "status":{"userInfo":{"username":username}},
        })
        .to_string(),
    )
}

impl Principals for Fake {
    fn selected(&self) -> Result<Box<dyn KubernetesApi>, Failure> {
        Ok(self.api(None))
    }

    fn bearer(&self, token: &str) -> Result<Box<dyn KubernetesApi>, Failure> {
        Ok(self.api(Some(token)))
    }
}

struct Api {
    fake: Fake,
    bearer: Option<String>,
}

impl Api {
    fn record(&self, request: &ApiRequest<'_>, operator: Option<&str>) -> Result<ApiReply, Error> {
        let call = Call {
            bearer: self.bearer.clone(),
            method: request.method,
            path: request.path.to_owned(),
            operator: operator.map(str::to_owned),
            body: String::from_utf8_lossy(request.body).into_owned(),
        };
        self.fake
            .calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call.clone());
        let (status, body) = (self.fake.handler)(&call)
            .ok_or_else(|| Error::new(ErrorCode::Provider, "Fixture transport failed."))?;
        Ok(ApiReply {
            status,
            content_type: None,
            body: Box::new(Cursor::new(body.into_bytes())),
        })
    }
}

impl KubernetesApi for Api {
    fn send(&self, request: ApiRequest<'_>) -> Result<ApiReply, Error> {
        self.record(&request, None)
    }

    fn send_as_operator(&self, request: ApiRequest<'_>, token: &str) -> Result<ApiReply, Error> {
        self.record(&request, Some(token))
    }
}

const KUBECONFIG: &[u8] = br#"{
  "apiVersion":"v1","kind":"Config","current-context":"kind-platform",
  "clusters":[{"name":"selected","cluster":{"server":"https://127.0.0.1:54321","certificate-authority-data":"fixture"}}],
  "contexts":[{"name":"kind-platform","context":{"cluster":"selected","user":"operator"}}],
  "users":[{"name":"operator","user":{"token":"synthetic-operator"}}]
}"#;

/// Local commands of one verified cluster, with a clock that tests can advance.
pub(super) struct Host {
    pub(super) log: Mutex<Vec<String>>,
    pub(super) deployment_containers: Mutex<Option<Vec<serde_json::Value>>>,
    pub(super) observed_generation: Mutex<Option<i64>>,
    pub(super) pods: Mutex<Option<Vec<serde_json::Value>>>,
    pub(super) denied_permission: Mutex<Option<String>>,
    /// The `get namespaces` reply, or `None` when the list is denied.
    pub(super) namespaces: Option<Vec<&'static str>>,
    start: Instant,
    pub(super) elapsed: Arc<Mutex<Duration>>,
    pub(super) cancelled: Arc<AtomicBool>,
}

impl Host {
    pub(super) fn new() -> Self {
        Self {
            log: Mutex::default(),
            deployment_containers: Mutex::default(),
            observed_generation: Mutex::default(),
            pods: Mutex::default(),
            denied_permission: Mutex::default(),
            namespaces: Some(vec!["auth", "platform", "system", "unrelated"]),
            start: Instant::now(),
            elapsed: Arc::default(),
            cancelled: Arc::default(),
        }
    }

    pub(super) fn context(&self, lock_root: &Path) -> Result<Context, Error> {
        Cluster::connect(
            self,
            Target::try_new(None)?,
            Environment {
                docker_context: None,
                docker_host: Some(OsStr::new("unix:///fixture/docker.sock")),
                kubeconfig: None,
                lock_root,
            },
        )?
        .identity_context()
    }
}

impl Executor for Host {
    #[expect(
        clippy::too_many_lines,
        reason = "the fixture enumerates the exact provider argv surface"
    )]
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, Error> {
        let args = request
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(args.join(" "));
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        let reply = |stdout: Vec<u8>| {
            Ok(CommandResult {
                code: Some(0),
                stdout,
                stderr: Vec::new(),
            })
        };
        match (request.program, args.as_slice()) {
            (Program::Docker, ["info", ..]) => reply(b"fixture-daemon".to_vec()),
            (Program::Kind, ["get", "kubeconfig", ..])
            | (Program::Kubectl, ["config", "view", ..]) => reply(KUBECONFIG.to_vec()),
            (Program::Kubectl, [_, _, "auth", "can-i", ..]) => {
                let denied = self
                    .denied_permission
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_ref()
                    .is_some_and(|permission| args.contains(&permission.as_str()));
                reply(if denied { b"no".to_vec() } else { b"yes".to_vec() })
            }
            (
                Program::Kubectl,
                [
                    "--context",
                    "kind-platform",
                    "get",
                    "deployment/identity",
                    ..,
                ],
            ) => {
                let containers = self
                    .deployment_containers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
                    .unwrap_or_else(|| {
                        vec![
                            serde_json::json!({"name":"sidecar"}),
                            serde_json::json!({"name":"fastapi","envFrom":[
                                {"configMapRef":{"name":"identity-config"}},
                                {"secretRef":{"name":"identity-secrets"}}
                            ]}),
                        ]
                    });
                let observed = self
                    .observed_generation
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .unwrap_or(7);
                reply(
                    serde_json::json!({
                        "metadata":{"name":"identity","namespace":"auth","uid":"identity-deployment-uid","generation":7,"annotations":{"deployment.kubernetes.io/revision":"3"}},
                        "spec":{"template":{"spec":{"containers":containers}}},
                        "status":{"observedGeneration":observed}
                    })
                    .to_string()
                    .into_bytes(),
                )
            }
            (
                Program::Kubectl,
                ["--context", "kind-platform", "get", "replicasets", "-n", "auth", "-o", "json"],
            ) => reply(
                serde_json::json!({"items":[{
                    "metadata":{"name":"identity-3","uid":"identity-rs-uid","annotations":{"deployment.kubernetes.io/revision":"3"},"ownerReferences":[{"kind":"Deployment","uid":"identity-deployment-uid"}]},
                    "spec":{"template":{"spec":{"containers":[
                        {"name":"sidecar"},
                        {"name":"fastapi","envFrom":[
                            {"configMapRef":{"name":"identity-config"}},
                            {"secretRef":{"name":"identity-secrets"}}
                        ]}
                    ]}}}
                }]})
                .to_string()
                .into_bytes(),
            ),
            (
                Program::Kubectl,
                ["--context", "kind-platform", "get", "pods", "-n", "auth", "-o", "json"],
            ) => {
                let pods = self
                    .pods
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
                    .unwrap_or_else(|| {
                        vec![serde_json::json!({
                            "metadata":{"name":"identity-3-current","uid":"identity-current-pod-uid","ownerReferences":[{"kind":"ReplicaSet","uid":"identity-rs-uid"}]},
                            "spec":{"containers":[{"name":"fastapi","envFrom":[{"configMapRef":{"name":"identity-config"}},{"secretRef":{"name":"identity-secrets"}}]}]},
                            "status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}],"containerStatuses":[{"name":"fastapi","ready":true}]}
                        })]
                    });
                reply(serde_json::json!({"items":pods}).to_string().into_bytes())
            }
            (Program::Kubectl, [_, _, "get", "namespaces", ..]) => {
                let names = self
                    .namespaces
                    .as_ref()
                    .ok_or_else(|| Error::new(ErrorCode::ApiDenied, "Fixture denied the list."))?;
                let items = names
                    .iter()
                    .map(|name| serde_json::json!({"metadata":{"name":name}}))
                    .collect::<Vec<_>>();
                reply(
                    serde_json::json!({ "items": items })
                        .to_string()
                        .into_bytes(),
                )
            }
            (Program::Kubectl, [_, _, "get", "secret/ix-cli-admin-token", ..]) => reply(
                serde_json::json!({
                    "apiVersion":"v1","kind":"Secret","type":"kubernetes.io/service-account-token",
                    "metadata":{"name":"ix-cli-admin-token","namespace":"system",
                        "annotations":{"kubernetes.io/service-account.name":"ix-cli-admin"}},
                    "data":{"token":"c3ludGhldGljLWNhbmRpZGF0ZQ=="}
                })
                .to_string()
                .into_bytes(),
            ),
            (Program::Browser, _) => reply(Vec::new()),
            _ => Err(Error::new(ErrorCode::Failed, "Unexpected fixture command.")),
        }
    }

    fn connect_api(&self, _: SocketAddr, _: Duration) -> Result<ApiConnection, Error> {
        Ok(ApiConnection::Connected)
    }

    fn api_readiness(&self, _: &Context, _: Duration) -> Result<ApiReadiness, Error> {
        Ok(ApiReadiness::Ready)
    }

    fn check_cancelled(&self) -> Result<(), Error> {
        if self.cancelled.load(Ordering::SeqCst) {
            Err(Error::new(ErrorCode::Interrupted, "Fixture cancelled."))
        } else {
            Ok(())
        }
    }

    fn pause(&self, duration: Duration) {
        *self.elapsed.lock().unwrap_or_else(PoisonError::into_inner) += duration;
    }

    fn now(&self) -> Instant {
        self.start + *self.elapsed.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
