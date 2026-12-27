// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Explicit in-pod administrator recovery and the seed of a new cluster.

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ix_cluster::{Context, Executor, ProtectedCommandResult};
use ix_deploy::RenderScope;
use ix_lifecycle::EventSink;
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::events::{BootstrapState, Events, IdentityEvent};
use super::kube::{AUTH, Client, SYSTEM};
use super::principal::{OpenApi, Opened};
use super::{Code, Failure, Report, accounts, settings};

const DEPLOYMENT: &str = "deployment/identity";
const SECRET: &str = "secret/admin-bootstrap";
const PUBLIC_BASE: &str = "IDENTITY_PUBLIC_BASE_URL";

pub(super) enum Selector {
    Email(String),
    Username(String),
}

impl Selector {
    pub(super) fn parse(value: Option<&str>) -> Result<Option<Self>, Failure> {
        value
            .map(|value| {
                if value.contains('@') {
                    accounts::email(value).map(Self::Email)
                } else {
                    accounts::label(value).map(Self::Username)
                }
            })
            .transpose()
    }

    fn arguments(&self) -> [&str; 2] {
        match self {
            Self::Email(value) => ["--email", value],
            Self::Username(value) => ["--username", value],
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialEnvelope {
    user_id: String,
    email: String,
    username: String,
    password: String,
    expires_at: String,
    #[serde(rename = "login_url")]
    _provider_login_url: String,
}

struct Credential {
    user_id: String,
    email: String,
    username: String,
    password: SecretValue,
    expires_at: jiff::Timestamp,
    login_url: url::Url,
}

impl Credential {
    fn parse(bytes: &[u8], login: &Admission) -> Result<Self, Failure> {
        let result: CredentialEnvelope =
            serde_json::from_slice(bytes).map_err(|_| Failure::protocol())?;
        let password = SecretValue::new(result.password);
        if password.expose_secret().is_empty()
            || password.expose_secret().len() > 4096
            || password.expose_secret().chars().any(char::is_control)
            || !accounts::uuid(&result.user_id)
        {
            return Err(Failure::protocol());
        }
        let expires_at: jiff::Timestamp =
            result.expires_at.parse().map_err(|_| Failure::protocol())?;
        if expires_at <= jiff::Timestamp::now() {
            return Err(Failure::protocol());
        }
        Ok(Self {
            user_id: result.user_id,
            email: accounts::email(&result.email).map_err(|_| Failure::protocol())?,
            username: accounts::label(&result.username).map_err(|_| Failure::protocol())?,
            password,
            expires_at,
            login_url: login.url.clone(),
        })
    }

    fn manifest(&self) -> Result<Zeroizing<Vec<u8>>, Failure> {
        let expiry = self.expires_at.to_string();
        let data = SecretData {
            password: Zeroizing::new(STANDARD.encode(self.password.expose_secret())),
            expires_at: STANDARD.encode(&expiry),
            user_id: STANDARD.encode(&self.user_id),
            login_url: STANDARD.encode(self.login_url.as_str()),
        };
        serde_json::to_vec(&BootstrapSecret {
            api_version: "v1",
            kind: "Secret",
            secret_type: "Opaque",
            metadata: Metadata {
                name: "admin-bootstrap",
                namespace: SYSTEM,
                labels: Labels {
                    manager: "ix-local-cli",
                    purpose: "admin-bootstrap",
                },
                annotations: Annotations {
                    user_id: &self.user_id,
                    expires_at: &expiry,
                },
            },
            data,
        })
        .map(Zeroizing::new)
        .map_err(|_| Failure::protocol())
    }

    fn report(self) -> Report {
        let mut details = Report::new("Administrator credential published.");
        details.field("User ID", &self.user_id);
        details.field("Username", &self.username);
        details.field("Email", &self.email);
        details.field("Expires", self.expires_at.to_string());
        details.field("Log in at", self.login_url.as_str());
        details.field("Secret", "system/admin-bootstrap");
        details.temporary_admin_password = Some(self.password);
        details
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BootstrapSecret<'a> {
    api_version: &'static str,
    kind: &'static str,
    #[serde(rename = "type")]
    secret_type: &'static str,
    metadata: Metadata<'a>,
    data: SecretData,
}

#[derive(Serialize)]
struct Metadata<'a> {
    name: &'static str,
    namespace: &'static str,
    labels: Labels,
    annotations: Annotations<'a>,
}

#[derive(Serialize)]
struct Labels {
    #[serde(rename = "app.kubernetes.io/managed-by")]
    manager: &'static str,
    #[serde(rename = "ix/purpose")]
    purpose: &'static str,
}

#[derive(Serialize)]
struct Annotations<'a> {
    #[serde(rename = "ix/admin-user-id")]
    user_id: &'a str,
    #[serde(rename = "ix/expires-at")]
    expires_at: &'a str,
}

#[derive(Serialize)]
struct SecretData {
    #[serde(serialize_with = "encode_password")]
    password: Zeroizing<String>,
    expires_at: String,
    user_id: String,
    login_url: String,
}

fn encode_password<S: serde::Serializer>(password: &str, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(password)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteError {
    error: String,
    #[serde(default, rename = "detail")]
    _detail: Option<String>,
    #[serde(default, rename = "candidates")]
    _candidates: Vec<String>,
}

enum Menu {
    Seed,
    Recover,
}

enum ExecOutcome {
    Credential(Credential),
    AdminExists,
    AdminAbsent,
}

fn remote_failure(result: &ProtectedCommandResult) -> Option<String> {
    let code = result.code?;
    let mut envelopes =
        serde_json::Deserializer::from_slice(&result.stderr).into_iter::<RemoteError>();
    let envelope = envelopes.next()?.ok()?;
    let remainder = result.stderr.get(envelopes.byte_offset()..)?.trim_ascii();
    let marker = format!("command terminated with exit code {code}");
    if remainder == marker.as_bytes()
        || remainder.strip_prefix(b"error: ") == Some(marker.as_bytes())
    {
        Some(envelope.error)
    } else {
        None
    }
}

#[implements(
    "FR-096-AC-1",
    "FR-096-AC-3",
    "FR-097-AC-1",
    "FR-097-AC-2",
    "FR-097-AC-5"
)]
fn execute(
    client: &Client<'_, impl Executor>,
    menu: Menu,
    selector: Option<&Selector>,
    email: &str,
    login: &Admission,
    events: &mut Events<'_>,
) -> Result<ExecOutcome, Failure> {
    let (command, email_flag) = match menu {
        Menu::Seed => ("init-admin", "--email"),
        Menu::Recover => ("reset-admin", "--new-email"),
    };
    let mut argv = vec![
        "exec",
        "-n",
        AUTH,
        DEPLOYMENT,
        "--container",
        &login.container,
        "--",
        "python",
        "-m",
        "identity.cli",
        command,
        "--output",
        "json",
        email_flag,
        email,
    ];
    if let Some(selector) = selector {
        argv.extend(selector.arguments());
    }
    let unknown = || {
        Failure::new(
            Code::Unresolved,
            "Administrator command outcome is unknown. Verify administrator access before explicit recovery.",
        )
    };
    let result = client.exec(&argv).map_err(|error| {
        if error.code == Code::Interrupted {
            error
        } else {
            unknown()
        }
    })?;
    let failure = remote_failure(&result);
    let named_absent = matches!(
        (&menu, result.code, failure.as_deref()),
        (Menu::Recover, Some(4), Some("no_admin_found"))
    ) && selector.is_some();
    if !named_absent && (result.code == Some(0) || failure.is_some()) {
        events.bootstrap(match menu {
            Menu::Seed => BootstrapState::Seeding,
            Menu::Recover => BootstrapState::Recovering,
        });
    }
    if result.code == Some(0) {
        return Credential::parse(&result.stdout, login)
            .map(ExecOutcome::Credential)
            .map_err(|_| unknown());
    }
    match (menu, result.code, failure.as_deref()) {
        (Menu::Seed, Some(2), Some("admin_exists")) => Ok(ExecOutcome::AdminExists),
        (Menu::Recover, Some(4), Some("no_admin_found")) if selector.is_none() => {
            Ok(ExecOutcome::AdminAbsent)
        }
        (Menu::Recover, Some(4), Some("no_admin_found")) => Err(Failure::new(
            Code::Missing,
            "No active administrator matched the selected user.",
        )),
        (Menu::Recover, Some(5), Some("ambiguous_admin")) => Err(Failure::new(
            Code::Conflict,
            "Multiple active administrators exist. Select one with --user.",
        )),
        (_, Some(3), Some("database_unreachable")) => Err(Failure::new(
            Code::Failed,
            "The identity database is unavailable.",
        )),
        _ => Err(unknown()),
    }
}

fn unavailable() -> Failure {
    Failure::new(
        Code::Unavailable,
        "Configure an HTTPS public base URL for the selected identity deployment before administrator seed or recovery.",
    )
}

/// Reads the public origin the container inherits from `envFrom`, where a later
/// source overrides an earlier one.
#[implements("FR-097-AC-6")]
fn inherited_public_base(
    client: &Client<'_, impl Executor>,
    target: &serde_json::Value,
) -> Result<String, Failure> {
    let sources = target
        .get("envFrom")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(unavailable)?;
    let prefix = |source: &serde_json::Value| match source.get("prefix") {
        None => Ok(String::new()),
        Some(value) => value.as_str().map(str::to_owned).ok_or_else(unavailable),
    };
    let mut later = Vec::new();
    let mut configured = false;
    for source in sources.iter().rev() {
        let prefix = prefix(source)?;
        if prefix.is_empty()
            && source
                .pointer("/configMapRef/name")
                .and_then(serde_json::Value::as_str)
                == Some("identity-config")
        {
            configured = true;
            break;
        }
        later.push((source, prefix));
    }
    if !configured {
        return Err(unavailable());
    }
    for (source, prefix) in later {
        let Some(key) = PUBLIC_BASE.strip_prefix(prefix.as_str()) else {
            continue;
        };
        let chart_secret = source.get("configMapRef").is_none()
            && source
                .pointer("/secretRef/name")
                .and_then(serde_json::Value::as_str)
                == Some("identity-secrets");
        if !chart_secret || settings::secret_declares(client, key)? {
            return Err(unavailable());
        }
    }
    settings::read_value(client, PUBLIC_BASE)?.ok_or_else(unavailable)
}

/// Login page below an admitted public origin.
fn login_url(base: &str) -> Option<url::Url> {
    let mut url = url::Url::parse(base).ok().filter(|url| {
        url.scheme() == "https"
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })?;
    url.path_segments_mut().ok()?.pop_if_empty().push("login");
    Some(url)
}

/// What preflight admitted: the public login URL and the container it was read from.
struct Admission {
    url: url::Url,
    container: String,
}

impl Admission {
    fn read(client: &Client<'_, impl Executor>) -> Result<Self, Failure> {
        let deployment = settings::deployment(client)?;
        let (container, target) =
            settings::identity_container(&deployment).ok_or_else(unavailable)?;
        let mut explicit = target
            .get("env")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter(|setting| {
                setting.get("name").and_then(serde_json::Value::as_str) == Some(PUBLIC_BASE)
            });
        let base = if let Some(setting) = explicit.next() {
            if explicit.next().is_some() || setting.get("valueFrom").is_some() {
                return Err(unavailable());
            }
            setting
                .get("value")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.contains("$("))
                .ok_or_else(unavailable)?
                .to_owned()
        } else {
            inherited_public_base(client, target)?
        };
        let url = login_url(&base).ok_or_else(unavailable)?;
        Ok(Self {
            url,
            container: container.to_owned(),
        })
    }
}

#[implements("FR-097-AC-4", "FR-150-AC-6")]
fn preflight(client: &Client<'_, impl Executor>) -> Result<Admission, Failure> {
    client.require_elevated()?;
    client.allow("get", "deployments/identity", AUTH)?;
    client.allow("list", "pods", AUTH)?;
    client.allow_exec()?;
    client.allow("get", "secrets/admin-bootstrap", SYSTEM)?;
    client.allow("patch", "secrets/admin-bootstrap", SYSTEM)?;
    if client.get(SYSTEM, SECRET)?.is_none() {
        client.allow("create", "secrets", SYSTEM)?;
    }
    Admission::read(client)
}

#[implements("FR-097-AC-3", "FR-096-AC-4", "FR-104-AC-1")]
fn publish_credential(
    client: &Client<'_, impl Executor>,
    credential: &Credential,
) -> Result<(), Failure> {
    let manifest = credential.manifest()?;
    client.call(
        &["apply", "--server-side", "--field-manager", "ix-local-cli", "-n", SYSTEM, "-f", "-"],
        &manifest,
        Duration::from_secs(30),
    ).map(|_| ()).map_err(|error| {
        let message = "Identity committed the administrator credential. Secret publication is unresolved. Verify access before explicit recovery.";
        Failure::new(if error.code == Code::Interrupted { Code::Interrupted } else { Code::Unresolved }, message)
    })
}

#[cfg(test)]
pub(super) fn recover(
    client: &Client<'_, impl Executor>,
    selector: Option<&Selector>,
    domain: &str,
) -> Result<Report, Failure> {
    recover_observed(client, selector, domain, &mut Events::new(&mut |_| {}))
}

#[implements("FR-097-AC-1", "FR-097-AC-2", "FR-207-AC-1", "FR-207-AC-2")]
pub(super) fn recover_observed(
    client: &Client<'_, impl Executor>,
    selector: Option<&Selector>,
    domain: &str,
    events: &mut Events<'_>,
) -> Result<Report, Failure> {
    let address = admin_email(domain)?;
    let login = preflight(client)?;
    events.bootstrap(BootstrapState::Unproven);
    let result = recover_credential(client, selector, &address, &login, events);
    if let Err(error) = &result
        && error.code == Code::Unresolved
    {
        events.bootstrap(BootstrapState::Unresolved);
    }
    result
}

fn recover_credential(
    client: &Client<'_, impl Executor>,
    selector: Option<&Selector>,
    address: &str,
    login: &Admission,
    events: &mut Events<'_>,
) -> Result<Report, Failure> {
    let outcome = execute(client, Menu::Recover, selector, address, login, events)?;
    let credential = match outcome {
        ExecOutcome::Credential(credential) => credential,
        ExecOutcome::AdminAbsent => {
            match execute(client, Menu::Seed, None, address, login, events)? {
                ExecOutcome::Credential(credential) => credential,
                ExecOutcome::AdminExists => {
                    events.bootstrap(BootstrapState::Unresolved);
                    return Err(Failure::new(
                        Code::Conflict,
                        "An administrator appeared during recovery. Verify administrator access before retrying.",
                    ));
                }
                ExecOutcome::AdminAbsent => return Err(Failure::protocol()),
            }
        }
        ExecOutcome::AdminExists => return Err(Failure::protocol()),
    };
    record_publication(client, &credential, events)?;
    Ok(credential.report())
}

fn record_publication(
    client: &Client<'_, impl Executor>,
    credential: &Credential,
    events: &mut Events<'_>,
) -> Result<(), Failure> {
    if let Err(error) = publish_credential(client, credential) {
        // The administrator change may be effective even if publication was interrupted.
        events.bootstrap(BootstrapState::Unresolved);
        return Err(error);
    }
    events.bootstrap(BootstrapState::Published);
    Ok(())
}

fn admin_email(domain: &str) -> Result<String, Failure> {
    if domain.is_empty()
        || !domain
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
    {
        return Err(Failure::invalid("The administrator domain is invalid."));
    }
    accounts::email(&format!("admin@{domain}"))
}

/// Confirmed seed output retained until the bootstrap controller reaches success.
pub(crate) struct BootstrapReport(Option<Credential>);

impl BootstrapReport {
    pub(super) fn into_report(self) -> Report {
        self.0.map_or_else(
            || Report::new("Administrator already initialized."),
            Credential::report,
        )
    }
}

#[derive(PartialEq, Eq)]
struct CredentialGeneration {
    administrator: String,
    generation: String,
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the installed identity CLI cannot attest credential generations"
    )
)]
enum BootstrapEvidence {
    Published(CredentialGeneration),
    Consumed(CredentialGeneration),
}

struct ObservedBootstrap {
    current: CredentialGeneration,
    evidence: BootstrapEvidence,
}

#[implements("FR-096-AC-3", "FR-096-AC-4")]
fn existing_bootstrap(observation: Option<ObservedBootstrap>) -> Result<BootstrapState, Failure> {
    if let Some(ObservedBootstrap { current, evidence }) = observation {
        let (completed, state) = match evidence {
            BootstrapEvidence::Published(generation) => (generation, BootstrapState::Published),
            BootstrapEvidence::Consumed(generation) => (generation, BootstrapState::Operational),
        };
        if current == completed {
            return Ok(state);
        }
    }
    Err(Failure::new(
        Code::Unresolved,
        "An administrator already exists. Bootstrap publication could not be verified. Check known administrator access before using explicit recovery.",
    ))
}

#[cfg(test)]
fn bootstrap(
    client: &Client<'_, impl Executor>,
    domain: &str,
    observe: impl FnOnce() -> Result<Option<ObservedBootstrap>, Failure>,
) -> Result<BootstrapReport, Failure> {
    bootstrap_observed(client, domain, observe, &mut Events::new(&mut |_| {}))
}

#[implements("FR-207-AC-1", "FR-207-AC-2", "FR-207-AC-4")]
fn bootstrap_observed(
    client: &Client<'_, impl Executor>,
    domain: &str,
    observe: impl FnOnce() -> Result<Option<ObservedBootstrap>, Failure>,
    events: &mut Events<'_>,
) -> Result<BootstrapReport, Failure> {
    let address = admin_email(domain)?;
    let login = preflight(client)?;
    events.bootstrap(BootstrapState::Unproven);
    let result = seed_credential(client, &address, &login, observe, events);
    if let Err(error) = &result
        && error.code == Code::Unresolved
    {
        events.bootstrap(BootstrapState::Unresolved);
    }
    result
}

fn seed_credential(
    client: &Client<'_, impl Executor>,
    address: &str,
    login: &Admission,
    observe: impl FnOnce() -> Result<Option<ObservedBootstrap>, Failure>,
    events: &mut Events<'_>,
) -> Result<BootstrapReport, Failure> {
    match execute(client, Menu::Seed, None, address, login, events)? {
        ExecOutcome::Credential(credential) => {
            record_publication(client, &credential, events)?;
            Ok(BootstrapReport(Some(credential)))
        }
        ExecOutcome::AdminExists => {
            events.bootstrap(existing_bootstrap(observe()?)?);
            Ok(BootstrapReport(None))
        }
        ExecOutcome::AdminAbsent => Err(Failure::protocol()),
    }
}

/// Seed the administrator of the healthy identity release.
///
/// `open` connects the selected principal, which must not be the operator principal.
#[implements("FR-096-AC-1", "FR-096-AC-2", "FR-096-AC-4")]
pub(crate) fn seed_admin(
    executor: &impl Executor,
    context: &Context,
    open: &OpenApi<'_>,
    domain: &str,
) -> Result<BootstrapReport, Failure> {
    seed_admin_observed(executor, context, open, domain, &mut |_| {})
}

pub(crate) fn seed_admin_observed(
    executor: &impl Executor,
    context: &Context,
    open: &OpenApi<'_>,
    domain: &str,
    sink: &mut dyn EventSink<IdentityEvent>,
) -> Result<BootstrapReport, Failure> {
    let mut events = Events::new(sink);
    let result = (|| {
        context.require_inline_auth()?;
        let principals = Opened { context, open };
        let client = Client::with_principals(executor, context, &principals);
        // The deployed CLI returns admin_exists without any generation-bound proof.
        bootstrap_observed(&client, domain, || Ok(None), &mut events)
    })();
    events.finish(result.as_ref().err().map(|error| error.code.as_str()));
    result
}

#[cfg(test)]
fn seed_with(client: &Client<'_, impl Executor>, domain: &str) -> Result<BootstrapReport, Failure> {
    // The deployed CLI returns admin_exists without any generation-bound proof.
    bootstrap(client, domain, || Ok(None))
}

/// Refuse a chart whose local render already rules out the seed.
///
/// A render without the value in this form is left to the preflight of the deployed container.
#[implements("FR-096-AC-5")]
pub(crate) fn admit_render(scope: &RenderScope) -> Result<(), Failure> {
    match scope.config_value("identity-config", PUBLIC_BASE) {
        Some(base) if login_url(base).is_none() => Err(Failure::new(
            Code::Unavailable,
            "The administrator seed needs an HTTPS public base URL. Set domain.publicBaseUrl in the local settings or IX_PUBLIC_BASE_URL, or use --skip-auth.",
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    mod lifecycle;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::ffi::OsStr;
    use std::net::SocketAddr;
    use std::path::Path;

    use ix_cluster::{
        ApiConnection, ApiReadiness, Cluster, CommandRequest, CommandResult, Environment, Error,
        ErrorCode, Program, Target,
    };
    use ix_trace_rs::trace;

    use super::super::fixture::Fake;
    use super::*;

    fn seed_as_elevated(
        fixture: &ExecutorFixture,
        context: &Context,
        domain: &str,
    ) -> Result<BootstrapReport, Failure> {
        let elevated = Fake::elevated();
        seed_with(
            &Client::with_principals(fixture, context, &elevated),
            domain,
        )
    }

    const SECRET_SENTINEL: &str = "fixture-bootstrap-temporary";
    const KUBECONFIG: &[u8] = br#"{
      "apiVersion":"v1","kind":"Config","current-context":"kind-platform",
      "clusters":[{"name":"selected","cluster":{"server":"https://127.0.0.1:54321","certificate-authority-data":"fixture"}}],
      "contexts":[{"name":"kind-platform","context":{"cluster":"selected","user":"operator"}}],
      "users":[{"name":"operator","user":{"token":"synthetic-operator"}}]
    }"#;

    #[derive(Default)]
    struct ExecutorFixture {
        log: RefCell<Vec<String>>,
        replies: RefCell<VecDeque<ProtectedCommandResult>>,
        writes: RefCell<usize>,
        deny: bool,
        publish_fails: bool,
        has_bootstrap_secret: bool,
        public_base: Option<&'static str>,
        containers: Option<serde_json::Value>,
        secret_key: Option<&'static str>,
        denied_resource: Option<&'static str>,
    }

    fn chart_sources() -> serde_json::Value {
        serde_json::json!([
            {"configMapRef":{"name":"identity-config"}},
            {"secretRef":{"name":"identity-secrets"}}
        ])
    }

    impl ExecutorFixture {
        fn context(&self, lock_root: &Path) -> Result<Context, Error> {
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

        fn deployment_reply(&self) -> Result<Vec<u8>, Error> {
            let containers = self.containers.clone().unwrap_or_else(
                || serde_json::json!([{"name":"fastapi","envFrom":chart_sources()}]),
            );
            serde_json::to_vec(&serde_json::json!({
                "metadata":{"name":"identity","namespace":"auth"},
                "spec":{"template":{
                    "metadata":{"annotations":{"kubectl.kubernetes.io/default-container":"sidecar"}},
                    "spec":{"containers":containers}
                }}
            }))
            .map_err(|_| Error::new(ErrorCode::Failed, "Fixture deployment encode failed."))
        }

        fn settings_secret_reply(&self) -> Result<Vec<u8>, Error> {
            let mut data = serde_json::Map::new();
            data.insert("IDENTITY_POSTGRES_PASSWORD".into(), "Zml4dHVyZQ==".into());
            if let Some(key) = self.secret_key {
                data.insert(key.into(), "aHR0cDovL292ZXJyaWRl".into());
            }
            serde_json::to_vec(&serde_json::json!({
                "apiVersion":"v1","kind":"Secret","type":"Opaque",
                "metadata":{"name":"identity-secrets","namespace":"auth","resourceVersion":"4"},
                "data":data
            }))
            .map_err(|_| Error::new(ErrorCode::Failed, "Fixture secret encode failed."))
        }
    }

    impl Executor for ExecutorFixture {
        fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, Error> {
            let args = request
                .args
                .iter()
                .map(|arg| arg.to_str().unwrap_or_default())
                .collect::<Vec<_>>();
            self.log.borrow_mut().push(args.join(" "));
            assert!(!args.iter().any(|arg| arg.contains(SECRET_SENTINEL)));
            let bytes = match (request.program, args.as_slice()) {
                (Program::Docker, ["info", ..]) => b"fixture-daemon".to_vec(),
                (Program::Kind, ["get", "kubeconfig", ..])
                | (Program::Kubectl, ["config", "view", ..]) => KUBECONFIG.to_vec(),
                (Program::Kubectl, ["--context", "kind-platform", "auth", "can-i", ..]) => {
                    assert!(request.kubeconfig.is_some());
                    if self.deny
                        || self.denied_resource.is_some_and(|resource| args.contains(&resource))
                    {
                        b"no".to_vec()
                    } else {
                        b"yes".to_vec()
                    }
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
                ) => self.deployment_reply()?,
                (Program::Kubectl, ["--context", "kind-platform", "get", "secret/identity-secrets", ..]) => {
                    self.settings_secret_reply()?
                }
                (Program::Kubectl, ["--context", "kind-platform", "get", "configmap/identity-config", ..]) => {
                    serde_json::to_vec(&serde_json::json!({
                        "apiVersion":"v1","kind":"ConfigMap",
                        "metadata":{"name":"identity-config","namespace":"auth","resourceVersion":"9"},
                        "data":{"IDENTITY_PUBLIC_BASE_URL":self.public_base.unwrap_or("https://identity.example.test")}
                    })).map_err(|_| Error::new(ErrorCode::Failed, "Fixture configuration encode failed."))?
                }
                (
                    Program::Kubectl,
                    [
                        "--context",
                        "kind-platform",
                        "get",
                        "secret/admin-bootstrap",
                        ..,
                    ],
                ) => {
                    if self.has_bootstrap_secret {
                        b"{}".to_vec()
                    } else {
                        Vec::new()
                    }
                }
                (Program::Kubectl, ["--context", "kind-platform", "apply", ..]) => {
                    *self.writes.borrow_mut() += 1;
                    let manifest: serde_json::Value = serde_json::from_slice(request.input)
                        .map_err(|_| {
                            Error::new(ErrorCode::Failed, "Fixture manifest decode failed.")
                        })?;
                    assert_eq!(
                        manifest.pointer("/metadata/namespace"),
                        Some(&serde_json::json!("system"))
                    );
                    assert_eq!(
                        manifest.pointer("/data/password"),
                        Some(&serde_json::json!(STANDARD.encode(SECRET_SENTINEL)))
                    );
                    assert_eq!(manifest.pointer("/data/login_url"), Some(&serde_json::json!(STANDARD.encode("https://identity.example.test/login"))));
                    if self.publish_fails {
                        return Ok(CommandResult {
                            code: Some(1),
                            stdout: Vec::new(),
                            stderr: Vec::new(),
                        });
                    }
                    Vec::new()
                }
                _ => {
                    return Err(Error::new(
                        ErrorCode::Provider,
                        "Unexpected fixture request.",
                    ));
                }
            };
            Ok(CommandResult {
                code: Some(0),
                stdout: bytes,
                stderr: Vec::new(),
            })
        }

        fn execute_protected(
            &self,
            request: CommandRequest<'_>,
        ) -> Result<ProtectedCommandResult, Error> {
            let args = request
                .args
                .iter()
                .map(|arg| arg.to_str().unwrap_or_default())
                .collect::<Vec<_>>();
            assert!(args.starts_with(&[
                "--context",
                "kind-platform",
                "exec",
                "-n",
                AUTH,
                DEPLOYMENT,
                "--container",
                "fastapi",
                "--",
                "python",
                "-m",
                "identity.cli"
            ]));
            assert!(request.kubeconfig.is_some());
            assert_eq!(request.input.len(), 0);
            self.log.borrow_mut().push(args.join(" "));
            self.replies
                .borrow_mut()
                .pop_front()
                .ok_or_else(|| Error::new(ErrorCode::Provider, "Missing fixture response."))
        }

        fn connect_api(&self, _: SocketAddr, _: Duration) -> Result<ApiConnection, Error> {
            Err(Error::new(
                ErrorCode::Provider,
                "Unexpected network probe in recorded fixture.",
            ))
        }

        fn api_readiness(&self, _: &Context, _: Duration) -> Result<ApiReadiness, Error> {
            Err(Error::new(
                ErrorCode::Provider,
                "Unexpected readiness request in recorded fixture.",
            ))
        }

        fn check_cancelled(&self) -> Result<(), Error> {
            Ok(())
        }
    }

    fn error_reply(code: i32, error: &str) -> ProtectedCommandResult {
        ProtectedCommandResult {
            code: Some(code),
            stdout: Zeroizing::new(Vec::new()),
            stderr: Zeroizing::new(format!(r#"{{"error":"{error}","detail":"{SECRET_SENTINEL}"}}command terminated with exit code {code}"#).into_bytes()),
        }
    }

    fn credential_reply() -> Result<ProtectedCommandResult, serde_json::Error> {
        Ok(ProtectedCommandResult {
            code: Some(0),
            stdout: Zeroizing::new(serde_json::to_vec(&serde_json::json!({
                "user_id":"d55b9574-9bd5-4d8a-98fb-25706ded5d1c", "username":"admin",
                "email":"admin@example.test","password": SECRET_SENTINEL,
                "expires_at":"2099-01-01T12:00:00Z","login_url":"http://identity.example.test/login"
            }))?),
            stderr: Zeroizing::new(Vec::new()),
        })
    }

    #[test]
    #[trace(
        "FR-097-AC-1",
        "FR-097-AC-2",
        "FR-097-AC-3",
        "FR-104-AC-1",
        "FR-055-AC-2"
    )]
    fn recovery_binds_selector_and_refuses_seed_for_named_missing_admin()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let fixture = ExecutorFixture {
            has_bootstrap_secret: true,
            ..ExecutorFixture::default()
        };
        let context = fixture.context(dir.path())?;
        let elevated = Fake::elevated();
        let client = Client::with_principals(&fixture, &context, &elevated);
        fixture
            .replies
            .borrow_mut()
            .push_back(error_reply(4, "no_admin_found"));
        let failure = recover(
            &client,
            Selector::parse(Some("operator"))?.as_ref(),
            "example.test",
        )
        .err();
        assert_eq!(
            failure.as_ref().map(|error| error.code),
            Some(Code::Missing)
        );
        assert!(failure.is_some_and(|error| !error.to_string().contains(SECRET_SENTINEL)));
        assert_eq!(*fixture.writes.borrow(), 0);
        assert!(
            !fixture
                .log
                .borrow()
                .iter()
                .any(|line| line.contains("init-admin"))
        );
        fixture.replies.borrow_mut().push_back(credential_reply()?);
        let report = recover(
            &client,
            Selector::parse(Some("operator@example.test"))?.as_ref(),
            "example.test",
        )?;
        assert_eq!(*fixture.writes.borrow(), 1);
        assert!(
            !fixture
                .log
                .borrow()
                .iter()
                .any(|line| line.contains("can-i create secrets"))
        );
        assert!(
            fixture
                .log
                .borrow()
                .iter()
                .any(|line| line.contains("--email operator@example.test"))
        );
        assert!(
            !report
                .fields
                .iter()
                .any(|(_, value)| value.contains(SECRET_SENTINEL))
        );
        assert_eq!(
            report
                .temporary_admin_password
                .as_ref()
                .map(SecretValue::expose_secret),
            Some(SECRET_SENTINEL)
        );
        Ok(())
    }

    #[test]
    #[trace("FR-150-AC-6")]
    fn the_operator_principal_is_refused_every_elevated_route_before_any_effect()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let fixture = ExecutorFixture::default();
        let context = fixture.context(dir.path())?;
        let operator = Fake::operator();
        let client = Client::with_principals(&fixture, &context, &operator);
        fixture.log.borrow_mut().clear();
        assert_eq!(
            recover(&client, None, "example.test")
                .err()
                .map(|error| error.code),
            Some(Code::Denied)
        );
        assert!(seed_with(&client, "example.test").is_err());
        let matches = crate::routes::command().try_get_matches_from([
            "ix",
            "local",
            "auth",
            "config",
            "registration",
            "set",
            "closed",
        ])?;
        let leaf = ["local", "auth", "config", "registration", "set"]
            .into_iter()
            .try_fold(&matches, |args, name| args.subcommand_matches(name))
            .ok_or("missing route")?;
        let request = settings::Request::parse(&["registration", "set"], leaf)?;
        assert_eq!(
            settings::run(
                request,
                &client,
                || Err(Failure::protocol()),
                &mut Events::new(&mut |_| {}),
            )
            .err()
            .map(|error| error.code),
            Some(Code::Denied)
        );
        assert_eq!(fixture.log.borrow().len(), 0);
        assert_eq!(*fixture.writes.borrow(), 0);
        Ok(())
    }

    #[test]
    #[trace("FR-096-AC-1", "FR-096-AC-2", "FR-096-AC-4")]
    fn fresh_bootstrap_cannot_recreate_an_unobserved_or_consumed_secret()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let first = ExecutorFixture {
            publish_fails: true,
            ..ExecutorFixture::default()
        };
        first.replies.borrow_mut().push_back(credential_reply()?);
        let error = seed_as_elevated(&first, &first.context(dir.path())?, "example.test").err();
        assert!(error.is_some_and(|error| error.to_string().contains("publication is unresolved")));
        assert_eq!(*first.writes.borrow(), 1);
        for history in ["publication failed", "credential consumed"] {
            let retry = ExecutorFixture::default();
            retry
                .replies
                .borrow_mut()
                .push_back(error_reply(2, "admin_exists"));
            let error = seed_as_elevated(&retry, &retry.context(dir.path())?, "example.test").err();
            assert!(
                error.is_some_and(|error| error
                    .to_string()
                    .contains("publication could not be verified")),
                "{history}"
            );
            assert_eq!(*retry.writes.borrow(), 0);
            assert!(
                !retry
                    .log
                    .borrow()
                    .iter()
                    .any(|line| line.contains("reset-admin"))
            );
        }
        let denied = ExecutorFixture {
            deny: true,
            ..ExecutorFixture::default()
        };
        let error = seed_as_elevated(&denied, &denied.context(dir.path())?, "example.test").err();
        assert!(error.is_some_and(|error| error.to_string().contains("lacks")));
        assert!(
            !denied
                .log
                .borrow()
                .iter()
                .any(|line| line.contains("init-admin"))
        );
        Ok(())
    }

    #[test]
    #[trace("FR-096-AC-1", "FR-104-AC-1", "FR-104-AC-3")]
    fn confirmed_seed_delivers_the_credential_once_after_publication()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let fixture = ExecutorFixture::default();
        fixture.replies.borrow_mut().push_back(credential_reply()?);
        let report = seed_as_elevated(&fixture, &fixture.context(dir.path())?, "example.test")?;
        assert_eq!(*fixture.writes.borrow(), 1);
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let terminal = crate::terminal::Terminal::piped();
        let mut session = terminal.diagnostic_session(
            &mut stderr,
            ix_cli_kit::streams::DiagnosticsFormat::default(),
        );
        let mut output = crate::dispatch::InvocationOutput {
            stdout: &mut stdout,
            renderer: terminal.stdout,
            terminal: &mut session,
            command_failed: false,
        };
        super::super::render_bootstrap("platform", Some(report), &[], &mut output)?;
        let stdout = String::from_utf8(stdout)?;
        assert_eq!(stdout.matches(SECRET_SENTINEL).count(), 1);
        assert!(stdout.contains("kubeconfig issue"));
        assert!(stdout.contains("https://identity.example.test/login"));
        assert!(!stdout.contains("http://"));
        assert_eq!(stderr.len(), 0);
        Ok(())
    }

    #[test]
    #[trace("FR-097-AC-4", "FR-096-AC-2")]
    fn pinned_http_default_refuses_before_irreversible_exec()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let fixture = ExecutorFixture {
            public_base: Some("http://identity.example.test"),
            ..ExecutorFixture::default()
        };
        let context = fixture.context(dir.path())?;
        let elevated = Fake::elevated();
        let client = Client::with_principals(&fixture, &context, &elevated);
        assert_eq!(
            recover(&client, None, "example.test")
                .err()
                .map(|error| error.code),
            Some(Code::Unavailable)
        );
        assert!(seed_as_elevated(&fixture, &context, "example.test").is_err());
        assert_eq!(*fixture.writes.borrow(), 0);
        assert!(
            !fixture
                .log
                .borrow()
                .iter()
                .any(|line| line.contains("identity.cli"))
        );
        Ok(())
    }

    #[test]
    #[trace("FR-097-AC-5")]
    fn seed_and_reset_exec_the_admitted_container_despite_a_default_sidecar()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let fixture = ExecutorFixture {
            containers: Some(serde_json::json!([
                {"name":"sidecar"},
                {"name":"fastapi","envFrom":chart_sources()}
            ])),
            ..ExecutorFixture::default()
        };
        fixture
            .replies
            .borrow_mut()
            .push_back(error_reply(4, "no_admin_found"));
        fixture.replies.borrow_mut().push_back(credential_reply()?);
        let context = fixture.context(dir.path())?;
        recover(
            &Client::with_principals(&fixture, &context, &Fake::elevated()),
            None,
            "example.test",
        )?;
        let log = fixture.log.borrow();
        let execs = log
            .iter()
            .filter(|line| line.contains("identity.cli"))
            .collect::<Vec<_>>();
        assert_eq!(execs.len(), 2);
        assert!(
            execs
                .iter()
                .all(|line| line.contains("deployment/identity --container fastapi -- "))
        );
        Ok(())
    }

    #[test]
    #[trace("FR-097-AC-6")]
    fn overriding_origin_sources_refuse_before_exec() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let config = serde_json::json!({"configMapRef":{"name":"identity-config"}});
        let chart_secret = serde_json::json!({"secretRef":{"name":"identity-secrets"}});
        let cases = [
            (
                serde_json::json!([config, chart_secret]),
                Some("IDENTITY_PUBLIC_BASE_URL"),
            ),
            (
                serde_json::json!([config, {"prefix":"IDENTITY_","secretRef":{"name":"identity-secrets"}}]),
                Some("PUBLIC_BASE_URL"),
            ),
            (
                serde_json::json!([config, chart_secret, {"secretRef":{"name":"operator-overrides"}}]),
                None,
            ),
            (
                serde_json::json!([config, chart_secret, {"configMapRef":{"name":"operator-overrides"}}]),
                None,
            ),
            (
                serde_json::json!([config, chart_secret, {"prefix":"IDENTITY_","configMapRef":{"name":"operator-overrides"}}]),
                None,
            ),
        ];
        for (sources, secret_key) in cases {
            let fixture = ExecutorFixture {
                containers: Some(serde_json::json!([{"name":"fastapi","envFrom":sources}])),
                secret_key,
                ..ExecutorFixture::default()
            };
            let context = fixture.context(dir.path())?;
            let elevated = Fake::elevated();
            let client = Client::with_principals(&fixture, &context, &elevated);
            assert_eq!(
                recover(&client, None, "example.test")
                    .err()
                    .map(|error| error.code),
                Some(Code::Unavailable),
                "{sources}"
            );
            assert!(seed_as_elevated(&fixture, &context, "example.test").is_err());
            assert_eq!(*fixture.writes.borrow(), 0);
            assert!(
                !fixture
                    .log
                    .borrow()
                    .iter()
                    .any(|line| line.contains("identity.cli")),
                "{sources}"
            );
        }
        Ok(())
    }

    #[test]
    #[trace("FR-097-AC-5", "FR-097-AC-6")]
    fn unexpanded_origin_or_unclear_container_refuses_before_exec()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let declaring = serde_json::json!({"name":"fastapi","envFrom":chart_sources()});
        for containers in [
            serde_json::json!([{"name":"fastapi","envFrom":chart_sources(),"env":[
                {"name":"IDENTITY_PUBLIC_BASE_URL","value":"https://identity.$(BASE_DOMAIN)"}
            ]}]),
            serde_json::json!([{"name":"identity"}]),
            serde_json::json!([declaring, {"name":"second","envFrom":chart_sources()}]),
        ] {
            let fixture = ExecutorFixture {
                containers: Some(containers.clone()),
                ..ExecutorFixture::default()
            };
            let context = fixture.context(dir.path())?;
            assert_eq!(
                recover(
                    &Client::with_principals(&fixture, &context, &Fake::elevated()),
                    None,
                    "example.test"
                )
                .err()
                .map(|error| error.code),
                Some(Code::Unavailable),
                "{containers}"
            );
            assert!(seed_as_elevated(&fixture, &context, "example.test").is_err());
            assert_eq!(*fixture.writes.borrow(), 0);
            assert!(
                !fixture
                    .log
                    .borrow()
                    .iter()
                    .any(|line| line.contains("identity.cli")),
                "{containers}"
            );
        }
        Ok(())
    }

    #[test]
    #[trace("FR-097-AC-6")]
    fn denied_secret_observation_refuses_before_exec() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let fixture = ExecutorFixture {
            denied_resource: Some("secrets/identity-secrets"),
            ..ExecutorFixture::default()
        };
        let context = fixture.context(dir.path())?;
        assert_eq!(
            recover(
                &Client::with_principals(&fixture, &context, &Fake::elevated()),
                None,
                "example.test"
            )
            .err()
            .map(|error| error.code),
            Some(Code::Denied)
        );
        assert!(
            !fixture
                .log
                .borrow()
                .iter()
                .any(|line| line.contains("identity.cli"))
        );
        Ok(())
    }

    #[test]
    #[trace("FR-097-AC-6")]
    fn sources_that_cannot_override_the_origin_are_admitted()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let fixture = ExecutorFixture {
            containers: Some(serde_json::json!([{"name":"fastapi","envFrom":[
                {"secretRef":{"name":"operator-overrides"}},
                {"configMapRef":{"name":"identity-config"}},
                {"secretRef":{"name":"identity-secrets"}},
                {"prefix":"EXTRA_","configMapRef":{"name":"operator-overrides"}}
            ]}])),
            ..ExecutorFixture::default()
        };
        fixture.replies.borrow_mut().push_back(credential_reply()?);
        let context = fixture.context(dir.path())?;
        recover(
            &Client::with_principals(&fixture, &context, &Fake::elevated()),
            None,
            "example.test",
        )?;
        assert_eq!(*fixture.writes.borrow(), 1);
        Ok(())
    }

    #[test]
    #[trace("FR-096-AC-3", "FR-096-AC-4")]
    fn prior_publication_and_consumption_must_match_current_generation()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let generation = |id: &str| CredentialGeneration {
            administrator: "fixture-admin".into(),
            generation: id.into(),
        };
        for (evidence, confirmed) in [
            (BootstrapEvidence::Published(generation("current")), true),
            (BootstrapEvidence::Consumed(generation("current")), true),
            (BootstrapEvidence::Consumed(generation("superseded")), false),
        ] {
            let fixture = ExecutorFixture::default();
            fixture
                .replies
                .borrow_mut()
                .push_back(error_reply(2, "admin_exists"));
            let context = fixture.context(dir.path())?;
            let elevated = Fake::elevated();
            let client = Client::with_principals(&fixture, &context, &elevated);
            let result = bootstrap(&client, "example.test", || {
                Ok(Some(ObservedBootstrap {
                    current: generation("current"),
                    evidence,
                }))
            });
            assert_eq!(result.is_ok(), confirmed);
            if let Ok(report) = result {
                assert!(report.0.is_none());
            }
            assert_eq!(*fixture.writes.borrow(), 0);
            assert!(
                !fixture
                    .log
                    .borrow()
                    .iter()
                    .any(|line| line.contains("reset-admin"))
            );
        }
        Ok(())
    }
}
