// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Init of an absent cluster with synthetic providers and production composition.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::error::Error as StdError;
use std::io::Cursor;
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ix_cluster::{
    ApiConnection, ApiReadiness, ApiReply, ApiRequest, CommandRequest, CommandResult, Environment,
    KubernetesApi, Program, ProtectedCommandResult,
};
use ix_deploy::synthetic::{Api, Host as Programs};
use ix_discovery::RegistryCredentialLookup;
use ix_secrets::{
    AgeStores, BackendMode, CredentialAddress, DeleteStatus, Presence, SecretsError, Session,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};
use tempfile::TempDir;
use zeroize::Zeroizing;

use super::super::HostMount;
use super::super::tests::{
    CONFIG, Fixture, Ran, Registry, Streams, Test, WORKLOAD, chart, locked, manifest, packaged,
    place, sha256,
};
use super::*;

const PASSWORD: &str = "synthetic-administrator-password";
const TOKEN: &str = "synthetic-registry-token";
const DEFAULT_CONFIG: &str = "/api/v1/namespaces/apps/configmaps/first";
const IDENTITY_CONFIG: &str = "/api/v1/namespaces/auth/configmaps/identity-config";
const IDENTITY_DEPLOYMENT: &str = "/apis/apps/v1/namespaces/auth/deployments/identity";
const SETTINGS: &str = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: identity-config\ndata:\n  IDENTITY_PUBLIC_BASE_URL: \"ORIGIN\"\n";
const IDENTITY_WORKLOAD: &str = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: identity\nspec:\n  selector:\n    matchLabels:\n      app: identity\n  template:\n    metadata:\n      labels:\n        app: identity\n    spec:\n      containers:\n        - name: fastapi\n          image: identity:1\n          envFrom:\n            - secretRef:\n                name: identity-secrets\n            - configMapRef:\n                name: identity-config\n";

/// Provider state that init changes.
#[derive(Default)]
struct Kind {
    /// Configuration of the created instance.
    config: Option<Value>,
    /// Subject names by certificate.
    leaves: BTreeMap<String, Value>,
    calls: Vec<String>,
    /// Published administrator Secrets.
    published: Vec<Value>,
    /// Part of the provider call that observes a cancellation.
    cancel_at: Option<&'static str>,
    admin_exists: bool,
    /// Whether the selected principal is the scoped operator.
    is_operator: bool,
}

/// Operator host without a cluster.
struct Machine {
    fixture: Fixture,
    kind: Mutex<Kind>,
}

fn reply(stdout: impl Into<Vec<u8>>) -> CommandResult {
    CommandResult {
        code: Some(0),
        stdout: stdout.into(),
        stderr: Vec::new(),
    }
}

impl Machine {
    /// Publish one default app and one identity service in the synthetic registry.
    fn new(template: &str, base: &str) -> Result<Self, Box<dyn StdError>> {
        let mut fixture = Fixture::new()?;
        let suite = packaged("suite", &[("first", template)])?;
        let settings = SETTINGS.replace("ORIGIN", base);
        let auth = packaged(
            "auth",
            &[("settings", &settings), ("identity", IDENTITY_WORKLOAD)],
        )?;
        let mut described: Value = serde_json::from_slice(&manifest(&auth))?;
        if let Some(annotations) = described.get_mut("annotations") {
            *annotations = json!({
                "org.agent-ix.deployable": "service", "org.agent-ix.namespace": "auth",
            });
        }
        let described = described.to_string().into_bytes();
        *locked(&fixture.registry.charts) = vec![
            chart("app/suite@1.0.0#apps", &sha256(&manifest(&suite)))?,
            chart("service/auth@1.0.0#auth", &sha256(&described))?,
        ];
        fixture.registry.archive = suite;
        fixture.registry.others = vec![(described, auth)];
        Ok(Self {
            fixture,
            kind: Mutex::default(),
        })
    }

    fn settings(&self, options: &[&str]) -> Result<Settings, Box<dyn StdError>> {
        let args = self
            .fixture
            .parse(&[&["local", "init"], options].concat())?;
        let ports = host_ports(&args, &|_| None, ClusterPorts::default())?;
        let mut settings = Settings::read(&args, ports, DataOwner::Recorded)?;
        let hosts = vec!["dev.ix".to_owned(), "luna.ix".to_owned()];
        let home = self.fixture.root.path();
        settings.inputs.hosts.clone_from(&hosts);
        settings.inputs.mounts = vec![mount("vaultKeys", &home.join("vault-keys"), true)];
        settings.config.hosts = hosts;
        settings.config.mounts = node_mounts(&settings.inputs)?;
        settings.request.default_tags = vec!["core".to_owned()];
        settings.apply.options.rollout = Duration::from_secs(5);
        "dev.ix".clone_into(&mut settings.domain);
        Ok(settings)
    }

    fn init(&self, options: &[&str]) -> Ran {
        let settings = self.settings(options)?;
        let environment = |name: &str| (name == "IX_GHCR_TOKEN").then(|| OsString::from(TOKEN));
        let vault = Vault::default();
        let session = Session::new(
            BackendMode::Keyring,
            &vault,
            AgeStores::new(self.fixture.root.path().to_owned(), None),
            environment,
        );
        let tokens = RegistryTokens::new(&session, || Ok(None));
        let host = Host {
            settings: &settings,
            tokens: &tokens,
            environment: &environment,
            interactive: false,
        };
        let ran = Streams::capture(|output| host.start(self, output, &mut |_| {}));
        assert!(!ran.1.contains(TOKEN) && !ran.2.contains(TOKEN));
        Ok(ran)
    }

    fn has(&self, path: &str) -> bool {
        self.fixture.api.state().get(path).is_some()
    }

    fn called(&self, part: &str) -> bool {
        locked(&self.kind)
            .calls
            .iter()
            .any(|call| call.contains(part))
    }

    fn kubectl(&self, args: &[&str], input: &[u8]) -> Option<CommandResult> {
        let ingress = json!({
            "metadata": {"labels": {"app.kubernetes.io/name": "ingress-nginx"}},
            "spec": {"template": {"spec": {"containers": [
                {"args": ["/nginx-ingress-controller"]},
            ]}}},
            "data": {"ssl-redirect": "false", "hsts": "false"},
        });
        let mut kind = locked(&self.kind);
        let text = match args {
            ["get", "nodes", "-o", "json"] => json!({"items": [{
                "metadata": {
                    "name": "example-control-plane", "creationTimestamp": "2026-01-01T00:00:00Z",
                },
                "status": {
                    "conditions": [{"type": "Ready", "status": "True"}],
                    "addresses": [{"type": "InternalIP", "address": "172.20.0.2"}],
                },
            }]})
            .to_string(),
            [
                "get",
                "deployment" | "configmap",
                "ingress-nginx-controller",
                ..,
            ] => ingress.to_string(),
            [
                "get",
                "certificate",
                name @ ("ix-dev-wildcard-cert" | "ix-tls"),
                ..,
            ] => kind.leaves.get(*name).map_or_else(String::new, |sans| {
                let secret = if *name == "ix-tls" {
                    "ix-tls"
                } else {
                    "ix-dev-wildcard-tls"
                };
                json!({
                    "metadata": {"generation": 1},
                    "spec": {"secretName": secret, "dnsNames": sans, "issuerRef": {
                        "name": "ix-local-issuer", "kind": "ClusterIssuer",
                        "group": "cert-manager.io",
                    }},
                    "status": {"conditions": [
                        {"type": "Ready", "status": "True", "observedGeneration": 1},
                    ]},
                })
                .to_string()
            }),
            ["get", "secret", "ix-tls" | "ix-dev-wildcard-tls", ..] => STANDARD.encode(
                include_bytes!("../../../ix-cluster/tests/fixtures/dev-and-luna.pem"),
            ),
            ["get", "job" | "clusterissuer" | "certificate", ..] | ["rollout" | "patch", ..] => {
                String::new()
            }
            ["auth", "can-i", ..] => "yes".to_owned(),
            ["get", "deployment/identity", "-n", "auth", ..] => self
                .fixture
                .api
                .state()
                .get(IDENTITY_DEPLOYMENT)?
                .to_string(),
            ["get", "configmap/identity-config", "-n", "auth", ..] => {
                self.fixture.api.state().get(IDENTITY_CONFIG)?.to_string()
            }
            ["get", "secret/admin-bootstrap", ..] => String::new(),
            [
                "apply",
                "--server-side",
                "--field-manager",
                "ix-local-cli",
                ..,
            ] => {
                kind.published.push(serde_json::from_slice(input).ok()?);
                String::new()
            }
            ["apply", ..] => {
                if let Ok(leaf) = serde_json::from_slice::<Value>(input)
                    && let Some(name) = leaf.pointer("/metadata/name").and_then(Value::as_str)
                    && let Some(sans) = leaf.pointer("/spec/dnsNames")
                {
                    kind.leaves.insert(name.to_owned(), sans.clone());
                }
                String::new()
            }
            _ => return None,
        };
        Some(reply(text))
    }
}

impl Executor for Machine {
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, Error> {
        self.check_cancelled()?;
        let args = request
            .args
            .iter()
            .map(|arg| arg.to_str().unwrap_or_default())
            .collect::<Vec<_>>();
        let call = format!("{:?} {}", request.program, args.join(" "));
        assert!(!call.contains(PASSWORD) && !call.contains(TOKEN), "{call}");
        let created = {
            let mut kind = locked(&self.kind);
            if kind.cancel_at.is_some_and(|part| call.contains(part)) {
                self.fixture.host.cancelled.store(true, Ordering::Relaxed);
            }
            kind.calls.push(call);
            kind.config.is_some()
        };
        self.check_cancelled()?;
        let answer = match (request.program, args.as_slice()) {
            (Program::Kind | Program::Kubectl, ["version", ..])
            | (Program::Kind, ["export", ..]) => Some(reply("fixture")),
            (Program::Kind, ["get", "clusters"]) if !created => Some(reply("")),
            (Program::Kind, ["create", "cluster", ..]) => {
                locked(&self.kind).config = serde_json::from_slice(request.input).ok();
                Some(reply(""))
            }
            (Program::Docker, ["inspect", ..]) => {
                let mounts = locked(&self.kind)
                    .config
                    .as_ref()
                    .and_then(|config| config.pointer("/nodes/0/extraMounts"))
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|mount| {
                        json!({
                            "Type": "bind", "Source": mount.get("hostPath"),
                            "Destination": mount.get("containerPath"),
                        })
                    })
                    .collect::<Vec<_>>();
                Some(reply(
                    json!([{
                        "Id": "a".repeat(64), "Name": "/example-control-plane",
                        "Config": {"Labels": {"io.x-k8s.kind.cluster": "example"}},
                        "State": {"Running": true}, "Mounts": mounts,
                    }])
                    .to_string(),
                ))
            }
            (Program::Kubectl, ["--context", "kind-example", command @ ..]) => {
                self.kubectl(command, request.input)
            }
            _ => None,
        };
        answer.map_or_else(|| self.fixture.host.execute(request), Ok)
    }

    fn execute_protected(
        &self,
        request: CommandRequest<'_>,
    ) -> Result<ProtectedCommandResult, Error> {
        assert!(
            request.args.iter().any(|arg| arg == "init-admin"),
            "init only seeds"
        );
        assert!(self.has(IDENTITY_DEPLOYMENT), "identity was not deployed");
        let mut kind = locked(&self.kind);
        kind.calls.push("seed".to_owned());
        let (code, stdout, stderr) = if kind.admin_exists {
            let text = r#"{"error":"admin_exists"}command terminated with exit code 2"#;
            (2, String::new(), text.to_owned())
        } else {
            let credential = json!({
                "user_id": "d55b9574-9bd5-4d8a-98fb-25706ded5d1c", "username": "admin",
                "email": "admin@dev.ix", "password": PASSWORD,
                "expires_at": "2099-01-01T12:00:00Z", "login_url": "http://ignored.test",
            });
            (0, credential.to_string(), String::new())
        };
        Ok(ProtectedCommandResult {
            code: Some(code),
            stdout: Zeroizing::new(stdout.into_bytes()),
            stderr: Zeroizing::new(stderr.into_bytes()),
        })
    }

    fn connect_api(&self, endpoint: SocketAddr, limit: Duration) -> Result<ApiConnection, Error> {
        self.fixture.host.connect_api(endpoint, limit)
    }

    fn api_readiness(&self, context: &Context, limit: Duration) -> Result<ApiReadiness, Error> {
        self.fixture.host.api_readiness(context, limit)
    }

    fn check_cancelled(&self) -> Result<(), Error> {
        self.fixture.host.check_cancelled()
    }

    fn now(&self) -> Instant {
        self.fixture.host.now()
    }

    fn pause(&self, duration: Duration) {
        self.fixture.host.pause(duration);
    }
}

/// The synthetic API with a server that names the principal of a request.
struct Reviewed {
    api: Api,
    username: &'static str,
}

impl KubernetesApi for Reviewed {
    fn send(&self, request: ApiRequest<'_>) -> Result<ApiReply, Error> {
        if request.path != "/apis/authentication.k8s.io/v1/selfsubjectreviews" {
            return self.api.send(request);
        }
        let review = json!({
            "apiVersion": "authentication.k8s.io/v1", "kind": "SelfSubjectReview",
            "status": {"userInfo": {"username": self.username}},
        });
        Ok(ApiReply {
            status: 201,
            content_type: None,
            body: Box::new(Cursor::new(review.to_string().into_bytes())),
        })
    }
}

impl Systems for Machine {
    type Executor = Self;
    type Charts<'a> = &'a Registry;

    fn on_cluster<T>(
        &self,
        work: impl FnOnce(&Self, &Cluster<'_, Self>) -> Result<T, HostError>,
    ) -> Result<T, HostError> {
        let locks = self.fixture.root.path().join("locks");
        let cluster = Cluster::connect(
            self,
            Target::try_new(Some("example".as_ref()))?,
            Environment {
                docker_context: None,
                docker_host: Some("unix:///synthetic/docker.sock".as_ref()),
                kubeconfig: None,
                lock_root: &locks,
            },
        )?;
        work(self, &cluster)
    }

    fn api(&self, _: &Context) -> Result<Box<dyn KubernetesApi>, Error> {
        Ok(Box::new(Reviewed {
            api: self.fixture.api.clone(),
            username: if locked(&self.kind).is_operator {
                "system:serviceaccount:system:ix-cli-admin"
            } else {
                "kubernetes-admin"
            },
        }))
    }

    fn charts<'a>(
        &'a self,
        _: &'a dyn RegistryCredentialLookup,
    ) -> Result<&'a Registry, HostError> {
        Ok(&self.fixture.registry)
    }
}

fn mount(name: &'static str, host: &Path, created: bool) -> HostMount {
    HostMount {
        name,
        host: host.display().to_string(),
        container: None,
        extra: created.then_some(super::super::CREATED),
    }
}

/// Keyring double that holds one registry token.
#[derive(Default)]
struct Vault(Mutex<Option<String>>);

impl Keyring for &Vault {
    fn probe(&self) -> Result<(), SecretsError> {
        Ok(())
    }

    fn get(&self, _: &CredentialAddress) -> Result<Option<SecretValue>, SecretsError> {
        Ok(locked(&self.0).as_deref().map(SecretValue::new))
    }

    fn status(&self, _: &CredentialAddress) -> Result<Presence, SecretsError> {
        Ok(Presence::Present)
    }

    fn set(&self, _: &CredentialAddress, value: &SecretValue) -> Result<(), SecretsError> {
        *locked(&self.0) = Some(value.expose_secret().to_owned());
        Ok(())
    }

    fn delete(&self, _: &CredentialAddress) -> Result<DeleteStatus, SecretsError> {
        Ok(DeleteStatus::AlreadyAbsent)
    }
}

/// Deploy, seed and check one complete init.
fn complete(machine: &Machine) -> Test {
    let (exit, stdout, stderr) = machine.init(&[])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    let stages = [
        "Prerequisites: check done",
        "kind cluster: start done",
        "cert-manager: install done",
        "Ingress TLS: configure done",
        "Issued certificates: wait done",
        "Node address: read done",
        "Default releases: deploy done",
        "Identity release: deploy done",
        "Administrator: seed done",
    ]
    .iter()
    .map(|line| place(&stderr, line))
    .collect::<Result<Vec<_>, _>>()?;
    assert!(stages.is_sorted(), "{stderr}");
    assert!(machine.has(DEFAULT_CONFIG) && machine.has(IDENTITY_CONFIG));
    let guidance = [
        "apps/suite: converged",
        "Cluster: example",
        "auth/auth: converged",
        "https://identity.dev.ix/login",
        "address=/.dev.ix/172.20.0.2",
        "address=/.luna.ix/172.20.0.2",
        "ix local auth kubeconfig issue",
    ]
    .iter()
    .map(|line| place(&stdout, line))
    .collect::<Result<Vec<_>, _>>()?;
    assert!(guidance.is_sorted(), "{stdout}");
    assert_eq!(stdout.matches(PASSWORD).count(), 1);
    assert!(!stderr.contains(PASSWORD));
    let kind = locked(&machine.kind);
    let secret = kind.published.first().ok_or("no published Secret")?;
    assert_eq!(kind.published.len(), 1);
    assert_eq!(
        secret.pointer("/metadata/namespace"),
        Some(&json!("system"))
    );
    assert_eq!(
        secret.pointer("/data/password"),
        Some(&json!(STANDARD.encode(PASSWORD)))
    );
    let shared = machine.fixture.root.path().join("vault-keys");
    assert!(shared.is_dir());
    assert_eq!(
        kind.config
            .as_ref()
            .and_then(|config| config.pointer("/nodes/0/extraMounts/0/hostPath"))
            .and_then(Value::as_str),
        shared.to_str()
    );
    Ok(())
}

#[test]
#[trace(
    "FR-054-AC-5",
    "FR-055-AC-6",
    "FR-066-AC-7",
    "FR-067-AC-4",
    "FR-096-AC-1",
    "FR-065-AC-5"
)]
fn init_creates_the_cluster_deploys_both_steps_and_seeds_the_administrator() -> Test {
    complete(&Machine::new(CONFIG, "https://identity.dev.ix")?)
}

/// The same init with a Helm 3 or Helm 4 binary.
#[test]
#[ignore = "needs a Helm binary in IX_TEST_HELM"]
#[trace("FR-054-AC-5", "FR-055-AC-6")]
fn init_completes_with_real_helm() -> Test {
    let binary = env::var_os("IX_TEST_HELM").ok_or("set IX_TEST_HELM to a Helm binary")?;
    let mut machine = Machine::new(CONFIG, "https://identity.dev.ix")?;
    machine.fixture.host = Programs::new(Some(Path::new(&binary)));
    complete(&machine)
}

#[test]
#[trace("FR-054-AC-5", "FR-067-AC-1", "FR-096-AC-5")]
fn an_insecure_login_address_is_refused_before_the_cluster_and_skip_auth_proceeds() -> Test {
    let machine = Machine::new(CONFIG, "http://identity.dev.ix")?;
    let (exit, stdout, stderr) = machine.init(&[])?;
    let error = exit.err().ok_or("the insecure address was not refused")?;
    assert!(
        matches!(&error, HostError::Identity(failure) if failure.code == crate::identity::Code::Unavailable),
        "{error}"
    );
    for name in ["domain.publicBaseUrl", "IX_PUBLIC_BASE_URL", "--skip-auth"] {
        place(&error.to_string(), name)?;
    }
    place(&stderr, "Prerequisites: check failed")?;
    assert_eq!(stdout, "");
    assert!(!machine.called("create cluster") && !machine.called("Helm upgrade"));
    assert!(!machine.fixture.root.path().join("vault-keys").exists());
    assert_eq!(machine.fixture.api.take_writes(), [] as [String; 0]);

    let (exit, stdout, stderr) = machine.init(&["--skip-auth"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    assert!(machine.has(DEFAULT_CONFIG) && !machine.has(IDENTITY_CONFIG));
    assert!(!machine.called("seed"));
    place(&stderr, "Administrator: seed skipped")?;
    place(&stdout, "address=/.dev.ix/172.20.0.2")?;
    assert!(!stdout.contains("kubeconfig issue"), "{stdout}");
    Ok(())
}

#[test]
#[trace("FR-054-AC-5", "FR-055-AC-6")]
fn a_failed_default_release_stops_init_before_identity_and_a_retry_continues() -> Test {
    let machine = Machine::new(WORKLOAD, "https://identity.dev.ix")?;
    machine
        .fixture
        .api
        .state()
        .stalled
        .insert("first".to_owned());
    let (exit, stdout, stderr) = machine.init(&[])?;
    let error = exit.err().ok_or("the failed release was accepted")?;
    assert_eq!(error.exit_code(), ExitCode::from(1));
    place(&stdout, "apps/suite: ")?;
    place(&stderr, "Default releases: deploy failed")?;
    assert!(!stdout.contains("address=/"), "{stdout}");
    assert!(!machine.has(IDENTITY_CONFIG) && !machine.called("seed"));

    machine.fixture.api.state().stalled.clear();
    machine.fixture.api.state().update(
        "/apis/apps/v1/namespaces/apps/deployments/first",
        |object| {
            let ready = json!({
                "observedGeneration": object.pointer("/metadata/generation"), "replicas": 1,
                "readyReplicas": 1, "availableReplicas": 1, "updatedReplicas": 1,
            });
            if let Some(object) = object.as_object_mut() {
                object.insert("status".to_owned(), ready);
            }
        },
    );
    let creations = |machine: &Machine| {
        locked(&machine.kind)
            .calls
            .iter()
            .filter(|call| call.contains("create cluster"))
            .count()
    };
    assert_eq!(creations(&machine), 1);
    let (exit, stdout, stderr) = machine.init(&[])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    assert_eq!(creations(&machine), 1);
    assert_eq!(stdout.matches(PASSWORD).count(), 1);
    Ok(())
}

#[test]
#[trace("FR-055-AC-6", "FR-096-AC-4")]
fn an_unproven_administrator_keeps_the_deployed_releases_and_fails_init() -> Test {
    let machine = Machine::new(CONFIG, "https://identity.dev.ix")?;
    locked(&machine.kind).admin_exists = true;
    let (exit, stdout, stderr) = machine.init(&[])?;
    let error = exit.err().ok_or("the unproven seed was accepted")?;
    assert!(
        matches!(&error, HostError::Identity(failure) if failure.code == crate::identity::Code::Unresolved),
        "{error}"
    );
    place(&stdout, "auth/auth: converged")?;
    place(&stderr, "Administrator: seed failed")?;
    assert!(!stdout.contains("address=/"), "{stdout}");
    assert_eq!(locked(&machine.kind).published.len(), 0);
    Ok(())
}

#[test]
#[trace("FR-055-AC-6", "FR-150-AC-6")]
fn the_operator_principal_cannot_seed_the_administrator() -> Test {
    let machine = Machine::new(CONFIG, "https://identity.dev.ix")?;
    locked(&machine.kind).is_operator = true;
    let (exit, _, stderr) = machine.init(&[])?;
    let error = exit.err().ok_or("the operator principal seeded")?;
    assert!(
        matches!(&error, HostError::Identity(failure) if failure.code == crate::identity::Code::Denied),
        "{error}"
    );
    place(&stderr, "Administrator: seed failed")?;
    assert!(!machine.called("seed"));
    Ok(())
}

#[test]
#[trace("FR-184-AC-1", "FR-184-AC-2")]
fn a_port_flag_precedes_its_variable_and_an_empty_variable_is_unset() -> Test {
    let machine = Machine::new(CONFIG, "https://identity.dev.ix")?;
    let read = |options: &[&str], http: &'static str, https: &'static str| {
        let args = machine
            .fixture
            .parse(&[&["local", "init"], options].concat())?;
        let environment = move |name: &str| match name {
            "IX_CLUSTER_HTTP_PORT" => Some(OsString::from(http)),
            "IX_CLUSTER_HTTPS_PORT" => Some(OsString::from(https)),
            _ => None,
        };
        let ports = host_ports(&args, &environment, ClusterPorts::default())?;
        Ok::<_, Box<dyn StdError>>((ports.http(), ports.https()))
    };
    assert_eq!(read(&[], "", "")?, (80, 443));
    assert_eq!(read(&[], "8080", "")?, (8080, 443));
    assert_eq!(read(&[], "8080", "8443")?, (8080, 8443));
    let flag = ["--http-port", "9080"];
    assert_eq!(read(&flag, "8080", "8443")?, (9080, 8443));
    assert_eq!(read(&flag, "", "")?, (9080, 443));
    for refused in ["0", "http", "65536", "443"] {
        assert!(read(&[], refused, "").is_err(), "{refused}");
    }
    Ok(())
}

#[test]
#[trace("FR-184-AC-1", "FR-184-AC-2", "FR-184-AC-4")]
fn a_configured_port_applies_to_its_own_cluster_below_a_flag_and_a_variable() -> Test {
    let machine = Machine::new(CONFIG, "https://identity.dev.ix")?;
    let root = TempDir::new()?;
    let file = root.path().join("config.d/clusters.yaml");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(root.path().join("config.d"))?;
    let read = |text: &str, cluster: &str, options: &[&str], variable: &'static str| {
        std::fs::write(&file, text)?;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
        let roots = ix_config::ConfigRoots::resolve(
            root.path(),
            Some(root.path().as_os_str()),
            true,
            &|_: &str| None,
        )?;
        let snapshot =
            ConfigStore::new(roots, &[CLUSTERS])?.snapshot("clusters", &|_: &str| None, &[])?;
        let configured = ClusterPorts::resolve(snapshot, cluster)?;
        let args = machine
            .fixture
            .parse(&[&["local", "init"], options].concat())?;
        let environment =
            move |name: &str| (name == "IX_CLUSTER_HTTP_PORT").then(|| OsString::from(variable));
        let ports = host_ports(&args, &environment, configured)?;
        Ok::<_, Box<dyn StdError>>((ports.http(), ports.https()))
    };
    let two = "trial.one:\n  httpPort: 8080\n  httpsPort: 8443\nother:\n  httpPort: 7080\n";
    assert_eq!(read(two, "trial.one", &[], "")?, (8080, 8443));
    assert_eq!(read(two, "trial.one", &[], "9080")?, (9080, 8443));
    let flag = ["--http-port", "9081"];
    assert_eq!(read(two, "trial.one", &flag, "9080")?, (9081, 8443));
    assert_eq!(read(two, "other", &[], "")?, (7080, 443));
    // The everyday cluster has no entry, so nothing about it changes.
    assert_eq!(read(two, "platform", &[], "")?, (80, 443));
    let (http, https) = read("t: {httpPort: auto}\n", "t", &[], "")?;
    assert!(http > 0 && https == 443);
    for refused in [
        "t: {httpPort: 0}\n",
        "t: {httpPort: http}\n",
        "t: {httpPort: 65536}\n",
        "t: {httpPort: true}\n",
        "t: {httpPort: 443}\n",
        "t: {httpPort: 8443, httpsPort: 8443}\n",
        "t: {port: 8080}\n",
        "t: [\n",
    ] {
        assert!(read(refused, "t", &[], "").is_err(), "{refused}");
    }
    Ok(())
}

#[test]
#[trace("FR-184-AC-4")]
fn only_a_named_cluster_that_does_not_exist_gets_its_own_data() -> Test {
    let machine = Machine::new(CONFIG, "https://identity.dev.ix")?;
    // The fixture selects the cluster `example`, and no port is chosen.
    assert_eq!(data_owner(&machine)?, DataOwner::Created);
    let (exit, stdout, stderr) = machine.init(&[])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    assert_eq!(data_owner(&machine)?, DataOwner::Recorded);
    Ok(())
}

#[test]
#[trace("FR-054-AC-5")]
fn a_cancelled_init_exits_as_interrupted_without_a_later_step() -> Test {
    for part in ["rollout status deployment/cert-manager", "Helm upgrade"] {
        let machine = Machine::new(CONFIG, "https://identity.dev.ix")?;
        locked(&machine.kind).cancel_at = Some(part);
        let (exit, stdout, _) = machine.init(&[])?;
        assert!(machine.called(part), "{part}");
        let error = exit.err().ok_or("the cancelled init succeeded")?;
        assert_eq!(error.exit_code(), ExitCode::from(130), "{part}: {error}");
        assert!(!stdout.contains("address=/"), "{stdout}");
        assert!(!machine.has(IDENTITY_CONFIG) && !machine.called("seed"));
    }
    Ok(())
}

#[test]
#[trace("FR-067-AC-1", "FR-054-AC-5")]
fn an_excluded_default_selection_still_deploys_identity() -> Test {
    let machine = Machine::new(CONFIG, "https://identity.dev.ix")?;
    let (exit, stdout, stderr) = machine.init(&["--exclude-tag", "core"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stdout}{stderr}");
    assert!(!machine.has(DEFAULT_CONFIG) && machine.has(IDENTITY_CONFIG));
    assert!(!stdout.contains("apps/suite"), "{stdout}");
    Ok(())
}

#[test]
#[trace("FR-066-AC-6", "FR-066-AC-8")]
fn offline_init_needs_local_manifests_and_a_running_cluster() -> Test {
    let machine = Machine::new(CONFIG, "https://identity.dev.ix")?;
    let root = machine.fixture.root.path();
    let manifests = ["manager.yaml", "ingress.yaml"].map(|name| root.join(name));
    for manifest in &manifests {
        std::fs::write(manifest, "")?;
    }
    let [manager, ingress] = manifests.map(|path| path.display().to_string());
    let route = ["local", "init", "--offline"];
    let named = ["--cert-manager-manifest", &manager];
    assert!(machine.fixture.parse(&route).is_err());
    assert!(
        machine
            .fixture
            .parse(&[&route[..], &named].concat())
            .is_err()
    );
    assert!(
        machine
            .fixture
            .parse(&[&route[..2], &named].concat())
            .is_err()
    );

    let options = [
        &["--offline"][..],
        &named,
        &["--ingress-manifest", &ingress],
    ]
    .concat();
    let refused = |reason: &str| -> Test {
        let (exit, stdout, stderr) = machine.init(&options)?;
        let error = exit.err().ok_or("an offline init was accepted")?;
        place(&error.to_string(), reason)?;
        place(&stderr, "Prerequisites: check failed")?;
        assert_eq!(stdout, "");
        assert!(!machine.called("create cluster") && !machine.called("Helm"));
        assert_eq!(machine.fixture.registry.reads(), 0);
        Ok(())
    };
    refused("Offline init needs running kind nodes")?;
    std::fs::remove_file(&ingress)?;
    refused("A required pinned Kubernetes manifest is unavailable locally.")
}

#[test]
#[trace("FR-066-AC-8")]
fn a_release_with_the_pull_secret_needs_a_token_before_the_cluster_changes() -> Test {
    let fixture = Fixture::new()?;
    let private = WORKLOAD
        .replace(
            "      containers:",
            "      imagePullSecrets:\n        - name: ghcr-creds\n      containers:",
        )
        .replace("image: NAME:1", "image: ghcr.io/agent-ix/NAME:1");
    fixture.checkout("private", &[&private])?;
    fixture.checkout("public", &[WORKLOAD])?;
    let rendered = |name: &str| -> Result<Vec<RenderScope>, Box<dyn StdError>> {
        let args = fixture.parse(&["local", "up", name, "--from-source"])?;
        let selected = Streams::capture(|output| Selected::deployment(&fixture, &args, output)).0?;
        let plan = fixture
            .inputs(&args)?
            .source_plan(&selected, "example".to_owned())?;
        let helm = Helm::new(&fixture.host);
        Ok(plan
            .releases()
            .iter()
            .map(|release| helm.render(release, RenderMode::Install))
            .collect::<Result<_, _>>()?)
    };
    let private = rendered("private")?;
    let refused = require_pull_token(&private, &|| Ok(None)).err();
    let refused = refused.ok_or("a missing token was accepted")?.to_string();
    for part in ["ghcr-creds", "IX_GHCR_TOKEN"] {
        place(&refused, part)?;
    }
    require_pull_token(&private, &|| Ok(Some(SecretValue::new(TOKEN))))?;
    // A release without the Secret reads no credential store.
    let unread = || Err(unavailable("The token was read."));
    require_pull_token(&rendered("public")?, &unread)?;
    Ok(())
}

/// Scripted person at the terminal.
struct Person {
    answer: Cell<Option<Result<Option<&'static str>, HostError>>>,
    warnings: RefCell<Vec<String>>,
}

impl Person {
    fn new(answer: Option<Result<Option<&'static str>, HostError>>) -> Self {
        Self {
            answer: Cell::new(answer),
            warnings: RefCell::default(),
        }
    }
}

impl Operator for Person {
    fn ask(&self, question: &str) -> Result<Option<SecretValue>, HostError> {
        assert_eq!(question, "GitHub Container Registry token");
        self.answer
            .take()
            .unwrap_or_else(|| Err(unavailable("unexpected question").into()))
            .map(|answer| answer.map(SecretValue::new))
    }

    fn warn(&self, record: Record<'_>) -> Result<(), HostError> {
        self.warnings.borrow_mut().push(format!("{record:?}"));
        Ok(())
    }
}

/// Bound token, stored token and warnings after one credential step.
type Bound = (
    Result<(), HostError>,
    Option<String>,
    Option<String>,
    Vec<String>,
);

fn bind(
    variable: Option<&'static str>,
    stored: Option<&str>,
    forced: bool,
    person: &Person,
) -> Result<Bound, Box<dyn StdError>> {
    let fixture = Fixture::new()?;
    let machine = Machine {
        fixture,
        kind: Mutex::default(),
    };
    let settings = machine.settings(&[])?;
    let environment = |name: &str| (variable == Some(name)).then(|| OsString::from("ambient"));
    let vault = Vault(Mutex::new(stored.map(str::to_owned)));
    let session = Session::new(
        BackendMode::Keyring,
        &vault,
        AgeStores::new(machine.fixture.root.path().to_owned(), None),
        environment,
    );
    let tokens = RegistryTokens::new(&session, || Ok(None));
    let result = Credentials {
        tokens: &tokens,
        operator: person,
        inputs: &settings.inputs,
        environment: &environment,
        cancelled: &|| false,
        observed: &RefCell::default(),
    }
    .bind(forced);
    let bound = tokens
        .token()?
        .map(|token| token.expose_secret().to_owned());
    let kept = locked(&vault.0).clone();
    Ok((result, bound, kept, person.warnings.take()))
}

#[test]
#[trace("FR-054-AC-6", "FR-067-AC-2", "FR-067-AC-5")]
fn init_binds_one_registry_token_and_replaces_it_only_on_request() -> Test {
    // A known token needs no question.
    let silent = Person::new(None);
    let (result, bound, kept, warnings) = bind(Some("IX_GHCR_TOKEN"), None, false, &silent)?;
    result?;
    assert_eq!(bound.as_deref(), Some("ambient"));
    assert_eq!((kept, warnings.len()), (None, 0));

    // A missing token is asked for once and stored.
    let (result, bound, kept, warnings) = bind(
        None,
        None,
        false,
        &Person::new(Some(Ok(Some(" entered \n")))),
    )?;
    result?;
    assert_eq!(bound.as_deref(), Some("entered"));
    assert_eq!(kept.as_deref(), Some("entered"));
    assert_eq!(warnings.len(), 0);

    // A forced replacement wins in this init and warns about the variable that stays first.
    for variable in ["IX_GHCR_TOKEN", "CR_PAT"] {
        let person = Person::new(Some(Ok(Some("replacement"))));
        let (result, bound, kept, warnings) = bind(Some(variable), Some("old"), true, &person)?;
        result?;
        assert_eq!(bound.as_deref(), Some("replacement"));
        assert_eq!(kept.as_deref(), Some("replacement"));
        assert_eq!(warnings.len(), 1);
        let warning = warnings.first().ok_or("no warning")?;
        place(warning, variable)?;
        assert!(!warning.contains("replacement"), "{warning}");
    }
    Ok(())
}

#[test]
#[trace("FR-054-AC-6", "FR-067-AC-2")]
fn an_unanswered_registry_question_keeps_the_stored_token() -> Test {
    let cancelled = || HostError::from(SecretsError::from(SecretsErrorCode::Interrupted));
    for (answer, exit) in [(Ok(None), 1), (Ok(Some("  ")), 3), (Err(cancelled()), 2)] {
        let (result, bound, kept, warnings) =
            bind(None, Some("old"), true, &Person::new(Some(answer)))?;
        let error = result.err().ok_or("the replacement was accepted")?;
        assert_eq!(error.exit_code(), ExitCode::from(exit), "{error}");
        assert_eq!(bound.as_deref(), Some("old"));
        assert_eq!((kept.as_deref(), warnings.len()), (Some("old"), 0));
    }
    Ok(())
}

#[test]
#[trace("FR-054-AC-5", "FR-066-AC-1")]
fn the_charts_and_the_kind_node_share_the_mounts_of_the_local_profile() -> Test {
    let home = Path::new("/synthetic/home");
    assert_eq!(HostMount::of_profile("other", home).len(), 0);
    let machine = Machine {
        fixture: Fixture::new()?,
        kind: Mutex::default(),
    };
    let mut inputs = machine.settings(&[])?.inputs;
    inputs.mounts = HostMount::of_profile("local", home);
    let mut values = BTreeMap::new();
    for entry in &inputs.mounts {
        entry.chart_values(&mut values);
        assert_eq!(
            values.get(&format!("global.hostMounts.{}.hostPath", entry.name)),
            Some(&entry.host)
        );
    }
    let nodes = node_mounts(&inputs)?;
    assert_eq!(nodes.len(), inputs.mounts.len());
    // Two uses of one path become one bind that keeps its creation.
    let shared = home.join("shared");
    inputs.mounts = vec![mount("a", &shared, false), mount("b", &shared, true)];
    assert_eq!(node_mounts(&inputs)?, [Mount::try_new(shared, true)?]);
    Ok(())
}
