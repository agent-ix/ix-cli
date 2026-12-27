// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Provider-bound lifecycle scenarios over a disposable synthetic instance.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ix_cluster::{
    ApiConnection, ApiReadiness, BootstrapCapabilities, BootstrapConfig, BootstrapRequest,
    BootstrapServices, CatalogEntry, Cluster, ClusterIdentity, ClusterReason, ClusterState,
    CommandRequest, CommandResult, Context, CredentialBroker, DeploymentGuard, DownReport,
    Environment, Error, ErrorCode, Executor, ManifestSource, MemberOutcome, Mount, Observed, Phase,
    PhaseResult, PodPhase, Power, Program, PromptReply, Question, RefreshMode, Target, TunnelHook,
};
use ix_trace_rs::trace;
use serde::Deserialize as _;
use serde_json::{Value, json};
use tempfile::TempDir;

#[path = "lifecycle/bootstrap.rs"]
mod bootstrap;
#[path = "lifecycle/events.rs"]
mod events;
#[path = "lifecycle/power_and_teardown.rs"]
mod power_and_teardown;
#[path = "lifecycle/status.rs"]
mod status;

const TARGET: &str = "example";
const CONTROL: &str = "example-control-plane";
const WORKER: &str = "example-worker";
const LAST_WORKER: &str = "example-worker2";
const WILDCARD: &str = "ix-dev-wildcard-cert";
const INGRESS: &str = "ix-tls";
const TIMEOUT: Duration = Duration::from_secs(2);

struct Fixture {
    state: RefCell<State>,
    started: Instant,
    paused: Cell<Duration>,
    /// Shared lock of a status check, which ends at the next pause.
    checking: Cell<Option<File>>,
}

#[derive(Clone, Copy)]
enum InspectionFault {
    Unavailable,
    Malformed,
    Replaced,
}

#[derive(Clone, Copy)]
enum ReadyReply {
    Healthy,
    Starting,
    NeverReady,
    ForbiddenAtFirst,
    Forbidden,
    Denied,
    Invalid,
}

#[derive(Clone, Copy)]
enum KubeconfigFault {
    Refused,
    TimedOut,
}

#[derive(Clone, Copy, Debug)]
enum LeafFault {
    CertificateRefused,
    CertificateMalformed,
    SecretRefused,
    SecretNotBase64,
    SecretNotCertificate,
}

#[derive(Clone, Copy)]
enum DeleteFault {
    Refused,
    TimedOut,
    Unconfirmed,
    Interrupted,
    InterruptedAfterEffect,
}

#[derive(Clone, Copy)]
enum AdmissionFault {
    /// One installed webhook, as JSON.
    ActiveWebhook(&'static str),
    ActivePolicy,
    IncompleteApply,
    RetainedSidecar,
    CachedSidecar,
    PodPullPolicy,
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "independent provider faults and simulated external state"
)]
struct State {
    present: bool,
    owned: bool,
    ids: BTreeMap<&'static str, String>,
    powers: BTreeMap<&'static str, bool>,
    mount: Option<String>,
    refused_node: Option<&'static str>,
    fail_list: bool,
    malformed_list: bool,
    forged: bool,
    bad_kubeconfig: Option<bool>,
    kind_kubeconfig: Option<KubeconfigFault>,
    connection_pending: bool,
    endpoint_down: bool,
    slow_connect: bool,
    delete_fault: Option<DeleteFault>,
    /// Text of the objects whose webhook does not answer.
    webhook_down: Option<&'static str>,
    withhold_issuance: bool,
    access: Vec<u8>,
    ready_reply: ReadyReply,
    use_scoped: bool,
    cancel_on_start: Option<&'static str>,
    fault_after_effect: Option<(&'static str, InspectionFault)>,
    next_inspection: Option<InspectionFault>,
    cancelled: bool,
    cancel_discovery: bool,
    missing_cache: Option<(&'static str, &'static str)>,
    admission_fault: Option<AdmissionFault>,
    fail_export: bool,
    fail_pods: bool,
    /// Error text with which every apply fails.
    apply_error: Option<String>,
    /// Kubernetes lists by resource. Null refuses the read.
    lists: BTreeMap<&'static str, Value>,
    cancel_after_leaf: bool,
    leaf_fault: Option<(&'static str, LeafFault)>,
    leaves: BTreeMap<String, BTreeSet<String>>,
    issued: BTreeMap<String, bool>,
    calls: Vec<String>,
    writes: Vec<String>,
    users: Vec<String>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            state: RefCell::new(State {
                present: true,
                owned: true,
                ids: BTreeMap::from([(CONTROL, "a".repeat(64)), (WORKER, "b".repeat(64))]),
                powers: BTreeMap::from([(CONTROL, true), (WORKER, true)]),
                mount: None,
                refused_node: None,
                fail_list: false,
                malformed_list: false,
                forged: false,
                bad_kubeconfig: None,
                kind_kubeconfig: None,
                connection_pending: false,
                endpoint_down: false,
                slow_connect: false,
                delete_fault: None,
                webhook_down: None,
                withhold_issuance: false,
                access: Vec::new(),
                ready_reply: ReadyReply::Healthy,
                use_scoped: false,
                cancel_on_start: None,
                fault_after_effect: None,
                next_inspection: None,
                cancelled: false,
                cancel_discovery: false,
                missing_cache: None,
                admission_fault: None,
                fail_export: false,
                fail_pods: false,
                apply_error: None,
                lists: BTreeMap::new(),
                cancel_after_leaf: false,
                leaf_fault: None,
                leaves: BTreeMap::new(),
                issued: BTreeMap::new(),
                calls: Vec::new(),
                writes: Vec::new(),
                users: Vec::new(),
            }),
            started: Instant::now(),
            paused: Cell::new(Duration::ZERO),
            checking: Cell::new(None),
        }
    }

    fn cluster<'a>(&'a self, lock_root: &'a Path) -> Result<Cluster<'a, Self>, Error> {
        Cluster::connect(
            self,
            Target::try_new(Some(OsStr::new(TARGET)))?,
            Environment {
                docker_context: None,
                docker_host: Some(OsStr::new("unix:///fixture-docker.sock")),
                kubeconfig: Some(OsStr::new("/unused-fixture-kubeconfig")),
                lock_root,
            },
        )
    }

    fn writes(&self) -> Vec<String> {
        self.state.borrow().writes.clone()
    }

    fn add_worker(&self) {
        let mut state = self.state.borrow_mut();
        state.ids.insert(LAST_WORKER, "d".repeat(64));
        state.powers.insert(LAST_WORKER, true);
    }

    fn kubeconfig(state: &State, provider: bool) -> Value {
        let target_server = "https://127.0.0.1:54321";
        let other_server = "https://127.0.0.1:54322";
        let (server, trust) = if !provider && state.forged {
            (other_server, "T1RIRVI=")
        } else {
            (target_server, "VEFSR0VU")
        };
        json!({
            "apiVersion": "v1", "kind": "Config",
            "clusters": [
                {"name": "example", "cluster": {"server":server,"certificate-authority-data":trust}},
                {"name": "neighbor", "cluster": {"server":other_server,"certificate-authority-data":"T1RIRVI="}}
            ],
            "contexts": [
                {"name":"kind-example","context":{"cluster":"example","user":"fixture-admin"}},
                {"name":"neighbor","context":{"cluster":"neighbor","user":"other-admin"}},
                {"name":"scoped","context":{"cluster":"example","user":"fixture-scoped"}}
            ],
            "users": [
                {"name":"fixture-admin", "user":{"token":"test-admin"}},
                {"name":"fixture-scoped", "user":{"token":"test-scoped"}},
                {"name":"other-admin", "user":{"token":"test-other"}}
            ],
            "current-context": if state.use_scoped {"scoped"} else {"neighbor"}
        })
    }
}

fn ok(bytes: impl Into<Vec<u8>>) -> CommandResult {
    CommandResult {
        code: Some(0),
        stdout: bytes.into(),
        stderr: Vec::new(),
    }
}

fn failed() -> CommandResult {
    CommandResult {
        code: Some(1),
        stdout: Vec::new(),
        stderr: Vec::new(),
    }
}

fn unavailable(text: impl Into<String>) -> Error {
    Error::new(ErrorCode::Unavailable, text)
}

fn json_result(value: &Value) -> Result<CommandResult, Error> {
    serde_json::to_vec(value)
        .map(ok)
        .map_err(|error| unavailable(error.to_string()))
}

fn interrupted(text: &str) -> Error {
    Error::new(ErrorCode::Interrupted, text)
}

impl Executor for Fixture {
    fn now(&self) -> Instant {
        self.started + self.paused.get()
    }

    fn pause(&self, duration: Duration) {
        drop(self.checking.take());
        self.paused.set(self.paused.get() + duration);
    }

    fn check_cancelled(&self) -> Result<(), Error> {
        if self.state.borrow().cancelled {
            Err(Error::new(
                ErrorCode::Interrupted,
                "Synthetic provider interrupted.",
            ))
        } else {
            Ok(())
        }
    }

    fn connect_api(&self, endpoint: SocketAddr, timeout: Duration) -> Result<ApiConnection, Error> {
        self.check_cancelled()?;
        assert_eq!(endpoint, SocketAddr::from(([127, 0, 0, 1], 54321)));
        let mut state = self.state.borrow_mut();
        state.calls.push("Probe verified endpoint".into());
        if state.slow_connect {
            self.pause(timeout);
        }
        let pending = std::mem::take(&mut state.connection_pending) || state.endpoint_down;
        Ok(if pending {
            ApiConnection::Pending
        } else {
            ApiConnection::Connected
        })
    }

    fn api_readiness(&self, context: &Context, _timeout: Duration) -> Result<ApiReadiness, Error> {
        self.check_cancelled()?;
        let mut state = self.state.borrow_mut();
        let context_name = if state.use_scoped {
            "scoped"
        } else {
            "kind-example"
        };
        assert_eq!(context.name(), context_name);
        state.calls.push("HTTPS GET /readyz".into());
        match state.ready_reply {
            ReadyReply::Healthy => Ok(ApiReadiness::Ready),
            ReadyReply::Starting => {
                state.ready_reply = ReadyReply::Healthy;
                Ok(ApiReadiness::Pending)
            }
            ReadyReply::NeverReady => Ok(ApiReadiness::Pending),
            ReadyReply::Forbidden => Ok(ApiReadiness::Forbidden),
            ReadyReply::ForbiddenAtFirst => {
                state.ready_reply = ReadyReply::Healthy;
                Ok(ApiReadiness::Forbidden)
            }
            ReadyReply::Denied => Err(Error::new(
                ErrorCode::ApiDenied,
                "Fixture readiness denied.",
            )),
            ReadyReply::Invalid => Err(Error::new(
                ErrorCode::Provider,
                "Fixture readiness invalid.",
            )),
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "the fixture enumerates the exact provider argv surface"
    )]
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, Error> {
        self.check_cancelled()?;
        let args: Vec<_> = request
            .args
            .iter()
            .map(|part| {
                part.to_str()
                    .ok_or_else(|| unavailable("non-unicode fixture argument"))
            })
            .collect::<Result<_, _>>()?;
        let mut state = self.state.borrow_mut();
        state
            .calls
            .push(format!("{:?} {}", request.program, args.join(" ")));
        match (request.program, args.as_slice()) {
            (Program::Docker, ["info", ..]) => Ok(ok("fixture-daemon")),
            (Program::Kind | Program::Kubectl, ["version", ..]) => Ok(ok("fixture-version")),
            (Program::Docker, ["inspect", "--type=container", "--", names @ ..]) => {
                match state.next_inspection.take() {
                    Some(InspectionFault::Unavailable) => return Ok(failed()),
                    Some(InspectionFault::Malformed) => return Ok(ok("broken inventory")),
                    Some(InspectionFault::Replaced) => {
                        state.ids.insert(LAST_WORKER, "f".repeat(64));
                    }
                    None => {}
                }
                let mut containers = Vec::new();
                for name in names {
                    let id = state
                        .ids
                        .get(name)
                        .ok_or_else(|| unavailable("unknown fixture node"))?;
                    let running = state
                        .powers
                        .get(name)
                        .ok_or_else(|| unavailable("unknown fixture power"))?;
                    let mounts = state.mount.as_ref().map_or_else(
                        || json!([]),
                        |path| json!([{"Type":"bind","Source":path,"Destination":path}]),
                    );
                    containers.push(json!({
                        "Id":id,"Name":format!("/{name}"),"Config":{"Labels":{"io.x-k8s.kind.cluster": if state.owned {TARGET} else {"neighbor"}}},
                        "State":{"Running":running}, "Mounts":mounts
                    }));
                }
                json_result(&Value::Array(containers))
            }
            (Program::Docker, [power @ ("start" | "stop"), "--", id]) => {
                let name = state
                    .ids
                    .iter()
                    .find(|(_, known)| known.as_str() == *id)
                    .map(|(name, _)| *name)
                    .ok_or_else(|| unavailable("wrong node identity"))?;
                state.writes.push(format!("{power} {name}"));
                if state.refused_node == Some(name) {
                    return Ok(failed());
                }
                state.powers.insert(name, *power == "start");
                if *power == "start" && state.cancel_on_start == Some(name) {
                    state.cancelled = true;
                    return Err(Error::new(
                        ErrorCode::Interrupted,
                        "Fixture interrupted after a started node.",
                    ));
                }
                if let Some((node, fault)) = state.fault_after_effect
                    && node == name
                {
                    state.next_inspection = Some(fault);
                }
                Ok(ok(""))
            }
            (Program::Docker, ["exec", "--", id, "crictl", "inspecti", "--", image]) => {
                let name = state
                    .ids
                    .iter()
                    .find(|(_, known)| known.as_str() == *id)
                    .map(|(name, _)| *name)
                    .ok_or_else(|| unavailable("wrong container identity for cache inspection"))?;
                if state.missing_cache == Some((name, *image)) {
                    Ok(failed())
                } else {
                    json_result(&json!({"status":{"id":"local-fixture-image"}}))
                }
            }
            (Program::Kind, ["get", "clusters"]) => Ok(if state.fail_list {
                failed()
            } else if state.cancel_discovery {
                state.cancelled = true;
                return Err(Error::new(
                    ErrorCode::Interrupted,
                    "Fixture interrupted during inventory.",
                ));
            } else if state.malformed_list {
                ok("could not read cluster inventory")
            } else if state.present {
                ok("example\nneighbor\n")
            } else {
                ok("neighbor\n")
            }),
            (Program::Kind, ["get", "nodes", "--name", TARGET]) => {
                Ok(ok(state.ids.keys().copied().collect::<Vec<_>>().join("\n")))
            }
            (Program::Kind, ["get", "kubeconfig", "--name", TARGET]) => {
                match state.kind_kubeconfig {
                    Some(KubeconfigFault::TimedOut) => {
                        Err(Error::new(ErrorCode::Timeout, "Fixture kind timeout."))
                    }
                    None if state.powers.get(CONTROL) == Some(&true) => {
                        json_result(&Self::kubeconfig(&state, true))
                    }
                    Some(KubeconfigFault::Refused) | None => Ok(failed()),
                }
            }
            (Program::Kind, ["delete", "cluster", "--name", TARGET]) => {
                state.writes.push("kind delete example".into());
                match state.delete_fault.take() {
                    Some(DeleteFault::Refused) => return Ok(failed()),
                    Some(DeleteFault::TimedOut) => {
                        return Err(Error::new(ErrorCode::Timeout, "Fixture delete timeout."));
                    }
                    Some(DeleteFault::Unconfirmed) => return Ok(ok("")),
                    Some(DeleteFault::Interrupted) => {
                        state.cancelled = true;
                        return Err(interrupted("Fixture interrupted during delete."));
                    }
                    Some(DeleteFault::InterruptedAfterEffect) => {
                        state.cancelled = true;
                        state.present = false;
                        return Err(interrupted("Fixture interrupted after delete."));
                    }
                    None => state.present = false,
                }
                Ok(ok(""))
            }
            (Program::Kind, ["create", "cluster", ..]) => {
                let config: Value = serde_json::from_slice(request.input)
                    .map_err(|error| unavailable(error.to_string()))?;
                if config.get("name").and_then(Value::as_str) != Some(TARGET)
                    || config
                        .pointer("/networking/apiServerAddress")
                        .and_then(Value::as_str)
                        != Some("127.0.0.1")
                    || config
                        .pointer("/nodes/0/extraPortMappings/1/hostPort")
                        .and_then(Value::as_u64)
                        != Some(443)
                {
                    return Err(unavailable("kind config is invalid"));
                }
                state.mount = config
                    .pointer("/nodes/0/extraMounts/0/hostPath")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                state.present = true;
                state.writes.push("kind create example".into());
                Ok(ok(""))
            }
            (Program::Kind, ["export", "kubeconfig", "--name", TARGET]) => {
                state.writes.push("kind export example".into());
                Ok(if state.fail_export { failed() } else { ok("") })
            }
            (Program::Kubectl, ["config", "view", ..]) => match state.bad_kubeconfig {
                Some(true) => Ok(failed()),
                Some(false) => Ok(ok("corrupt kubeconfig")),
                None => json_result(&Self::kubeconfig(&state, false)),
            },
            (Program::Kubectl, ["--context", context, command @ ..]) => {
                let path = request
                    .kubeconfig
                    .ok_or_else(|| unavailable("no frozen kubeconfig"))?;
                let bytes = fs::read(path).map_err(|error| unavailable(error.to_string()))?;
                let config: Value = serde_json::from_slice(&bytes)
                    .map_err(|error| unavailable(error.to_string()))?;
                if config.get("current-context").and_then(Value::as_str) != Some(context)
                    || config
                        .pointer("/clusters/0/cluster/server")
                        .and_then(Value::as_str)
                        != Some("https://127.0.0.1:54321")
                    || config.pointer("/clusters/1").is_some()
                {
                    return Err(unavailable("unexpected frozen target"));
                }
                let user = config
                    .pointer("/users/0/name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| unavailable("missing user"))?;
                state.users.push(user.to_owned());
                kube(&mut state, command, request.input)
            }
            _ => Err(unavailable(format!("unexpected fixture call: {args:?}"))),
        }
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "the fixture enumerates the exact Kubernetes argv surface"
)]
fn kube(state: &mut State, args: &[&str], input: &[u8]) -> Result<CommandResult, Error> {
    if let ["get", resource, .., "-o", "json"] = args
        && let Some(list) = state.lists.get(*resource)
    {
        return if list.is_null() {
            Ok(failed())
        } else {
            json_result(list)
        };
    }
    if let (["apply", "-f", ..], Some(text)) = (args, &state.apply_error) {
        return Ok(CommandResult {
            stderr: text.clone().into_bytes(),
            ..failed()
        });
    }
    match args {
        ["get", "--raw=/apis/admissionregistration.k8s.io"] => json_result(&json!({
            "name":"admissionregistration.k8s.io","versions":[{"version":"v1"}]
        })),
        ["get", "--raw=/apis/admissionregistration.k8s.io/v1"] => json_result(&json!({
            "groupVersion":"admissionregistration.k8s.io/v1",
            "resources":[{"name":"mutatingwebhookconfigurations"},{"name":"validatingwebhookconfigurations"},
                {"name":"validatingadmissionpolicies"}]
        })),
        ["get", path] if path.starts_with("--raw=/apis/admissionregistration.k8s.io/v1/") => {
            let items = match state.admission_fault {
                Some(AdmissionFault::ActiveWebhook(webhook))
                    if path.ends_with("webhookconfigurations") =>
                {
                    let webhook: Value = serde_json::from_str(webhook)
                        .map_err(|error| unavailable(error.to_string()))?;
                    json!([{"metadata":{"name":"installed"},"webhooks":[webhook]}])
                }
                Some(AdmissionFault::ActivePolicy) if path.ends_with("policies") => {
                    json!([{"metadata":{"name":"installed"}}])
                }
                _ => json!([]),
            };
            json_result(&json!({"metadata":{},"items":items}))
        }
        ["apply", "--dry-run=server", "-f", "-", "-o", "json"] => {
            let mut documents = yaml_serde::Deserializer::from_slice(input)
                .map(Value::deserialize)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| unavailable(error.to_string()))?;
            if documents.len() > 1 {
                return json_result(&json!({"kind":"List","items":documents}));
            }
            let mut resource = documents
                .pop()
                .ok_or_else(|| unavailable("no fixture manifest"))?;
            match state.admission_fault {
                Some(AdmissionFault::IncompleteApply) => {
                    return json_result(&json!({"kind":"List","items":[]}));
                }
                Some(AdmissionFault::RetainedSidecar | AdmissionFault::CachedSidecar) => {
                    let containers = resource
                        .pointer_mut("/spec/template/spec/containers")
                        .and_then(Value::as_array_mut)
                        .ok_or_else(|| unavailable("no fixture containers"))?;
                    let policy =
                        if matches!(state.admission_fault, Some(AdmissionFault::RetainedSidecar)) {
                            "Always"
                        } else {
                            "Never"
                        };
                    containers.push(json!({
                        "name":"live-sidecar",
                        "image":"registry.local/live-sidecar:v1",
                        "imagePullPolicy":policy,
                    }));
                }
                _ => {}
            }
            json_result(&resource)
        }
        ["create", "--dry-run=server", "-f", "-", "-o", "json"] => {
            let mut pod: Value =
                serde_json::from_slice(input).map_err(|error| unavailable(error.to_string()))?;
            pod.get_mut("metadata")
                .and_then(Value::as_object_mut)
                .ok_or_else(|| unavailable("no fixture Pod metadata"))?
                .insert("name".into(), json!("ix-offline-preflight-fake"));
            if matches!(state.admission_fault, Some(AdmissionFault::PodPullPolicy)) {
                let policy = pod
                    .pointer_mut("/spec/containers/0/imagePullPolicy")
                    .ok_or_else(|| unavailable("no fixture Pod pull policy"))?;
                *policy = json!("Always");
            }
            json_result(&pod)
        }
        ["apply", "--dry-run=server", "-f", "-"]
            if state
                .webhook_down
                .is_some_and(|text| String::from_utf8_lossy(input).contains(text)) =>
        {
            Ok(failed())
        }
        ["get", "job" | "clusterissuer", ..]
        | ["rollout", ..]
        | ["get", "certificate", "ix-ca", ..]
        | ["apply", "--dry-run=server", ..] => Ok(ok("")),
        ["get", "nodes", "-o", "json"] => json_result(&json!({"items":[{
            "metadata":{"name":CONTROL,"creationTimestamp":"2026-01-01T00:00:00Z"},
            "spec":{"taints":[{"effect":"NoSchedule"}]},
            "status":{"conditions":[{"type":"Ready","status":"True"}],
                "addresses":[{"type":"InternalIP","address":"172.20.0.2"}]}
        }]})),
        ["get", "pods", "-A", ..] => {
            if state.fail_pods {
                return Ok(failed());
            }
            json_result(&json!({"items":[
                {"metadata":{"name":"running","namespace":"apps"},"status":{"phase":"Running",
                "conditions":[{"type":"Ready","status":"True"}]}},
                {"metadata":{"name":"done","namespace":"apps"},"status":{"phase":"Succeeded"}},
                {"metadata":{"name":"waiting","namespace":"apps"},"status":{"phase":"Pending",
                "containerStatuses":[{"restartCount":2},{"restartCount":3}]}}
            ]}))
        }
        ["get", "certificate", name @ (WILDCARD | INGRESS), ..] => {
            match state.leaf_fault {
                Some((leaf, LeafFault::CertificateRefused)) if leaf == *name => {
                    return Ok(failed());
                }
                Some((leaf, LeafFault::CertificateMalformed)) if leaf == *name => {
                    return Ok(ok(r#"{"metadata":{"generation":2}}"#));
                }
                _ => {}
            }
            let Some(sans) = state.leaves.get(*name) else {
                return Ok(ok(""));
            };
            let secret = if *name == WILDCARD {
                "ix-dev-wildcard-tls"
            } else {
                INGRESS
            };
            json_result(&json!({
                "metadata":{"generation":2},
                "spec":{"secretName":secret,"dnsNames":sans,"issuerRef":{"name":"ix-local-issuer","kind":"ClusterIssuer","group":"cert-manager.io"}},
                "status":{"conditions":[{"type":"Ready","status":"True","observedGeneration":2}]}
            }))
        }
        ["get", "secret", name, ..] => {
            let key = if *name == "ix-dev-wildcard-tls" {
                WILDCARD
            } else {
                INGRESS
            };
            match state.leaf_fault {
                Some((leaf, LeafFault::SecretRefused)) if leaf == key => return Ok(failed()),
                Some((leaf, LeafFault::SecretNotBase64)) if leaf == key => {
                    return Ok(ok("not base64"));
                }
                Some((leaf, LeafFault::SecretNotCertificate)) if leaf == key => {
                    return Ok(ok(STANDARD.encode("not a certificate")));
                }
                _ => {}
            }
            let Some(current) = state.issued.get(key) else {
                return Ok(ok(""));
            };
            let cert = if *current {
                include_bytes!("fixtures/dev-and-luna.pem").as_slice()
            } else {
                include_bytes!("fixtures/dev.pem").as_slice()
            };
            Ok(ok(STANDARD.encode(cert)))
        }
        [
            "get",
            "deployment" | "configmap",
            "ingress-nginx-controller",
            ..,
        ] => json_result(&json!({
            "metadata":{"labels":{"app.kubernetes.io/name":"ingress-nginx"}},
            "spec":{"template":{"spec":{"containers":[{"args":["/nginx-ingress-controller"]}]}}},
            "data":{"ssl-redirect":"false","hsts":"false"}
        })),
        ["apply", "-f", "-"] => {
            if let Ok(value) = serde_json::from_slice::<Value>(input) {
                let name = value
                    .pointer("/metadata/name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| unavailable("missing leaf name"))?;
                let values = value
                    .pointer("/spec/dnsNames")
                    .and_then(Value::as_array)
                    .ok_or_else(|| unavailable("missing leaf SANs"))?;
                let sans = values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                state.leaves.insert(name.to_owned(), sans);
                if !state.withhold_issuance {
                    state.issued.insert(name.to_owned(), true);
                }
                state.writes.push(format!("apply {name}"));
                if state.cancel_after_leaf {
                    state.cancelled = true;
                    return Err(Error::new(
                        ErrorCode::Interrupted,
                        "Fixture interrupted after a leaf apply.",
                    ));
                }
            } else {
                let label = if input.starts_with(b"apiVersion: cert-manager") {
                    "apply issuers"
                } else {
                    state.access = input.to_vec();
                    "apply access"
                };
                state.writes.push(label.into());
            }
            Ok(ok(""))
        }
        ["apply" | "patch", ..] => {
            state.writes.push(args.join(" "));
            Ok(ok(""))
        }
        _ => Err(unavailable(format!(
            "unexpected kubectl fixture call: {args:?}"
        ))),
    }
}

#[test]
#[trace(
    "FR-065-AC-1",
    "FR-065-AC-2",
    "FR-071-AC-1",
    "FR-071-AC-2",
    "FR-071-AC-3"
)]
fn status_uses_the_verified_target_and_preserves_scoped_authority()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(Target::try_new(None)?.name(), "platform");
    for value in ["", "--name", "a/b", "Bad", "has spaces"] {
        assert_eq!(
            Target::try_new(Some(OsStr::new(value)))
                .err()
                .map(|error| error.code()),
            Some(ErrorCode::Invalid)
        );
    }
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    let cluster = fixture.cluster(tmp.path())?;
    let status = cluster.status()?;
    assert_eq!(status.state, ClusterState::Degraded);
    let Observed::Read { value: nodes } = &status.nodes else {
        return Err("the nodes were not read".into());
    };
    assert_eq!(
        nodes
            .iter()
            .map(|node| node.name.as_str())
            .collect::<Vec<_>>(),
        [CONTROL]
    );
    let Observed::Read { value: pods } = &status.unhealthy_pods else {
        return Err("the pods were not read".into());
    };
    assert_eq!(
        pods.iter()
            .map(|pod| (pod.name.as_str(), pod.phase, pod.restarts))
            .collect::<Vec<_>>(),
        [("waiting", PodPhase::Pending, 5)]
    );
    fixture.state.borrow_mut().use_scoped = true;
    cluster.status()?;
    assert_eq!(
        fixture.state.borrow().users,
        [
            "fixture-admin",
            "fixture-admin",
            "fixture-scoped",
            "fixture-scoped"
        ]
    );
    let unread = |code| ClusterReason::ApiUnreadable { code };
    fixture.state.borrow_mut().fail_pods = true;
    let status = cluster.status()?;
    assert_eq!(status.state, ClusterState::Unknown);
    assert!(status.reasons.contains(&unread(ErrorCode::Provider)));
    fixture.state.borrow_mut().forged = true;
    let status = cluster.status()?;
    assert_eq!(status.state, ClusterState::Unknown);
    assert!(status.reasons.contains(&unread(ErrorCode::Target)));
    assert_eq!(fixture.writes(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-065-AC-3", "FR-068-AC-2", "FR-068-AC-3", "FR-068-AC-5")]
fn power_retries_only_remaining_members_and_rejects_unowned_nodes()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    let cluster = fixture.cluster(tmp.path())?;
    fixture.state.borrow_mut().refused_node = Some(CONTROL);
    let partial = cluster.power(Power::Stop, None)?;
    assert_eq!(
        partial
            .nodes
            .iter()
            .map(|node| (node.node.as_str(), node.outcome))
            .collect::<Vec<_>>(),
        [
            (CONTROL, MemberOutcome::Failed),
            (WORKER, MemberOutcome::Stopped)
        ]
    );
    fixture.state.borrow_mut().refused_node = None;
    let retried = cluster.power(Power::Stop, None)?;
    assert!(
        retried
            .nodes
            .iter()
            .all(|node| node.outcome == MemberOutcome::Stopped)
    );
    cluster.power(Power::Stop, None)?;
    assert_eq!(
        fixture.writes(),
        [
            format!("stop {CONTROL}"),
            format!("stop {WORKER}"),
            format!("stop {CONTROL}")
        ]
    );
    let mut hook = WarningHook;
    let started = cluster.power(Power::Start, Some(&mut hook))?;
    assert_eq!(started.api_ready, Some(true));
    assert_eq!(
        started.tunnel_warning.as_deref(),
        Some("synthetic tunnel failure")
    );
    fixture.state.borrow_mut().owned = false;
    let writes = fixture.writes();
    assert_eq!(
        cluster
            .power(Power::Stop, None)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::Target)
    );
    assert_eq!(fixture.writes(), writes);
    Ok(())
}

struct WarningHook;

impl TunnelHook for WarningHook {
    fn reconcile(&mut self, identity: &ClusterIdentity, context: &Context) -> Result<(), Error> {
        assert_eq!(identity.name(), TARGET);
        assert_eq!(context.name(), "kind-example");
        Err(unavailable("synthetic tunnel failure"))
    }
}

struct ContendingHook<'a>(&'a Cluster<'a, Fixture>);

impl TunnelHook for ContendingHook<'_> {
    fn reconcile(&mut self, _identity: &ClusterIdentity, _context: &Context) -> Result<(), Error> {
        let attempted = self.0.power(Power::Stop, None);
        assert_eq!(
            attempted.err().map(|error| error.code()),
            Some(ErrorCode::Busy)
        );
        Ok(())
    }
}

#[test]
#[trace("FR-065-AC-4")]
fn one_cluster_mutation_lease_spans_nested_provider_effects()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    let first = fixture.cluster(tmp.path())?;
    let competing = fixture.cluster(tmp.path())?;
    let mut hook = ContendingHook(&competing);
    first.power(Power::Start, Some(&mut hook))?;
    assert_eq!(fixture.writes(), [] as [String; 0]);
    competing.power(Power::Stop, None)?;
    assert_eq!(fixture.writes().len(), 2);
    Ok(())
}

#[test]
#[trace("FR-109-AC-1", "FR-109-AC-2")]
fn deployment_guard_shares_lifecycle_exclusion_and_refuses_replaced_members()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    let cluster = fixture.cluster(tmp.path())?;
    let bound = cluster.deployment_context()?;
    let competing = fixture.cluster(tmp.path())?;
    let guard = cluster.guard_deployment(&bound)?;
    assert_eq!(guard.context().name(), bound.context().name());
    assert_eq!(
        competing
            .power(Power::Stop, None)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::Busy)
    );
    drop(guard);
    fixture
        .state
        .borrow_mut()
        .ids
        .insert(CONTROL, "c".repeat(64));
    assert_eq!(
        cluster
            .guard_deployment(&bound)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::Target)
    );
    assert_eq!(fixture.writes(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-065-AC-4", "FR-068-AC-6")]
fn interrupted_power_leaves_completed_work_for_the_next_observation()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    fixture.add_worker();
    let cluster = fixture.cluster(tmp.path())?;
    cluster.power(Power::Stop, None)?;
    {
        let mut state = fixture.state.borrow_mut();
        state.writes.clear();
        state.cancel_on_start = Some(WORKER);
    }
    let failure = cluster
        .power(Power::Start, None)
        .err()
        .ok_or_else(|| unavailable("power start should have been interrupted"))?;
    let (report, error) = failure.into_parts();
    assert_eq!(error.code(), ErrorCode::Interrupted);
    assert_eq!(
        outcomes(&report),
        [
            MemberOutcome::Running,
            MemberOutcome::Unknown,
            MemberOutcome::Skipped
        ]
    );
    assert_eq!(
        fixture.writes(),
        [format!("start {CONTROL}"), format!("start {WORKER}")]
    );
    {
        let mut state = fixture.state.borrow_mut();
        state.cancelled = false;
        state.cancel_on_start = None;
    }
    let result = cluster.power(Power::Start, None)?;
    assert!(
        result
            .nodes
            .iter()
            .all(|node| node.outcome == MemberOutcome::Running)
    );
    assert_eq!(
        fixture.writes(),
        [
            format!("start {CONTROL}"),
            format!("start {WORKER}"),
            format!("start {LAST_WORKER}")
        ]
    );
    Ok(())
}

fn outcomes(report: &ix_cluster::PowerReport) -> Vec<MemberOutcome> {
    report.nodes.iter().map(|node| node.outcome).collect()
}

#[test]
#[trace("FR-068-AC-3")]
fn power_continues_after_unavailable_post_transition_observation()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    fixture.add_worker();
    fixture.state.borrow_mut().fault_after_effect = Some((WORKER, InspectionFault::Unavailable));
    let cluster = fixture.cluster(tmp.path())?;
    let report = cluster.power(Power::Stop, None)?;
    assert_eq!(
        outcomes(&report),
        [
            MemberOutcome::Stopped,
            MemberOutcome::Unknown,
            MemberOutcome::Stopped
        ]
    );
    let writes = fixture.writes();
    assert_eq!(
        writes,
        [
            format!("stop {CONTROL}"),
            format!("stop {WORKER}"),
            format!("stop {LAST_WORKER}")
        ]
    );
    let retry = cluster.power(Power::Stop, None)?;
    assert_eq!(outcomes(&retry), [MemberOutcome::Stopped; 3]);
    assert_eq!(fixture.writes(), writes);
    Ok(())
}

#[test]
#[trace("FR-065-AC-3", "FR-068-AC-3")]
fn power_halts_on_replaced_or_invalid_membership_without_losing_rows()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    for fault in [InspectionFault::Malformed, InspectionFault::Replaced] {
        let fixture = Fixture::new();
        fixture.add_worker();
        fixture.state.borrow_mut().fault_after_effect = Some((WORKER, fault));
        let cluster = fixture.cluster(tmp.path())?;
        let failure = cluster
            .power(Power::Stop, None)
            .err()
            .ok_or_else(|| unavailable("invalid membership should halt power requests"))?;
        let (report, error) = failure.into_parts();
        assert_eq!(error.code(), ErrorCode::Target);
        assert_eq!(
            outcomes(&report),
            [
                MemberOutcome::Stopped,
                MemberOutcome::Unknown,
                MemberOutcome::Skipped
            ]
        );
        assert_eq!(
            fixture.writes(),
            [format!("stop {CONTROL}"), format!("stop {WORKER}")]
        );
    }
    Ok(())
}

#[test]
#[trace("FR-065-AC-2", "FR-068-AC-4")]
fn partial_start_preserves_reports_and_rejects_malformed_kubeconfig()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    for command_failed in [false, true] {
        let fixture = Fixture::new();
        {
            let mut state = fixture.state.borrow_mut();
            state.powers.insert(WORKER, false);
            state.refused_node = Some(WORKER);
            state.bad_kubeconfig = Some(command_failed);
        }
        let cluster = fixture.cluster(tmp.path())?;
        let failure = cluster
            .power(Power::Start, Some(&mut WarningHook))
            .err()
            .ok_or_else(|| unavailable("malformed target should fail start"))?;
        let (report, error) = failure.into_parts();
        assert_eq!(error.code(), ErrorCode::Target);
        assert_eq!(
            outcomes(&report),
            [MemberOutcome::Running, MemberOutcome::Failed]
        );
        assert_eq!(report.api_ready, None);
        assert_eq!(fixture.state.borrow().users, [] as [String; 0]);
    }
    Ok(())
}

#[test]
#[trace("FR-068-AC-4")]
fn partial_start_requires_target_evidence_and_verified_readiness()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    for (kind_kubeconfig, ready_reply, expected) in [
        (
            Some(KubeconfigFault::Refused),
            ReadyReply::Healthy,
            ErrorCode::Target,
        ),
        (
            Some(KubeconfigFault::TimedOut),
            ReadyReply::Healthy,
            ErrorCode::Target,
        ),
        (None, ReadyReply::Denied, ErrorCode::ApiDenied),
        (None, ReadyReply::Invalid, ErrorCode::Provider),
    ] {
        let fixture = Fixture::new();
        {
            let mut state = fixture.state.borrow_mut();
            state.kind_kubeconfig = kind_kubeconfig;
            state.ready_reply = ready_reply;
            state.powers.insert(WORKER, false);
            state.refused_node = Some(WORKER);
        }
        let cluster = fixture.cluster(tmp.path())?;
        let failure = cluster
            .power(Power::Start, Some(&mut WarningHook))
            .err()
            .ok_or_else(|| unavailable("unverified readiness must fail start"))?;
        let (report, error) = failure.into_parts();
        assert_eq!(error.code(), expected);
        assert_eq!(
            outcomes(&report),
            [MemberOutcome::Running, MemberOutcome::Failed]
        );
        assert_eq!(report.api_ready, None);
        assert_eq!(report.tunnel_warning, None);
        assert_eq!(
            fixture
                .state
                .borrow()
                .calls
                .iter()
                .filter(|call| call.contains("/readyz"))
                .count(),
            usize::from(kind_kubeconfig.is_none())
        );
    }
    Ok(())
}

#[test]
#[trace("FR-068-AC-4")]
fn readiness_retries_pending_transport_before_polling_the_bound_api()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    fixture.state.borrow_mut().connection_pending = true;
    let cluster = fixture.cluster(tmp.path())?;
    assert_eq!(cluster.power(Power::Start, None)?.api_ready, Some(true));
    let calls = &fixture.state.borrow().calls;
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.as_str() == "Probe verified endpoint")
            .count(),
        2
    );
    assert_eq!(
        calls.iter().filter(|call| call.contains("/readyz")).count(),
        1
    );
    Ok(())
}

#[test]
#[trace("FR-068-AC-4")]
fn readiness_retries_authenticated_startup_without_falling_back()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    for reply in [ReadyReply::Starting, ReadyReply::ForbiddenAtFirst] {
        let fixture = Fixture::new();
        {
            let mut state = fixture.state.borrow_mut();
            state.use_scoped = true;
            state.ready_reply = reply;
        }
        let cluster = fixture.cluster(tmp.path())?;
        assert_eq!(cluster.power(Power::Start, None)?.api_ready, Some(true));
        assert_eq!(
            fixture
                .state
                .borrow()
                .calls
                .iter()
                .filter(|call| call.contains("/readyz"))
                .count(),
            2
        );
    }
    Ok(())
}

#[test]
#[trace("FR-068-AC-4")]
fn a_denial_throughout_the_deadline_fails_with_the_observed_nodes()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    fixture.state.borrow_mut().ready_reply = ReadyReply::Forbidden;
    let cluster = fixture.cluster(tmp.path())?;
    let failure = cluster
        .power(Power::Start, Some(&mut WarningHook))
        .err()
        .ok_or_else(|| unavailable("a lasting denial must fail start"))?;
    let (report, error) = failure.into_parts();
    assert_eq!(error.code(), ErrorCode::ApiDenied);
    assert_eq!(outcomes(&report), [MemberOutcome::Running; 2]);
    assert_eq!(report.api_ready, None);
    assert_eq!(report.tunnel_warning, None);
    assert_eq!(fixture.paused.get(), Duration::from_secs(60));
    Ok(())
}

#[test]
#[trace("FR-069-AC-5")]
fn teardown_interrupted_during_inventory_never_starts_a_prompt_or_delete()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    fixture.state.borrow_mut().cancel_discovery = true;
    let cluster = fixture.cluster(tmp.path())?;
    let result = cluster.down(false, |_| Err(unavailable("prompt must not run")));
    assert_eq!(
        result.err().map(|error| error.code()),
        Some(ErrorCode::Interrupted)
    );
    assert_eq!(fixture.writes(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-053-AC-4", "FR-069-AC-1", "FR-069-AC-2", "FR-069-AC-3")]
fn teardown_refuses_changed_or_unavailable_evidence_before_delete()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    let cluster = fixture.cluster(tmp.path())?;
    assert_eq!(
        cluster.down(false, |_| Ok(PromptReply::Cancelled))?,
        DownReport::Cancelled
    );
    let dismissed_name = cluster.down(false, |question| {
        Ok(match question {
            Question::Delete(_) => PromptReply::Confirmed,
            Question::Name(_) => PromptReply::Cancelled,
        })
    })?;
    assert_eq!(dismissed_name, DownReport::Cancelled);
    let mismatch = cluster.down(false, |question| {
        Ok(match question {
            Question::Delete(name) => {
                assert_eq!(name, TARGET);
                PromptReply::Confirmed
            }
            Question::Name(name) => PromptReply::Text(name.to_uppercase()),
        })
    });
    assert_eq!(
        mismatch.err().map(|error| error.code()),
        Some(ErrorCode::Mismatch)
    );
    let replaced = cluster.down(false, |question| {
        Ok(match question {
            Question::Delete(_) => PromptReply::Confirmed,
            Question::Name(name) => {
                fixture
                    .state
                    .borrow_mut()
                    .ids
                    .insert(CONTROL, "c".repeat(64));
                PromptReply::Text(name.to_owned())
            }
        })
    });
    assert_eq!(
        replaced.err().map(|error| error.code()),
        Some(ErrorCode::Target)
    );
    fixture.state.borrow_mut().fail_list = true;
    assert_eq!(
        cluster
            .down(true, |_| Err(unavailable("should not prompt")))
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::Provider)
    );
    assert_eq!(fixture.writes(), [] as [String; 0]);
    fixture.state.borrow_mut().fail_list = false;
    fixture.state.borrow_mut().malformed_list = true;
    assert_eq!(
        cluster
            .down(true, |_| Err(unavailable("should not prompt")))
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::Target)
    );
    assert_eq!(fixture.writes(), [] as [String; 0]);
    fixture.state.borrow_mut().malformed_list = false;
    assert_eq!(
        cluster.down(true, |_| Err(unavailable("should not prompt")))?,
        DownReport::Deleted
    );
    assert_eq!(
        cluster.down(true, |_| Err(unavailable("should not prompt")))?,
        DownReport::Absent
    );
    assert_eq!(fixture.writes(), ["kind delete example"]);
    Ok(())
}

#[test]
#[trace("FR-070-AC-1", "FR-070-AC-2", "FR-070-AC-3", "FR-070-AC-4")]
fn certificate_retry_observes_both_actual_leaf_certs() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    let cluster = fixture.cluster(tmp.path())?;
    let hosts = ["dev.ix".to_owned(), "luna.ix".to_owned()];
    let requested = BTreeSet::from(["*.dev.ix".into(), "*.luna.ix".into()]);
    {
        let mut state = fixture.state.borrow_mut();
        state.leaves.insert(WILDCARD.to_owned(), requested.clone());
        state.leaves.insert(INGRESS.to_owned(), requested);
        state.issued.insert(WILDCARD.to_owned(), true);
        state.issued.insert(INGRESS.to_owned(), false);
        state.cancel_after_leaf = true;
    }
    let partial = cluster.refresh(RefreshMode::IfNeeded, &hosts, TIMEOUT);
    assert_eq!(
        partial.err().map(|error| error.code()),
        Some(ErrorCode::Interrupted)
    );
    assert_eq!(fixture.writes(), ["apply ix-dev-wildcard-cert"]);
    {
        let mut state = fixture.state.borrow_mut();
        state.cancelled = false;
        state.cancel_after_leaf = false;
        state.writes.clear();
    }
    let retry = cluster.refresh(RefreshMode::IfNeeded, &hosts, TIMEOUT)?;
    assert!(retry.applied);
    assert!(retry.ingress_sans.contains("*.luna.ix"));
    assert_eq!(
        fixture.writes(),
        ["apply ix-dev-wildcard-cert", "apply ix-tls"]
    );
    let steady = cluster.refresh(RefreshMode::IfNeeded, &hosts, TIMEOUT)?;
    assert!(!steady.applied);
    assert!(steady.ingress_sans.contains("*.extra.ix"));
    assert_eq!(
        fixture.writes(),
        ["apply ix-dev-wildcard-cert", "apply ix-tls"]
    );
    Ok(())
}

#[test]
#[trace("FR-120-AC-3")]
fn a_deployment_refresh_warns_where_the_explicit_route_fails()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    let cluster = fixture.cluster(tmp.path())?;
    let hosts = ["dev.ix".to_owned(), "luna.ix".to_owned()];
    let requested = BTreeSet::from(["*.dev.ix".into(), "*.luna.ix".into()]);
    {
        let mut state = fixture.state.borrow_mut();
        for leaf in [WILDCARD, INGRESS] {
            state.leaves.insert(leaf.to_owned(), requested.clone());
            state.issued.insert(leaf.to_owned(), false);
        }
    }
    assert!(cluster.refresh_for_deployment(&hosts, TIMEOUT)?.is_none());
    let applied = ["apply ix-dev-wildcard-cert", "apply ix-tls"];
    assert_eq!(fixture.writes(), applied);
    assert!(cluster.refresh_for_deployment(&hosts, TIMEOUT)?.is_none());
    assert_eq!(fixture.writes(), applied);

    fixture.state.borrow_mut().leaf_fault = Some((INGRESS, LeafFault::SecretRefused));
    let warning = cluster.refresh_for_deployment(&hosts, TIMEOUT)?;
    assert_eq!(warning.map(|error| error.code()), Some(ErrorCode::Provider));
    let explicit = cluster.refresh(RefreshMode::IfNeeded, &hosts, TIMEOUT);
    assert_eq!(
        explicit.err().map(|error| error.code()),
        Some(ErrorCode::Provider)
    );
    fixture.state.borrow_mut().leaf_fault = None;
    fixture.state.borrow_mut().cancelled = true;
    assert_eq!(
        cluster
            .refresh_for_deployment(&hosts, TIMEOUT)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::Interrupted)
    );
    Ok(())
}

#[test]
#[trace("FR-070-AC-3")]
fn unreadable_leaf_evidence_fails_refresh_without_writes() -> Result<(), Box<dyn std::error::Error>>
{
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    let cluster = fixture.cluster(tmp.path())?;
    let hosts = ["dev.ix".to_owned(), "luna.ix".to_owned()];
    {
        let mut state = fixture.state.borrow_mut();
        for leaf in [WILDCARD, INGRESS] {
            let covered = BTreeSet::from(["*.dev.ix".into(), "*.luna.ix".into()]);
            state.leaves.insert(leaf.to_owned(), covered);
            state.issued.insert(leaf.to_owned(), true);
        }
    }
    for leaf in [WILDCARD, INGRESS] {
        for fault in [
            LeafFault::CertificateRefused,
            LeafFault::CertificateMalformed,
            LeafFault::SecretRefused,
            LeafFault::SecretNotBase64,
            LeafFault::SecretNotCertificate,
        ] {
            fixture.state.borrow_mut().leaf_fault = Some((leaf, fault));
            for mode in [RefreshMode::IfNeeded, RefreshMode::Apply] {
                assert_eq!(
                    cluster
                        .refresh(mode, &hosts, TIMEOUT)
                        .err()
                        .map(|error| error.code()),
                    Some(ErrorCode::Provider),
                    "{leaf} {fault:?} {mode:?}"
                );
            }
        }
    }
    assert_eq!(fixture.writes(), [] as [String; 0]);
    fixture.state.borrow_mut().leaf_fault = None;
    assert!(
        !cluster
            .refresh(RefreshMode::IfNeeded, &hosts, TIMEOUT)?
            .applied
    );
    Ok(())
}

/// Opaque handle returned for the Nth credential request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Reference(usize);

struct Broker {
    refusal: Option<ErrorCode>,
    forced: Vec<bool>,
}

impl Broker {
    fn available() -> Self {
        Self {
            refusal: None,
            forced: Vec::new(),
        }
    }

    fn refusing(code: ErrorCode) -> Self {
        Self {
            refusal: Some(code),
            forced: Vec::new(),
        }
    }
}

impl CredentialBroker for Broker {
    type Credential = Reference;

    fn resolve(&mut self, reconfigure: bool) -> Result<Self::Credential, Error> {
        self.forced.push(reconfigure);
        match self.refusal {
            None => Ok(Reference(self.forced.len())),
            Some(code) => Err(Error::new(code, "fixture credential write refused")),
        }
    }
}

/// Recording deployment and identity provider that can refuse one named stage.
#[derive(Default)]
struct Services {
    calls: Vec<&'static str>,
    credentials: Vec<Option<Reference>>,
    refused: Option<&'static str>,
    /// Cluster instance of each deployment guard that init lent.
    guarded: Vec<String>,
}

impl Services {
    fn refusing(stage: &'static str) -> Self {
        Self {
            refused: Some(stage),
            ..Self::default()
        }
    }

    fn call(&mut self, stage: &'static str) -> Result<(), Error> {
        self.calls.push(stage);
        if self.refused == Some(stage) {
            Err(Error::new(
                ErrorCode::Failed,
                format!("fixture {stage} needs explicit recovery"),
            ))
        } else {
            Ok(())
        }
    }
}

impl BootstrapServices<Broker> for Services {
    type Plan = ();

    fn preflight(
        &mut self,
        target: &Target,
        request: &BootstrapRequest,
        credential: Option<Reference>,
    ) -> Result<(), Error> {
        assert_eq!(target.name(), TARGET);
        assert!(request.offline || credential.is_some());
        self.credentials.push(credential);
        self.call("preflight")
    }

    fn deploy_defaults(
        &mut self,
        (): &Self::Plan,
        guard: &DeploymentGuard<'_>,
    ) -> Result<(), Error> {
        self.guarded.push(guard.deployment().identity().to_string());
        self.call("deploy")
    }

    fn deploy_identity(
        &mut self,
        (): &Self::Plan,
        guard: &DeploymentGuard<'_>,
    ) -> Result<(), Error> {
        self.guarded.push(guard.deployment().identity().to_string());
        self.call("identity")
    }

    fn seed_admin(&mut self, (): &Self::Plan, _context: &Context) -> Result<(), Error> {
        self.call("seed")
    }
}

fn bootstrap_config(root: &Path) -> Result<BootstrapConfig, Error> {
    Ok(BootstrapConfig {
        data_root: Some(root.join("own")),
        mounts: vec![Mount::try_new(root.join("mounted"), true)?],
        hosts: vec!["dev.ix".into()],
        ports: ix_cluster::HostPorts::default(),
        cert_manager: ManifestSource::cert_manager("v1.14.5")?,
        ingress: ManifestSource::ingress_nginx("v1.15.1")?,
        cert_manager_timeout: TIMEOUT,
        ingress_timeout: TIMEOUT,
        certificate_timeout: TIMEOUT,
    })
}

#[test]
#[trace(
    "FR-053-AC-1",
    "FR-066-AC-1",
    "FR-066-AC-2",
    "FR-066-AC-3",
    "FR-067-AC-3"
)]
fn init_resumes_existing_nodes_after_post_create_failure() -> Result<(), Box<dyn std::error::Error>>
{
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    fixture.state.borrow_mut().present = false;
    fixture.state.borrow_mut().fail_export = true;
    let cluster = fixture.cluster(tmp.path())?;
    let config = bootstrap_config(tmp.path())?;
    let request = BootstrapRequest {
        skip_auth: true,
        reconfigure_credentials: true,
        ..BootstrapRequest::default()
    };
    let mut broker = Broker::available();
    let mut services = Services::default();
    let mut events = Vec::new();
    let id = fixture.state.borrow().ids.clone();
    let first = cluster.init(
        &request,
        &config,
        BootstrapCapabilities {
            credentials: &mut broker,
            services: &mut services,
        },
        |event| events.push((event.phase, event.result)),
    );
    assert_eq!(
        first.err().map(|error| error.code()),
        Some(ErrorCode::Provider)
    );
    assert!(events.contains(&(Phase::Kind, PhaseResult::Failed)));
    assert!(events.contains(&(Phase::Administrator, PhaseResult::Skipped)));
    assert_eq!(
        fixture.writes(),
        ["kind create example", "kind export example"]
    );
    assert!(tmp.path().join("mounted").is_dir());
    fixture.state.borrow_mut().fail_export = false;
    fixture.state.borrow_mut().powers.insert(WORKER, false);
    let second = cluster.init(
        &request,
        &config,
        BootstrapCapabilities {
            credentials: &mut broker,
            services: &mut services,
        },
        |_| {},
    )?;
    assert!(!second.scoped_handoff);
    assert_eq!(
        second.node_ip.map(|ip| ip.to_string()).as_deref(),
        Some("172.20.0.2")
    );
    assert_eq!(fixture.state.borrow().ids, id);
    assert_eq!(
        fixture
            .writes()
            .iter()
            .filter(|call| call.as_str() == "kind create example")
            .count(),
        1
    );
    assert!(fixture.writes().contains(&format!("start {WORKER}")));
    assert_eq!(services.calls, ["preflight", "preflight", "deploy"]);
    assert_eq!(broker.forced, [true, true]);
    let before = fixture.writes();
    let mut mismatched = config;
    mismatched.mounts = vec![Mount::try_new(tmp.path().join("different-mount"), false)?];
    let result = cluster.init(
        &request,
        &mismatched,
        BootstrapCapabilities {
            credentials: &mut broker,
            services: &mut services,
        },
        |_| {},
    );
    assert_eq!(
        result.err().map(|error| error.code()),
        Some(ErrorCode::Target)
    );
    assert_eq!(fixture.writes(), before);
    Ok(())
}

#[test]
#[trace("FR-066-AC-6", "FR-067-AC-2")]
fn init_refusal_leaves_cluster_and_mounts_untouched() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    fixture.state.borrow_mut().present = false;
    let cluster = fixture.cluster(tmp.path())?;
    let config = bootstrap_config(tmp.path())?;
    let mut broker = Broker::refusing(ErrorCode::Unavailable);
    let mut services = Services::default();
    for offline in [true, false] {
        let request = BootstrapRequest {
            offline,
            reconfigure_credentials: true,
            ..BootstrapRequest::default()
        };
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
        assert_eq!(fixture.writes(), [] as [String; 0]);
        assert!(!tmp.path().join("mounted").exists() && !tmp.path().join("own").exists());
    }
    assert_eq!(broker.forced, [true]);
    Ok(())
}

#[test]
#[trace("FR-066-AC-6")]
fn offline_init_refuses_unsafe_or_unverified_effective_images_before_any_mutation()
-> Result<(), Box<dyn std::error::Error>> {
    let sidecar_image = "registry.local/live-sidecar:v1";
    for (missing, admission, diagnostic) in [
        (Some(MANAGER_IMAGE), None, MANAGER_IMAGE),
        (Some(INGRESS_IMAGE), None, INGRESS_IMAGE),
        (
            Some(sidecar_image),
            Some(AdmissionFault::CachedSidecar),
            sidecar_image,
        ),
        (
            None,
            Some(AdmissionFault::RetainedSidecar),
            "imagePullPolicy: Never",
        ),
        (
            None,
            Some(AdmissionFault::PodPullPolicy),
            "imagePullPolicy: Never",
        ),
        (
            None,
            Some(AdmissionFault::IncompleteApply),
            "effective infrastructure workloads",
        ),
        (
            None,
            Some(AdmissionFault::ActivePolicy),
            "active admission configuration",
        ),
    ] {
        assert_offline_refusal(Some("Never"), missing, admission, diagnostic)?;
    }
    for webhook in WORKLOAD_WEBHOOKS {
        assert_offline_refusal(
            Some("Never"),
            None,
            Some(AdmissionFault::ActiveWebhook(webhook)),
            "active admission configuration",
        )?;
    }
    Ok(())
}

/// Webhooks that could receive a workload or that leave the cluster.
const WORKLOAD_WEBHOOKS: [&str; 6] = [
    r#"{"clientConfig":{"service":{}},"rules":[{"apiGroups":[""],"resources":["pods"]}]}"#,
    r#"{"clientConfig":{"service":{}},"rules":[{"apiGroups":["*"],"resources":["ingresses"]}]}"#,
    r#"{"clientConfig":{"service":{}},"rules":[{"apiGroups":["networking.k8s.io"],"resources":["*"]}]}"#,
    r#"{"clientConfig":{"service":{}},"rules":[{"apiGroups":["cert-manager.io","apps"],"resources":["*/*"]}]}"#,
    r#"{"clientConfig":{"service":{}},"rules":[{"apiGroups":["cert-manager.io"],"resources":["*/*"]},{"apiGroups":["batch"],"resources":["jobs"]}]}"#,
    r#"{"clientConfig":{"url":"https://admission.example"},"rules":[{"apiGroups":["cert-manager.io"],"resources":["*/*"]}]}"#,
];

/// The webhooks of the pinned cert-manager and ingress-nginx releases.
const RELEASE_WEBHOOKS: [&str; 2] = [
    r#"{"clientConfig":{"service":{}},"rules":[{"apiGroups":["cert-manager.io","acme.cert-manager.io"],"resources":["*/*"]}]}"#,
    r#"{"clientConfig":{"service":{}},"rules":[{"apiGroups":["networking.k8s.io"],"resources":["ingresses"]}]}"#,
];

#[test]
#[trace("FR-066-AC-6")]
fn offline_init_applies_beside_webhooks_that_receive_no_workload()
-> Result<(), Box<dyn std::error::Error>> {
    // The same configuration is installed and part of the manifest.
    for webhook in RELEASE_WEBHOOKS {
        let documents = format!(
            "\n---\napiVersion: networking.k8s.io/v1\nkind: IngressClass\nmetadata:\n  name: nginx\n---\napiVersion: admissionregistration.k8s.io/v1\nkind: ValidatingWebhookConfiguration\nmetadata:\n  name: installed\nwebhooks: [{webhook}]\n"
        );
        let (fixture, result) =
            offline_init(&documents, Some(AdmissionFault::ActiveWebhook(webhook)))?;
        result?;
        let calls = &fixture.state.borrow().calls;
        assert!(calls.iter().any(|call| call.contains(" apply -f ")));
        assert!(!calls.iter().any(|call| call.contains("https://")));
    }
    Ok(())
}

#[test]
#[trace("FR-066-AC-6")]
fn offline_init_refuses_a_manifest_that_installs_a_workload_webhook()
-> Result<(), Box<dyn std::error::Error>> {
    for webhook in WORKLOAD_WEBHOOKS {
        for kind in [
            "MutatingWebhookConfiguration",
            "ValidatingWebhookConfiguration",
        ] {
            let documents = format!(
                "\n---\napiVersion: admissionregistration.k8s.io/v1\nkind: {kind}\nmetadata:\n  name: added\nwebhooks: [{webhook}]\n"
            );
            let (fixture, result) = offline_init(&documents, None)?;
            let failure = result.err().ok_or("a workload webhook was accepted")?;
            assert_eq!(failure.code(), ErrorCode::Unavailable);
            assert_eq!(fixture.writes(), [] as [String; 0]);
        }
    }
    Ok(())
}

/// Run one offline init whose ingress manifest also holds `documents`.
fn offline_init(
    documents: &str,
    admission: Option<AdmissionFault>,
) -> Result<(Fixture, Result<(), Error>), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let workload = |name: &str, image: &str| {
        format!(
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: {name}\nspec:\n  template:\n    spec:\n      containers:\n      - name: fixture\n        image: {image}\n        imagePullPolicy: Never\n"
        )
    };
    let manager = tmp.path().join("manager.yaml");
    let ingress = tmp.path().join("ingress.yaml");
    fs::write(&manager, workload("manager", MANAGER_IMAGE))?;
    fs::write(&ingress, workload("ingress", INGRESS_IMAGE) + documents)?;
    let mut config = bootstrap_config(tmp.path())?;
    config.mounts = Vec::new();
    config.cert_manager = ManifestSource::admitted_local(manager);
    config.ingress = ManifestSource::admitted_local(ingress);
    let request = BootstrapRequest {
        offline: true,
        skip_auth: true,
        ..BootstrapRequest::default()
    };
    let fixture = Fixture::new();
    fixture.state.borrow_mut().admission_fault = admission;
    let cluster = fixture.cluster(tmp.path())?;
    let mut broker = Broker::refusing(ErrorCode::Unavailable);
    let mut services = Services::default();
    let result = cluster
        .init(
            &request,
            &config,
            BootstrapCapabilities {
                credentials: &mut broker,
                services: &mut services,
            },
            |_| {},
        )
        .map(|_| ());
    drop(cluster);
    Ok((fixture, result))
}

#[test]
#[trace("FR-066-AC-6")]
fn offline_init_rejects_a_candidate_without_explicit_cache_only_policy()
-> Result<(), Box<dyn std::error::Error>> {
    for policy in [Some("IfNotPresent"), Some("Always"), None] {
        assert_offline_refusal(policy, None, None, "imagePullPolicy: Never")?;
    }
    Ok(())
}

#[test]
#[trace("FR-066-AC-8")]
fn a_release_image_must_be_cached_on_every_running_node() -> Result<(), Box<dyn std::error::Error>>
{
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    let cluster = fixture.cluster(tmp.path())?;
    let images = std::collections::BTreeSet::from([MANAGER_IMAGE.to_owned()]);
    cluster.require_cached_images(&images)?;
    fixture.state.borrow_mut().missing_cache = Some((WORKER, MANAGER_IMAGE));
    let refused = cluster.require_cached_images(&images).err();
    let refused = refused.ok_or_else(|| unavailable("a missing image was accepted"))?;
    assert!(refused.to_string().contains(MANAGER_IMAGE), "{refused}");
    fixture.state.borrow_mut().present = false;
    assert!(cluster.require_cached_images(&images).is_err());
    assert_eq!(fixture.writes(), [] as [String; 0]);
    Ok(())
}

const MANAGER_IMAGE: &str = "registry.local/manager:v1";
const INGRESS_IMAGE: &str = "registry.local/ingress:v1";

fn assert_offline_refusal(
    policy: Option<&str>,
    missing: Option<&'static str>,
    admission: Option<AdmissionFault>,
    diagnostic: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let manager = tmp.path().join("manager.yaml");
    let ingress = tmp.path().join("ingress.yaml");
    let manifest = |name, image, policy: Option<&str>| {
        let policy = policy.map_or_else(String::new, |policy| {
            format!("        imagePullPolicy: {policy}\n")
        });
        format!(
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: {name}\nspec:\n  template:\n    spec:\n      containers:\n      - name: fixture\n        image: {image}\n{policy}"
        )
    };
    fs::write(&manager, manifest("manager", MANAGER_IMAGE, Some("Never")))?;
    fs::write(&ingress, manifest("ingress", INGRESS_IMAGE, policy))?;
    let mut config = bootstrap_config(tmp.path())?;
    config.cert_manager = ManifestSource::admitted_local(manager);
    config.ingress = ManifestSource::admitted_local(ingress);
    let request = BootstrapRequest {
        offline: true,
        ..BootstrapRequest::default()
    };
    let fixture = Fixture::new();
    {
        let mut state = fixture.state.borrow_mut();
        state.missing_cache = missing.map(|image| (WORKER, image));
        state.admission_fault = admission;
    }
    let cluster = fixture.cluster(tmp.path())?;
    let mut broker = Broker::refusing(ErrorCode::Unavailable);
    let mut services = Services::default();
    let result = cluster.init(
        &request,
        &config,
        BootstrapCapabilities {
            credentials: &mut broker,
            services: &mut services,
        },
        |_| {},
    );
    let failure = result
        .err()
        .ok_or_else(|| unavailable("unsafe offline workload should refuse"))?;
    assert_eq!(failure.code(), ErrorCode::Unavailable);
    assert!(failure.to_string().contains(diagnostic), "{failure}");
    let calls = &fixture.state.borrow().calls;
    if let Some(image) = missing {
        let id = "b".repeat(64);
        assert!(calls.contains(&format!("Docker exec -- {id} crictl inspecti -- {image}")));
    } else {
        assert!(!calls.iter().any(|call| call.contains("crictl")));
    }
    assert!(
        !calls
            .iter()
            .any(|call| call.contains(" apply -f ") || call.contains("Kind export"))
    );
    if policy != Some("Never")
        || matches!(
            admission,
            Some(AdmissionFault::ActiveWebhook(_) | AdmissionFault::ActivePolicy)
        )
    {
        assert!(!calls.iter().any(|call| call.contains("--dry-run=server")));
    }
    assert!(!tmp.path().join("mounted").exists() && !tmp.path().join("own").exists());
    assert_eq!(fixture.writes(), [] as [String; 0]);
    assert_eq!(broker.forced, [] as [bool; 0]);
    assert_eq!(services.calls, [] as [&str; 0]);
    Ok(())
}

struct Entry {
    name: &'static str,
    tags: Vec<String>,
    app: bool,
}

impl CatalogEntry for Entry {
    fn name(&self) -> &str {
        self.name
    }
    fn tags(&self) -> &[String] {
        &self.tags
    }
    fn is_app(&self) -> bool {
        self.app
    }
}

#[test]
#[trace("FR-053-AC-2", "FR-067-AC-1", "FR-067-AC-3")]
fn default_selection_distinguishes_normal_auth_from_the_seed_stage() -> Result<(), Error> {
    let entries = [
        Entry {
            name: "auth",
            tags: vec!["ix-core".into()],
            app: true,
        },
        Entry {
            name: "frontend",
            tags: vec!["ix-core".into()],
            app: true,
        },
        Entry {
            name: "broken",
            tags: vec!["ix-core".into(), "exclude".into()],
            app: true,
        },
        Entry {
            name: "extra",
            tags: vec![],
            app: false,
        },
    ];
    let extras = |name: &str| entries.iter().find(|entry| entry.name == name);
    let mut request = BootstrapRequest {
        include_tag: Some("ix-core".into()),
        exclude_tag: Some("exclude".into()),
        extra_apps: vec!["frontend".into(), "extra".into()],
        ..BootstrapRequest::default()
    };
    assert_eq!(
        request
            .select_default_apps(&entries, extras)?
            .iter()
            .map(|app| app.name)
            .collect::<Vec<_>>(),
        ["frontend", "extra"]
    );
    request.skip_auth = true;
    assert_eq!(
        request
            .select_default_apps(&entries, extras)?
            .iter()
            .map(|app| app.name)
            .collect::<Vec<_>>(),
        ["auth", "frontend", "extra"]
    );
    request.extra_apps.push("absent".into());
    assert_eq!(
        request
            .select_default_apps(&entries, extras)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::Invalid)
    );
    Ok(())
}
