// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Versioned identity settings and credential references.

use std::collections::BTreeMap;
use std::io::{self, Read, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::process::Stdio;
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use clap::ArgMatches;
use ix_cluster::Executor;
use ix_trace_rs::implements;
use process_wrap::std::CommandWrap;
#[cfg(windows)]
use process_wrap::std::JobObject;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::events::{Events, ExchangeEffect, SettingsStage};
use super::kube::{AUTH, Client, ObjectMetadata};
use super::{Code, Failure, Report, accounts, required, text};

const LIMIT: Duration = Duration::from_secs(30);
const FORWARD_LIMIT: Duration = Duration::from_secs(15);
const MAX_ROLLOUT_SECONDS: i64 = i64::MAX / 1_000_000_000;
const CONFIG: &str = "configmap/identity-config";
const SECRET: &str = "secret/identity-secrets";
const DEPLOYMENT: &str = "deployment/identity";
const RECONCILED: &str = "ix/configuration-observation";
const EMAIL: Setting = Setting("IDENTITY_EMAIL_ENABLED", "email.enabled");
const SMTP_HOST: Setting = Setting("IDENTITY_EMAIL_SMTP_HOST", "email.smtp_host");
const SMTP_PORT: Setting = Setting("IDENTITY_EMAIL_SMTP_PORT", "email.smtp_port");
const SMTP_USER: Setting = Setting("IDENTITY_EMAIL_SMTP_USERNAME", "email.smtp_user");
const SMTP_FROM: Setting = Setting("IDENTITY_EMAIL_FROM_ADDRESS", "email.from");
const SMTP_STARTTLS: Setting = Setting("IDENTITY_EMAIL_SMTP_STARTTLS", "email.starttls");
const SMTP_REF: &str = "IDENTITY_EMAIL_SMTP_PASSWORD_REF";
const SMTP_PASSWORD: &str = "IDENTITY_EMAIL_SMTP_PASSWORD";
const REGISTRATION: Setting = Setting("IDENTITY_REGISTRATION_MODE", "registration.mode");
const RESET: Setting = Setting("IDENTITY_PASSWORD_RESET_MODE", "password_reset.mode");
const SOCIAL: Setting = Setting("IDENTITY_SOCIAL_ENABLED", "social.enabled");
const PROVIDERS: &str = "IDENTITY_SOCIAL_PROVIDERS_JSON";

type Values = BTreeMap<String, String>;

#[derive(Clone, Copy)]
struct Setting(&'static str, &'static str);

impl Setting {
    fn read(self, values: &Values) -> Option<&str> {
        values
            .get(self.0)
            .or_else(|| values.get(self.1))
            .map(String::as_str)
    }

    fn set(self, values: &mut Values, value: impl Into<String>) {
        values.remove(self.1);
        values.insert(self.0.into(), value.into());
    }
}

enum Command {
    EmailEnable(Smtp),
    EmailDisable,
    EmailShow,
    EmailTest(String),
    ModeSet(Setting, &'static str),
    ModeShow(Setting),
    SocialAdd(Box<Provider>, bool),
    SocialRemove(String),
    SocialShow(String),
    SocialList,
}

struct Smtp {
    host: String,
    port: u16,
    user: String,
    from: String,
    starttls: bool,
    password_input: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Provider {
    id: String,
    display_name: String,
    #[serde(rename = "type")]
    kind: ProviderType,
    client_id: String,
    #[serde(default)]
    client_secret_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issuer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    authorize_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    userinfo_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_link: Option<AutoLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile_mapping: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum ProviderType {
    Oidc,
    OAuth2,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum AutoLink {
    EmailMatch,
    Never,
}

impl Provider {
    fn parse(args: &ArgMatches) -> Result<Self, Failure> {
        let id = provider_id(required(args, "id")?)?;
        let secret_ref = secret_key(&id);
        let endpoint = |name| text(args, name).map(https).transpose();
        let issuer = endpoint("issuer")?;
        let authorize_url = endpoint("authorize-url")?;
        let token_url = endpoint("token-url")?;
        let userinfo_url = endpoint("userinfo-url")?;
        let kind = match required(args, "type")? {
            "oidc"
                if issuer.is_some()
                    && authorize_url.is_none()
                    && token_url.is_none()
                    && userinfo_url.is_none() =>
            {
                ProviderType::Oidc
            }
            "oauth2"
                if issuer.is_none()
                    && authorize_url.is_some()
                    && token_url.is_some()
                    && userinfo_url.is_some() =>
            {
                ProviderType::OAuth2
            }
            _ => {
                return Err(Failure::invalid(
                    "OIDC requires an issuer. OAuth2 requires authorize, token and userinfo URLs.",
                ));
            }
        };
        let scopes = text(args, "scopes")
            .map(|scopes| {
                scopes
                    .split(',')
                    .map(|scope| accounts::label(scope.trim()))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?
            .unwrap_or_default();
        let auto_link = match text(args, "auto-link") {
            None => None,
            Some("email_match") => Some(AutoLink::EmailMatch),
            Some("never") => Some(AutoLink::Never),
            _ => return Err(Failure::invalid("Auto-link must be email_match or never.")),
        };
        Ok(Self {
            id,
            display_name: accounts::label(required(args, "display-name")?)?,
            kind,
            client_id: accounts::label(required(args, "client-id")?)?,
            client_secret_ref: secret_ref,
            issuer,
            authorize_url,
            token_url,
            userinfo_url,
            scopes,
            auto_link,
            profile_mapping: None,
        })
    }
}

fn provider_id(value: &str) -> Result<String, Failure> {
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    {
        return Err(Failure::invalid(
            "Provider ID must contain letters, digits, dashes or underscores.",
        ));
    }
    Ok(value.into())
}

fn secret_key(id: &str) -> String {
    format!(
        "IDENTITY_SOCIAL_{}_CLIENT_SECRET",
        id.to_ascii_uppercase().replace('-', "_")
    )
}

fn https(value: &str) -> Result<String, Failure> {
    let url = url::Url::parse(value).map_err(|_| Failure::invalid("Provider URL is invalid."))?;
    if url.scheme() != "https"
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Failure::invalid(
            "Provider endpoints require HTTPS without embedded credentials.",
        ));
    }
    Ok(value.into())
}

pub(super) struct Request {
    command: Command,
    timeout: Duration,
}

impl Request {
    pub(super) fn parse(route: &[&str], args: &ArgMatches) -> Result<Self, Failure> {
        let id = || provider_id(required(args, "id")?);
        let command = match route {
            ["email", "enable"] => Command::EmailEnable(Smtp {
                host: accounts::label(required(args, "smtp-host")?)?,
                port: args
                    .get_one::<i64>("smtp-port")
                    .and_then(|port| u16::try_from(*port).ok())
                    .filter(|value| *value > 0)
                    .ok_or_else(|| Failure::invalid("SMTP port must be between 1 and 65535."))?,
                user: accounts::label(required(args, "smtp-user")?)?,
                from: accounts::email(required(args, "from")?)?,
                starttls: !args.get_flag("no-starttls"),
                password_input: args.get_flag("smtp-password-stdin"),
            }),
            ["email", "disable"] => Command::EmailDisable,
            ["email", "show"] => Command::EmailShow,
            ["email", "test"] => Command::EmailTest(accounts::email(required(args, "to")?)?),
            ["registration", "show"] => Command::ModeShow(REGISTRATION),
            ["password-reset", "show"] => Command::ModeShow(RESET),
            ["registration", "set"] => Command::ModeSet(
                REGISTRATION,
                mode(
                    required(args, "mode")?,
                    &["closed", "invite_only", "admin_approved", "self_service"],
                )?,
            ),
            ["password-reset", "set"] => Command::ModeSet(
                RESET,
                mode(required(args, "mode")?, &["cli_only", "email", "disabled"])?,
            ),
            ["social", "add"] => Command::SocialAdd(
                Box::new(Provider::parse(args)?),
                args.get_flag("client-secret-stdin"),
            ),
            ["social", "remove"] => Command::SocialRemove(id()?),
            ["social", "show"] => Command::SocialShow(id()?),
            ["social", "list"] => Command::SocialList,
            _ => return Err(Failure::invalid("Unknown identity settings operation.")),
        };
        let mut request = Self {
            command,
            timeout: Duration::from_secs(120),
        };
        if request.mutates()
            && let Some(value) = args.get_one::<i64>("rollout-timeout")
        {
            request.timeout = u64::try_from(*value)
                .ok()
                .filter(|_| (1..=MAX_ROLLOUT_SECONDS).contains(value))
                .map(Duration::from_secs)
                .ok_or_else(|| {
                    Failure::invalid("Rollout timeout is outside the supported positive range.")
                })?;
        }
        Ok(request)
    }

    pub(super) const fn mutates(&self) -> bool {
        !matches!(
            self.command,
            Command::EmailShow
                | Command::EmailTest(_)
                | Command::ModeShow(_)
                | Command::SocialShow(_)
                | Command::SocialList
        )
    }
}

fn mode(value: &str, allowed: &[&'static str]) -> Result<&'static str, Failure> {
    allowed
        .iter()
        .copied()
        .find(|allowed| *allowed == value)
        .ok_or_else(|| Failure::invalid("The selected identity mode is invalid."))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Resource {
    api_version: String,
    kind: String,
    metadata: ObjectMetadata,
    #[serde(default)]
    data: Values,
    #[serde(default, rename = "type")]
    secret_type: Option<String>,
    #[serde(default, rename = "immutable")]
    _immutable: Option<bool>,
    #[serde(default, rename = "binaryData")]
    _binary: Values,
}

#[derive(Default)]
struct Versioned {
    version: Option<String>,
    data: Values,
}

#[derive(Clone, Copy)]
enum Object {
    Config,
    Secret,
}

impl Object {
    const fn properties(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Config => (CONFIG, "ConfigMap", "identity-config"),
            Self::Secret => (SECRET, "Secret", "identity-secrets"),
        }
    }
}

trait Store {
    fn preflight(&self, mutation: bool, uses_credentials: bool) -> Result<(), Failure>;
    fn admit_write(&self, object: Object, existing: bool) -> Result<(), Failure>;
    fn read(&self, object: Object) -> Result<Versioned, Failure>;
    fn write(
        &self,
        object: Object,
        before: &Versioned,
        after: &Values,
    ) -> Result<Option<String>, Failure>;
    fn rollout(
        &self,
        versions: &str,
        timeout: Duration,
        started: &mut dyn FnMut(),
    ) -> Result<(), Failure>;
}

impl<E: Executor> Store for Client<'_, E> {
    fn preflight(&self, mutation: bool, uses_credentials: bool) -> Result<(), Failure> {
        self.allow("get", "configmaps/identity-config", AUTH)?;
        if uses_credentials {
            self.allow("get", "secrets/identity-secrets", AUTH)?;
        }
        if mutation {
            self.allow("get", "deployments/identity", AUTH)?;
            self.allow("patch", "deployments/identity", AUTH)?;
            self.allow("list", "deployments", AUTH)?;
            self.allow("watch", "deployments", AUTH)?;
            let deployment = deployment(self)?;
            require_settings_bindings(&deployment)?;
        }
        Ok(())
    }

    fn admit_write(&self, object: Object, existing: bool) -> Result<(), Failure> {
        let (verb, resource) = match (object, existing) {
            (Object::Config, true) => ("patch", "configmaps/identity-config"),
            (Object::Config, false) => ("create", "configmaps"),
            (Object::Secret, true) => ("patch", "secrets/identity-secrets"),
            (Object::Secret, false) => ("create", "secrets"),
        };
        self.allow(verb, resource, AUTH)
    }

    fn read(&self, object: Object) -> Result<Versioned, Failure> {
        let (route, _, _) = object.properties();
        let Some(bytes) = self.get(AUTH, route)? else {
            return Ok(Versioned::default());
        };
        decode_resource(object, &bytes)
    }

    fn write(
        &self,
        object: Object,
        before: &Versioned,
        after: &Values,
    ) -> Result<Option<String>, Failure> {
        if before.data == *after {
            return Ok(before.version.clone());
        }
        let (route, kind, name) = object.properties();
        let (body, mut args) = if let Some(version) = &before.version {
            let changes = before
                .data
                .keys()
                .chain(after.keys())
                .filter(|key| before.data.get(*key) != after.get(*key))
                .map(|key| (key, after.get(key)))
                .collect::<BTreeMap<_, _>>();
            (
                serde_json::to_vec(
                    &serde_json::json!({"metadata":{"resourceVersion":version},"data":changes}),
                ),
                vec![
                    "patch",
                    route,
                    "-n",
                    AUTH,
                    "--type=merge",
                    "--patch-file=/dev/stdin",
                ],
            )
        } else {
            (
                serde_json::to_vec(
                    &serde_json::json!({"apiVersion":"v1","kind":kind,"metadata":{"name":name,"namespace":AUTH},"data":after}),
                ),
                vec!["create", "-n", AUTH, "-f", "-"],
            )
        };
        args.extend(["-o", "json"]);
        let body = Zeroizing::new(body.map_err(|_| Failure::protocol())?);
        let response = self.call(&args, &body, LIMIT)?;
        decode_resource(object, &response).map(|resource| resource.version)
    }

    fn rollout(
        &self,
        versions: &str,
        timeout: Duration,
        started: &mut dyn FnMut(),
    ) -> Result<(), Failure> {
        let before = deployment(self)?;
        if before
            .pointer("/spec/template/metadata/annotations")
            .and_then(|annotations| annotations.get(RECONCILED))
            .and_then(serde_json::Value::as_str)
            != Some(versions)
        {
            let version = before
                .pointer("/metadata/resourceVersion")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(Failure::protocol)?;
            let body = serde_json::to_vec(&serde_json::json!({
                "metadata": {"resourceVersion": version},
                "spec": {"template": {"metadata": {"annotations": {RECONCILED: versions}}}}
            }))
            .map_err(|_| Failure::protocol())?;
            self.call(
                &[
                    "patch",
                    DEPLOYMENT,
                    "-n",
                    AUTH,
                    "--type=merge",
                    "--patch-file=/dev/stdin",
                ],
                &body,
                LIMIT,
            )?;
            started();
        }
        let seconds = format!("--timeout={}s", timeout.as_secs());
        self.call(
            &["rollout", "status", DEPLOYMENT, "-n", AUTH, &seconds],
            &[],
            timeout.saturating_add(Duration::from_secs(5)),
        )?;
        let after = deployment(self)?;
        if after
            .pointer("/spec/template/metadata/annotations")
            .and_then(|annotations| annotations.get(RECONCILED))
            .and_then(serde_json::Value::as_str)
            != Some(versions)
        {
            return Err(Failure::new(
                Code::Conflict,
                "Identity rolled out a newer configuration.",
            ));
        }
        Ok(())
    }
}

fn decode_resource(object: Object, bytes: &[u8]) -> Result<Versioned, Failure> {
    let (_, kind, name) = object.properties();
    let item: Resource = serde_json::from_slice(bytes).map_err(|_| Failure::protocol())?;
    if item.api_version != "v1"
        || item.kind != kind
        || item.metadata.name != name
        || item.metadata.namespace != AUTH
        || item
            .metadata
            .resource_version
            .as_deref()
            .is_none_or(str::is_empty)
        || (matches!(object, Object::Secret) && item.secret_type.as_deref() != Some("Opaque"))
    {
        return Err(Failure::protocol());
    }
    Ok(Versioned {
        version: item.metadata.resource_version,
        data: item.data,
    })
}

pub(super) fn deployment(client: &Client<'_, impl Executor>) -> Result<serde_json::Value, Failure> {
    let bytes = client
        .get(AUTH, DEPLOYMENT)?
        .ok_or_else(|| Failure::new(Code::Missing, "The identity deployment is missing."))?;
    let deployment: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| Failure::protocol())?;
    if deployment
        .pointer("/metadata/name")
        .and_then(serde_json::Value::as_str)
        != Some("identity")
        || deployment
            .pointer("/metadata/namespace")
            .and_then(serde_json::Value::as_str)
            != Some(AUTH)
    {
        return Err(Failure::protocol());
    }
    Ok(deployment)
}

pub(super) fn read_value(
    client: &Client<'_, impl Executor>,
    key: &str,
) -> Result<Option<String>, Failure> {
    client.allow("get", "configmaps/identity-config", AUTH)?;
    Ok(client.read(Object::Config)?.data.remove(key))
}

/// Whether `identity-secrets` holds `key`; only key names are inspected.
#[implements("FR-097-AC-6")]
pub(super) fn secret_declares(
    client: &Client<'_, impl Executor>,
    key: &str,
) -> Result<bool, Failure> {
    client.allow("get", "secrets/identity-secrets", AUTH)?;
    Ok(client.read(Object::Secret)?.data.contains_key(key))
}

/// The single container declaring both identity settings sources, under its own name.
#[implements("FR-097-AC-5", "FR-103-AC-7")]
pub(super) fn identity_container(
    deployment: &serde_json::Value,
) -> Option<(&str, &serde_json::Value)> {
    let containers = deployment
        .pointer("/spec/template/spec/containers")?
        .as_array()?
        .as_slice();
    settings_container(containers)
}

fn settings_container(containers: &[serde_json::Value]) -> Option<(&str, &serde_json::Value)> {
    let mut matches = containers
        .iter()
        .filter(|container| has_settings_bindings(container));
    let container = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let name = container.get("name")?.as_str()?;
    (!name.is_empty()).then_some((name, container))
}

fn require_settings_bindings(deployment: &serde_json::Value) -> Result<(), Failure> {
    identity_container(deployment).map(|_| ()).ok_or_else(|| {
        Failure::new(
            Code::Unavailable,
            "The selected identity deployment does not declare the required settings sources.",
        )
    })
}

fn providers(data: &Values) -> Result<Vec<Provider>, Failure> {
    if let Some(json) = data.get(PROVIDERS) {
        return serde_json::from_str(json).map_err(|_| Failure::protocol());
    }
    let mut rows = BTreeMap::<&str, serde_json::Map<String, serde_json::Value>>::new();
    for (key, value) in data {
        if let Some((id, field)) = key
            .strip_prefix("social.")
            .and_then(|tail| tail.split_once('.'))
        {
            let row = rows.entry(id).or_default();
            row.insert("id".into(), id.into());
            let value = if field == "scopes" {
                serde_json::Value::Array(
                    value.split(',').map(|scope| scope.trim().into()).collect(),
                )
            } else {
                value.as_str().into()
            };
            row.insert(field.into(), value);
        }
    }
    rows.into_values()
        .map(|row| {
            serde_json::from_value(serde_json::Value::Object(row)).map_err(|_| Failure::protocol())
        })
        .collect()
}

fn effective_ref(settings: &Values, candidate: &str, secrets: &Values) -> Option<String> {
    settings
        .get(candidate)
        .filter(|key| credential_present(secrets, key))
        .cloned()
}

fn credential_present(secrets: &Values, reference: &str) -> bool {
    secrets.get(reference).is_some_and(|encoded| {
        STANDARD
            .decode(encoded)
            .map(Zeroizing::new)
            .is_ok_and(|value| !value.is_empty())
    })
}

fn credential_input(
    read: impl FnOnce() -> Result<Zeroizing<String>, Failure>,
) -> Result<Zeroizing<String>, Failure> {
    let input = read()?;
    let value = input.trim_end_matches(['\r', '\n']);
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(Failure::invalid(
            "Protected stdin did not provide a valid credential.",
        ));
    }
    Ok(Zeroizing::new(STANDARD.encode(value)))
}

pub(super) fn run(
    request: Request,
    store: &Client<'_, impl Executor>,
    read: impl FnOnce() -> Result<Zeroizing<String>, Failure>,
    events: &mut Events<'_>,
) -> Result<Report, Failure> {
    store.require_elevated()?;
    if let Command::EmailTest(to) = &request.command {
        return email_test(store, to, events);
    }
    run_observed(request, store, read, events)
}

#[implements("FR-103-AC-1")]
fn email_test(
    client: &Client<'_, impl Executor>,
    to: &str,
    events: &mut Events<'_>,
) -> Result<Report, Failure> {
    let target = email_test_target(client)?;
    let body =
        serde_json::to_vec(&serde_json::json!({"to": to})).map_err(|_| Failure::protocol())?;
    let mut forward = PortForward::start(client, &target.pod)?;
    let current = email_test_target(client)?;
    if current != target {
        return Err(Failure::new(
            Code::Conflict,
            "The identity deployment changed before the test email was sent.",
        ));
    }
    let sent = post_test_email(client, forward.address()?, &body);
    events.exchange(ExchangeEffect::TestEmail, &sent);
    sent?;
    forward.stop()?;
    let mut report = Report::new("Test email sent.");
    report.field("Recipient", to);
    Ok(report)
}

#[derive(PartialEq, Eq)]
struct EmailTestTarget {
    pod: String,
    pod_uid: String,
    container: String,
}

fn email_test_target(client: &Client<'_, impl Executor>) -> Result<EmailTestTarget, Failure> {
    client.allow("get", "deployments/identity", AUTH)?;
    client.allow("list", "replicasets", AUTH)?;
    client.allow("list", "pods", AUTH)?;
    let deployment = deployment(client)?;
    require_settings_bindings(&deployment)?;
    let deployment_uid = deployment
        .pointer("/metadata/uid")
        .and_then(serde_json::Value::as_str)
        .filter(|uid| !uid.is_empty())
        .ok_or_else(Failure::protocol)?;
    let revision = deployment
        .pointer("/metadata/annotations/deployment.kubernetes.io~1revision")
        .and_then(serde_json::Value::as_str)
        .filter(|revision| !revision.is_empty())
        .ok_or_else(Failure::protocol)?;
    let generation = deployment
        .pointer("/metadata/generation")
        .and_then(serde_json::Value::as_i64)
        .filter(|generation| *generation > 0)
        .ok_or_else(Failure::protocol)?;
    let observed_generation = deployment
        .pointer("/status/observedGeneration")
        .and_then(serde_json::Value::as_i64)
        .filter(|observed| *observed > 0)
        .ok_or_else(|| {
            Failure::new(
                Code::Unavailable,
                "The identity deployment has not observed its current generation.",
            )
        })?;
    if observed_generation != generation {
        return Err(Failure::new(
            Code::Unavailable,
            "The identity deployment has not observed its current generation.",
        ));
    }
    let container = identity_container(&deployment)
        .map(|(name, _)| name.to_owned())
        .ok_or_else(|| {
            Failure::new(
                Code::Unavailable,
                "The identity settings container is unavailable.",
            )
        })?;
    let replica_sets = list_items(client, "replicasets")?;
    let mut current = replica_sets.into_iter().filter(|replica_set| {
        replica_set
            .pointer("/metadata/annotations/deployment.kubernetes.io~1revision")
            .and_then(serde_json::Value::as_str)
            == Some(revision)
            && replica_set
                .pointer("/metadata/ownerReferences")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|owners| {
                    owners.iter().any(|owner| {
                        owner.get("kind").and_then(serde_json::Value::as_str) == Some("Deployment")
                            && owner.get("uid").and_then(serde_json::Value::as_str)
                                == Some(deployment_uid)
                    })
                })
            && identity_container(replica_set).is_some_and(|(name, _)| name == container)
    });
    let replica_set = current.next().ok_or_else(|| {
        Failure::new(
            Code::Unavailable,
            "The current identity replica set is unavailable.",
        )
    })?;
    if current.next().is_some() {
        return Err(Failure::protocol());
    }
    let replica_set_uid = replica_set
        .pointer("/metadata/uid")
        .and_then(serde_json::Value::as_str)
        .filter(|uid| !uid.is_empty())
        .ok_or_else(Failure::protocol)?;
    let selected_pod = list_items(client, "pods")?
        .into_iter()
        .filter(|pod| ready_pod_for_replica_set(pod, replica_set_uid, &container))
        .min_by_key(|pod| {
            pod.pointer("/metadata/name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned()
        })
        .ok_or_else(|| {
            Failure::new(
                Code::Unavailable,
                "The current identity pod is unavailable.",
            )
        })?;
    let pod = selected_pod
        .pointer("/metadata/name")
        .and_then(serde_json::Value::as_str)
        .filter(|name| !name.is_empty())
        .ok_or_else(Failure::protocol)?
        .to_owned();
    let pod_uid = selected_pod
        .pointer("/metadata/uid")
        .and_then(serde_json::Value::as_str)
        .filter(|uid| !uid.is_empty())
        .ok_or_else(Failure::protocol)?
        .to_owned();
    client.allow_portforward()?;
    Ok(EmailTestTarget {
        pod,
        pod_uid,
        container,
    })
}

fn list_items(
    client: &Client<'_, impl Executor>,
    resource: &str,
) -> Result<Vec<serde_json::Value>, Failure> {
    let bytes = client.call(&["get", resource, "-n", AUTH, "-o", "json"], &[], LIMIT)?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| Failure::protocol())?;
    value
        .get("items")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .ok_or_else(Failure::protocol)
}

fn ready_pod_for_replica_set(
    pod: &serde_json::Value,
    replica_set_uid: &str,
    container: &str,
) -> bool {
    pod.pointer("/metadata/ownerReferences")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|owners| {
            owners.iter().any(|owner| {
                owner.get("kind").and_then(serde_json::Value::as_str) == Some("ReplicaSet")
                    && owner.get("uid").and_then(serde_json::Value::as_str) == Some(replica_set_uid)
            })
        })
        && pod
            .pointer("/status/phase")
            .and_then(serde_json::Value::as_str)
            == Some("Running")
        && pod
            .pointer("/status/conditions")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|conditions| {
                conditions.iter().any(|condition| {
                    condition.get("type").and_then(serde_json::Value::as_str) == Some("Ready")
                        && condition.get("status").and_then(serde_json::Value::as_str)
                            == Some("True")
                })
            })
        && pod
            .pointer("/spec/containers")
            .and_then(serde_json::Value::as_array)
            .and_then(|containers| settings_container(containers))
            .is_some_and(|(name, _)| name == container)
        && pod
            .pointer("/status/containerStatuses")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|statuses| {
                statuses.iter().any(|status| {
                    status.get("name").and_then(serde_json::Value::as_str) == Some(container)
                        && status.get("ready").and_then(serde_json::Value::as_bool) == Some(true)
                })
            })
}

fn has_settings_bindings(container: &serde_json::Value) -> bool {
    container
        .get("envFrom")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|sources| {
            [
                ("/configMapRef/name", "identity-config"),
                ("/secretRef/name", "identity-secrets"),
            ]
            .into_iter()
            .all(|(path, expected)| {
                sources.iter().any(|source| {
                    source.pointer(path).and_then(serde_json::Value::as_str) == Some(expected)
                })
            })
        })
}

struct PortForward {
    child: Box<dyn process_wrap::std::ChildWrapper>,
    address: Option<SocketAddr>,
    ready: Receiver<Option<SocketAddr>>,
    reader: Option<JoinHandle<()>>,
}

impl PortForward {
    fn start(client: &Client<'_, impl Executor>, pod: &str) -> Result<Self, Failure> {
        let kubeconfig = client.context().kubeconfig().as_os_str();
        let context = client.context().name();
        let args = [
            "--kubeconfig".to_owned(),
            kubeconfig.to_string_lossy().into_owned(),
            "--context".to_owned(),
            context.to_owned(),
            "port-forward".to_owned(),
            "--address=127.0.0.1".to_owned(),
            "--pod-running-timeout=10s".to_owned(),
            "-n".to_owned(),
            AUTH.to_owned(),
            format!("pod/{pod}"),
            ":8000".to_owned(),
        ];
        let command = CommandWrap::with_new("kubectl", |command| {
            command
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
        });
        Self::spawn(client, command)
    }

    fn spawn(client: &Client<'_, impl Executor>, command: CommandWrap) -> Result<Self, Failure> {
        let mut command = command;
        let (send_ready, ready) = mpsc::sync_channel(1);
        #[cfg(unix)]
        command.wrap(ProcessGroup::leader());
        #[cfg(windows)]
        command.wrap(JobObject);
        let mut child = command.spawn().map_err(|_| {
            Failure::new(
                Code::Failed,
                "Could not start the local identity port-forward.",
            )
        })?;
        let mut stdout = child.stdout().take().ok_or_else(|| {
            Failure::new(
                Code::Failed,
                "The local identity port-forward did not provide its address.",
            )
        })?;
        let reader = std::thread::spawn(move || {
            let address = read_forward_address(&mut stdout);
            let _ = send_ready.send(address);
            let _ = io::copy(&mut stdout, &mut io::sink());
        });
        let mut forward = Self {
            child,
            address: None,
            ready,
            reader: Some(reader),
        };
        forward.wait_ready(client)?;
        Ok(forward)
    }

    fn wait_ready(&mut self, client: &Client<'_, impl Executor>) -> Result<(), Failure> {
        let deadline = Instant::now() + FORWARD_LIMIT;
        loop {
            client.executor().check_cancelled().map_err(Failure::from)?;
            if self
                .child
                .try_wait()
                .map_err(|_| Failure::new(Code::Failed, "The local identity port-forward failed."))?
                .is_some()
            {
                return Err(Failure::new(
                    Code::Failed,
                    "The local identity port-forward failed.",
                ));
            }
            match self.ready.try_recv() {
                Ok(Some(address)) => {
                    if address.ip().is_loopback() && address.port() != 0 {
                        self.address = Some(address);
                        return Ok(());
                    }
                    return Err(Failure::new(
                        Code::Failed,
                        "The local identity port-forward selected an invalid address.",
                    ));
                }
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(Failure::new(
                        Code::Failed,
                        "The local identity port-forward did not provide its address.",
                    ));
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if Instant::now() >= deadline {
                return Err(Failure::new(
                    Code::Failed,
                    "The local identity port-forward did not become ready.",
                ));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn address(&self) -> Result<SocketAddr, Failure> {
        self.address.ok_or_else(Failure::protocol)
    }
}

impl Drop for PortForward {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

impl PortForward {
    fn stop(&mut self) -> Result<(), Failure> {
        let killed = self.child.kill();
        let waited = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        if killed.is_err() || waited.is_err() {
            return Err(Failure::new(
                Code::Failed,
                "Could not stop the local identity port-forward.",
            ));
        }
        Ok(())
    }
}

fn parse_forward_address(line: &str) -> Option<SocketAddr> {
    let line = line.trim_end();
    let start = line.find("Forwarding from ")?;
    let (address, port) = line[start..]
        .strip_prefix("Forwarding from ")?
        .split_once(" -> ")?;
    if port != "8000" {
        return None;
    }
    let address: SocketAddr = address.parse().ok()?;
    (address.ip() == std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)).then_some(address)
}

fn read_forward_address(reader: &mut impl Read) -> Option<SocketAddr> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) | Err(_) => return None,
            Ok(_) if byte[0] == b'\n' => {
                if let Ok(line) = std::str::from_utf8(&line)
                    && let Some(address) = parse_forward_address(line)
                {
                    return Some(address);
                }
                line.clear();
            }
            Ok(_) if line.len() < 4096 => line.push(byte[0]),
            Ok(_) => line.clear(),
        }
    }
}

fn post_test_email(
    client: &Client<'_, impl Executor>,
    address: SocketAddr,
    body: &[u8],
) -> Result<(), Failure> {
    let deadline = Instant::now() + LIMIT;
    let mut stream = loop {
        client.executor().check_cancelled().map_err(Failure::from)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Failure::new(
                Code::Failed,
                "Identity could not send the test email.",
            ));
        }
        match TcpStream::connect_timeout(&address, remaining.min(Duration::from_millis(100))) {
            Ok(stream) => break stream,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(_) => {
                return Err(Failure::new(
                    Code::Failed,
                    "Identity could not send the test email.",
                ));
            }
        }
    };
    stream
        .set_read_timeout(Some(Duration::from_millis(100)))
        .and_then(|()| stream.set_write_timeout(Some(Duration::from_millis(100))))
        .map_err(|_| Failure::new(Code::Failed, "Identity could not send the test email."))?;
    let request = format!(
        "POST /internal/email/test HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    for chunk in [request.as_bytes(), body] {
        let mut written = 0;
        while written < chunk.len() {
            client.executor().check_cancelled().map_err(Failure::from)?;
            if Instant::now() >= deadline {
                return Err(Failure::new(
                    Code::Failed,
                    "Identity could not send the test email.",
                ));
            }
            match stream.write(&chunk[written..]) {
                Ok(0) => {
                    return Err(Failure::new(
                        Code::Failed,
                        "Identity could not send the test email.",
                    ));
                }
                Ok(count) => written += count,
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock
                        || error.kind() == io::ErrorKind::TimedOut => {}
                Err(_) => {
                    return Err(Failure::new(
                        Code::Failed,
                        "Identity could not send the test email.",
                    ));
                }
            }
        }
    }
    let mut status_line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        client.executor().check_cancelled().map_err(Failure::from)?;
        if Instant::now() >= deadline {
            return Err(Failure::new(
                Code::Failed,
                "Identity could not send the test email.",
            ));
        }
        match stream.read(&mut byte) {
            Ok(0) => {
                return Err(Failure::new(
                    Code::Failed,
                    "Identity could not send the test email.",
                ));
            }
            Ok(_) => {
                status_line.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
                if status_line.len() > 1024 {
                    return Err(Failure::new(
                        Code::Failed,
                        "Identity could not send the test email.",
                    ));
                }
            }
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::TimedOut => {}
            Err(_) => {
                return Err(Failure::new(
                    Code::Failed,
                    "Identity could not send the test email.",
                ));
            }
        }
    }
    if !successful_http_status_line(&status_line) {
        return Err(Failure::new(
            Code::Failed,
            "Identity could not send the test email.",
        ));
    }
    Ok(())
}

fn successful_http_status_line(line: &[u8]) -> bool {
    let Some(line) = line.strip_suffix(b"\r\n") else {
        return false;
    };
    let Some(version_end) = line.iter().position(|byte| *byte == b' ') else {
        return false;
    };
    if !matches!(&line[..version_end], b"HTTP/1.0" | b"HTTP/1.1") {
        return false;
    }
    let status_and_reason = &line[version_end + 1..];
    let Some(status_end) = status_and_reason.iter().position(|byte| *byte == b' ') else {
        return false;
    };
    let status = &status_and_reason[..status_end];
    if status.len() != 3 || !status.iter().all(u8::is_ascii_digit) {
        return false;
    }
    let status = (status[0] - b'0') as u16 * 100
        + (status[1] - b'0') as u16 * 10
        + (status[2] - b'0') as u16;
    (200..300).contains(&status)
}

#[cfg(test)]
fn run_with(
    request: Request,
    store: &impl Store,
    read: impl FnOnce() -> Result<Zeroizing<String>, Failure>,
) -> Result<Report, Failure> {
    run_observed(request, store, read, &mut Events::new(&mut |_| {}))
}

#[implements(
    "FR-103-AC-1",
    "FR-103-AC-2",
    "FR-103-AC-3",
    "FR-103-AC-4",
    "FR-103-AC-5",
    "FR-103-AC-6",
    "FR-207-AC-2",
    "FR-207-AC-4",
    "FR-207-AC-5"
)]
fn run_observed(
    request: Request,
    store: &impl Store,
    read: impl FnOnce() -> Result<Zeroizing<String>, Failure>,
    events: &mut Events<'_>,
) -> Result<Report, Failure> {
    let mutates = request.mutates();
    let credentials = matches!(
        request.command,
        Command::EmailEnable(_) | Command::SocialAdd(_, _) | Command::SocialShow(_)
    );
    store.preflight(mutates, credentials)?;
    let before = store.read(Object::Config)?;
    let before_secrets = if credentials {
        store.read(Object::Secret)?
    } else {
        Versioned::default()
    };
    if mutates {
        store.admit_write(Object::Config, before.version.is_some())?;
    }
    if matches!(
        request.command,
        Command::EmailEnable(Smtp {
            password_input: true,
            ..
        }) | Command::SocialAdd(_, true)
    ) {
        store.admit_write(Object::Secret, before_secrets.version.is_some())?;
    }
    if mutates {
        events.settings(SettingsStage::Admitted);
    }
    let mut settings = before.data.clone();
    let mut secrets = before_secrets.data.clone();
    let mut reference = None;
    let report = match request.command {
        Command::EmailShow => email_report(&settings),
        Command::EmailTest(_) => return Err(Failure::protocol()),
        Command::ModeShow(setting) => {
            let mut report = Report::new("Identity policy observed.");
            report.field("Mode", setting.read(&settings).unwrap_or("(not set)"));
            report
        }
        Command::SocialList => {
            let mut report = Report::new("Social providers observed.");
            for provider in providers(&settings)? {
                report.field("Provider", provider.id);
            }
            report
        }
        Command::SocialShow(id) => social_report(&id, &settings, &secrets)?,
        Command::EmailEnable(smtp) => {
            let key = enable_email(smtp, &mut settings, &mut secrets, read)?;
            reference = Some(CredentialReference::Smtp(key));
            Report::new("Email delivery enabled.")
        }
        Command::EmailDisable => {
            if RESET.read(&settings) == Some("email") {
                return Err(Failure::new(
                    Code::Policy,
                    "Select another password reset mode before disabling email.",
                ));
            }
            EMAIL.set(&mut settings, "false");
            Report::new("Email delivery disabled.")
        }
        Command::ModeSet(setting, mode) => {
            if setting.0 == RESET.0 && mode == "email" && EMAIL.read(&settings) != Some("true") {
                return Err(Failure::new(
                    Code::Policy,
                    "Enable email before selecting email password resets.",
                ));
            }
            setting.set(&mut settings, mode);
            Report::new("Identity policy updated.")
        }
        Command::SocialAdd(provider, input) => {
            reference = Some(add_social(
                *provider,
                input,
                &mut settings,
                &mut secrets,
                read,
            )?);
            Report::new("Social provider saved.")
        }
        Command::SocialRemove(id) => {
            let mut current = providers(&settings)?;
            current.retain(|provider| provider.id != id);
            set_providers(&mut settings, &current)?;
            let mut report = Report::new("Social provider removed.");
            report.field("Credential cleanup", "deferred");
            report
        }
    };
    if mutates {
        apply_settings(
            store,
            &before,
            &settings,
            CredentialUpdate {
                before: before_secrets,
                desired: &secrets,
                reference,
            },
            request.timeout,
            events,
        )?;
    }
    Ok(report)
}

struct CredentialUpdate<'a> {
    before: Versioned,
    desired: &'a Values,
    reference: Option<CredentialReference>,
}

fn apply_settings(
    store: &impl Store,
    before: &Versioned,
    settings: &Values,
    credential_update: CredentialUpdate<'_>,
    timeout: Duration,
    events: &mut Events<'_>,
) -> Result<(), Failure> {
    let CredentialUpdate {
        before: before_secrets,
        desired: secrets,
        reference,
    } = credential_update;
    let credential_changed = &before_secrets.data != secrets;
    let credential = if let Some(reference) = reference {
        let version = if credential_changed {
            store
                .write(Object::Secret, &before_secrets, secrets)
                .map_err(|error| partial(&error, "Credential write outcome is unresolved."))?
        } else {
            before_secrets.version
        }
        .ok_or_else(Failure::protocol)?;
        if credential_changed {
            events.settings(SettingsStage::SecretWritten);
        }
        let value = secrets.get(reference.key()).ok_or_else(Failure::protocol)?;
        let binding = CredentialBinding {
            reference,
            version,
            value,
        };
        binding.check_secret(store)?;
        Some(binding)
    } else {
        None
    };
    store
        .write(Object::Config, before, settings)
        .map_err(|error| {
            if credential_changed {
                partial(
                    &error,
                    "Credential data was written. The settings update is unresolved.",
                )
            } else {
                error
            }
        })?;
    if &before.data != settings {
        events.settings(SettingsStage::ConfigWritten);
    }
    reconcile(
        store,
        &before.data,
        settings,
        credential.as_ref(),
        timeout,
        events,
    )
}

enum CredentialReference {
    Smtp(String),
    Social { id: String, key: String },
}

impl CredentialReference {
    fn key(&self) -> &str {
        match self {
            Self::Smtp(key) | Self::Social { key, .. } => key,
        }
    }
}

struct CredentialBinding<'a> {
    reference: CredentialReference,
    version: String,
    value: &'a str,
}

impl CredentialBinding<'_> {
    fn check_secret(&self, store: &impl Store) -> Result<(), Failure> {
        let observed = store
            .read(Object::Secret)
            .map_err(|error| partial(&error, "The required credential could not be observed."))?;
        if observed.version.as_deref() != Some(self.version.as_str())
            || observed.data.get(self.reference.key()).map(String::as_str) != Some(self.value)
        {
            return Err(Failure::new(
                Code::Conflict,
                "The required credential or its Secret version changed during reconciliation.",
            ));
        }
        Ok(())
    }

    fn check_reference(&self, config: &Values) -> Result<(), Failure> {
        let matches = match &self.reference {
            CredentialReference::Smtp(key) => config.get(SMTP_REF) == Some(key),
            CredentialReference::Social { id, key } => providers(config)?
                .iter()
                .any(|provider| &provider.id == id && &provider.client_secret_ref == key),
        };
        if matches {
            Ok(())
        } else {
            Err(Failure::new(
                Code::Conflict,
                "The required credential reference changed during reconciliation.",
            ))
        }
    }
}

fn reconcile(
    store: &impl Store,
    before: &Values,
    desired: &Values,
    credential: Option<&CredentialBinding<'_>>,
    timeout: Duration,
    events: &mut Events<'_>,
) -> Result<(), Failure> {
    let observed = store
        .read(Object::Config)
        .map_err(|error| partial(&error, "Settings were submitted. Readback failed."))?;
    check_changes(before, &observed.data, desired)?;
    let secret_version = if let Some(binding) = credential {
        binding.check_reference(&observed.data)?;
        binding.check_secret(store)?;
        &binding.version
    } else {
        "unchanged"
    };
    let versions = format!(
        "{}:{}",
        observed.version.as_deref().unwrap_or("absent"),
        secret_version
    );
    store
        .rollout(&versions, timeout, &mut || {
            events.settings(SettingsStage::RollingOut);
        })
        .map_err(|error| {
            partial(
                &error,
                "Settings were written. Identity rollout is unresolved.",
            )
        })?;
    let final_settings = store.read(Object::Config).map_err(|error| {
        partial(
            &error,
            "The rollout was observed. Final settings readback failed.",
        )
    })?;
    check_changes(before, &final_settings.data, desired)?;
    if let Some(binding) = credential {
        binding.check_reference(&final_settings.data)?;
        binding.check_secret(store)?;
    }
    events.settings(SettingsStage::Settled);
    Ok(())
}

fn partial(error: &Failure, message: &'static str) -> Failure {
    Failure::new(
        match error.code {
            Code::Interrupted | Code::Conflict => error.code,
            _ => Code::Unresolved,
        },
        message,
    )
}

fn check_changes(before: &Values, observed: &Values, after: &Values) -> Result<(), Failure> {
    if before
        .keys()
        .chain(after.keys())
        .all(|key| before.get(key) == after.get(key) || observed.get(key) == after.get(key))
    {
        Ok(())
    } else {
        Err(Failure::new(
            Code::Conflict,
            "Identity settings changed during reconciliation. Credential data was retained.",
        ))
    }
}

fn enable_email(
    smtp: Smtp,
    settings: &mut Values,
    secrets: &mut Values,
    read: impl FnOnce() -> Result<Zeroizing<String>, Failure>,
) -> Result<String, Failure> {
    let reference = if smtp.password_input {
        secrets.insert(SMTP_PASSWORD.into(), credential_input(read)?.to_string());
        SMTP_PASSWORD.to_owned()
    } else {
        effective_ref(settings, SMTP_REF, secrets).ok_or_else(|| {
            Failure::invalid("Supply an SMTP password through --smtp-password-stdin.")
        })?
    };
    EMAIL.set(settings, "true");
    SMTP_HOST.set(settings, smtp.host);
    SMTP_PORT.set(settings, smtp.port.to_string());
    SMTP_USER.set(settings, smtp.user);
    SMTP_FROM.set(settings, smtp.from);
    SMTP_STARTTLS.set(settings, smtp.starttls.to_string());
    settings.insert(SMTP_REF.into(), reference.clone());
    Ok(reference)
}

fn add_social(
    mut provider: Provider,
    input: bool,
    settings: &mut Values,
    secrets: &mut Values,
    read: impl FnOnce() -> Result<Zeroizing<String>, Failure>,
) -> Result<CredentialReference, Failure> {
    let mut current = providers(settings)?;
    let existing = current.iter().find(|entry| entry.id == provider.id);
    if current.iter().any(|entry| {
        entry.id != provider.id
            && (secret_key(&entry.id) == provider.client_secret_ref
                || entry.client_secret_ref == provider.client_secret_ref)
    }) {
        return Err(Failure::new(
            Code::Conflict,
            "The social provider credential key is already in use.",
        ));
    }
    if input {
        secrets.insert(
            provider.client_secret_ref.clone(),
            credential_input(read)?.to_string(),
        );
    } else if let Some(entry) =
        existing.filter(|entry| credential_present(secrets, &entry.client_secret_ref))
    {
        provider
            .client_secret_ref
            .clone_from(&entry.client_secret_ref);
    } else {
        return Err(Failure::invalid(
            "Supply a provider credential through --client-secret-stdin.",
        ));
    }
    let reference = CredentialReference::Social {
        id: provider.id.clone(),
        key: provider.client_secret_ref.clone(),
    };
    current.retain(|entry| entry.id != provider.id);
    current.push(provider);
    set_providers(settings, &current)?;
    Ok(reference)
}

fn social_report(id: &str, settings: &Values, secrets: &Values) -> Result<Report, Failure> {
    let Some(provider) = providers(settings)?
        .into_iter()
        .find(|provider| provider.id == id)
    else {
        return Ok(Report::new("Social provider is absent."));
    };
    let mut result = Report::new("Social provider observed.");
    result.field("Provider", provider.id);
    result.field("Display name", provider.display_name);
    result.field(
        "Type",
        match provider.kind {
            ProviderType::Oidc => "oidc",
            ProviderType::OAuth2 => "oauth2",
        },
    );
    result.field("Client ID", provider.client_id);
    result.field(
        "Client secret",
        if credential_present(secrets, &provider.client_secret_ref) {
            "configured"
        } else {
            "unset"
        },
    );
    for (label, value) in [
        ("Issuer", provider.issuer),
        ("Authorize URL", provider.authorize_url),
        ("Token URL", provider.token_url),
        ("UserInfo URL", provider.userinfo_url),
    ] {
        if let Some(value) = value {
            result.field(label, value);
        }
    }
    result.field("Scopes", provider.scopes.join(", "));
    result.field(
        "Auto-link",
        match provider.auto_link {
            Some(AutoLink::EmailMatch) => "email_match",
            Some(AutoLink::Never) | None => "never",
        },
    );
    Ok(result)
}

fn set_providers(settings: &mut Values, providers: &[Provider]) -> Result<(), Failure> {
    settings.retain(|key, _| !key.starts_with("social."));
    SOCIAL.set(settings, (!providers.is_empty()).to_string());
    if providers.is_empty() {
        settings.remove(PROVIDERS);
    } else {
        settings.insert(
            PROVIDERS.into(),
            serde_json::to_string(providers).map_err(|_| Failure::protocol())?,
        );
    }
    Ok(())
}

fn email_report(settings: &Values) -> Report {
    let mut report = Report::new("Email settings observed.");
    for (label, setting, default) in [
        ("Enabled", EMAIL, "false"),
        ("SMTP host", SMTP_HOST, "(not set)"),
        ("SMTP port", SMTP_PORT, "(not set)"),
        ("SMTP username", SMTP_USER, "(not set)"),
        ("From", SMTP_FROM, "(not set)"),
        ("STARTTLS", SMTP_STARTTLS, "true"),
    ] {
        report.field(label, setting.read(settings).unwrap_or(default));
    }
    report
}

#[cfg(test)]
mod tests {
    mod lifecycle;
    use std::cell::{Cell, RefCell};
    use std::net::TcpListener;

    use ix_trace_rs::trace;

    use super::*;

    #[test]
    #[trace("FR-103-AC-7")]
    fn settings_admit_the_released_container_by_its_declared_sources() {
        let sources = serde_json::json!([
            {"configMapRef":{"name":"identity-config"}},
            {"secretRef":{"name":"identity-secrets"}}
        ]);
        let declaring = serde_json::json!({"name":"fastapi","envFrom":sources});
        let sidecar = serde_json::json!({"name":"identity"});
        let deployment = |containers: serde_json::Value| serde_json::json!({"spec":{"template":{"spec":{"containers":containers}}}});
        let released = deployment(serde_json::json!([sidecar, declaring]));
        assert!(require_settings_bindings(&released).is_ok());
        assert_eq!(
            identity_container(&released).map(|(name, _)| name),
            Some("fastapi")
        );
        for containers in [
            serde_json::json!([sidecar]),
            serde_json::json!([declaring, {"name":"second","envFrom":sources}]),
        ] {
            assert_eq!(
                require_settings_bindings(&deployment(containers))
                    .err()
                    .map(|error| error.code),
                Some(Code::Unavailable)
            );
        }
    }

    #[derive(Default)]
    struct Recorded {
        settings: RefCell<Values>,
        secrets: RefCell<Values>,
        config_writes: Cell<u32>,
        secret_writes: Cell<u32>,
        secret_version: Cell<u32>,
        rollouts: Cell<u32>,
        restore_reference: Cell<bool>,
        credential_change: Cell<Option<(ChangeStage, SecretChange)>>,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ChangeStage {
        AfterSecretWrite,
        AfterConfigWrite,
        DuringRollout,
    }

    #[derive(Clone, Copy)]
    enum SecretChange {
        Replace,
        Remove,
    }

    impl Recorded {
        fn interfere(&self, stage: ChangeStage) {
            if let Some((expected, change)) = self.credential_change.get()
                && stage == expected
            {
                match change {
                    SecretChange::Replace => {
                        self.secrets
                            .borrow_mut()
                            .insert(SMTP_PASSWORD.into(), STANDARD.encode("externally replaced"));
                    }
                    SecretChange::Remove => {
                        self.secrets.borrow_mut().remove(SMTP_PASSWORD);
                    }
                }
                self.secret_version.set(self.secret_version.get() + 1);
            }
        }
    }

    impl Store for Recorded {
        fn preflight(&self, _: bool, _: bool) -> Result<(), Failure> {
            Ok(())
        }

        fn admit_write(&self, _: Object, _: bool) -> Result<(), Failure> {
            Ok(())
        }

        fn read(&self, object: Object) -> Result<Versioned, Failure> {
            let (version, data) = match object {
                Object::Config => (self.config_writes.get(), self.settings.borrow()),
                Object::Secret => (self.secret_version.get(), self.secrets.borrow()),
            };
            Ok(Versioned {
                version: Some(version.to_string()),
                data: data.clone(),
            })
        }

        fn write(
            &self,
            object: Object,
            before: &Versioned,
            after: &Values,
        ) -> Result<Option<String>, Failure> {
            if before.data == *after {
                return Ok(before.version.clone());
            }
            match object {
                Object::Config => {
                    self.config_writes.set(self.config_writes.get() + 1);
                    if !self.restore_reference.replace(false) {
                        self.settings.replace(after.clone());
                    }
                    self.interfere(ChangeStage::AfterConfigWrite);
                    Ok(Some(self.config_writes.get().to_string()))
                }
                Object::Secret => {
                    for key in before.data.keys() {
                        assert!(after.contains_key(key));
                    }
                    self.secret_writes.set(self.secret_writes.get() + 1);
                    self.secret_version.set(self.secret_version.get() + 1);
                    self.secrets.replace(after.clone());
                    let published = self.secret_version.get().to_string();
                    self.interfere(ChangeStage::AfterSecretWrite);
                    Ok(Some(published))
                }
            }
        }

        fn rollout(&self, _: &str, _: Duration, started: &mut dyn FnMut()) -> Result<(), Failure> {
            self.rollouts.set(self.rollouts.get() + 1);
            started();
            self.interfere(ChangeStage::DuringRollout);
            Ok(())
        }
    }

    fn request(command: Command) -> Request {
        Request {
            command,
            timeout: Duration::from_secs(120),
        }
    }

    #[test]
    #[trace("FR-103-AC-1")]
    fn email_test_target_uses_current_ready_replica_and_portforward_authority()
    -> Result<(), Failure> {
        use crate::identity::fixture::{Fake, Host};

        let host = Host::new();
        let directory = tempfile::tempdir().map_err(|_| Failure::protocol())?;
        let context = host.context(directory.path()).map_err(Failure::from)?;
        let principal = Fake::elevated();
        let client = Client::with_principals(&host, &context, &principal);
        client.require_elevated()?;
        let target = email_test_target(&client)?;
        assert_eq!(target.pod, "identity-3-current");
        assert!(
            host.log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .any(|line| line.contains("--subresource=portforward"))
        );
        Ok(())
    }

    #[test]
    #[trace("FR-103-AC-1")]
    fn email_test_rejects_the_operator_principal_before_exec() -> Result<(), Failure> {
        use crate::identity::fixture::{Fake, Host};

        let host = Host::new();
        let directory = tempfile::tempdir().map_err(|_| Failure::protocol())?;
        let context = host.context(directory.path()).map_err(Failure::from)?;
        let principal = Fake::operator();
        let client = Client::with_principals(&host, &context, &principal);
        let result = run(
            request(Command::EmailTest("person@example.test".into())),
            &client,
            || Err(Failure::protocol()),
            &mut Events::new(&mut |_| {}),
        );
        assert_eq!(result.err().map(|error| error.code), Some(Code::Denied));
        let log = host
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            !log.iter()
                .any(|line| line.contains("get deployment/identity"))
        );
        Ok(())
    }

    #[test]
    #[trace("FR-103-AC-1")]
    fn email_test_refuses_missing_or_ambiguous_current_targets() -> Result<(), Failure> {
        use crate::identity::fixture::{Fake, Host};

        let old_pod = serde_json::json!({
            "metadata":{"name":"identity-old","uid":"identity-old-pod-uid","ownerReferences":[{"kind":"ReplicaSet","uid":"old-rs-uid"}]},
            "spec":{"containers":[{"name":"fastapi"}]},
            "status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}],"containerStatuses":[{"name":"fastapi","ready":true}]}
        });
        let host = Host::new();
        *host
            .pods
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(vec![old_pod]);
        let directory = tempfile::tempdir().map_err(|_| Failure::protocol())?;
        let context = host.context(directory.path()).map_err(Failure::from)?;
        let principal = Fake::elevated();
        let client = Client::with_principals(&host, &context, &principal);
        client.require_elevated()?;
        let error = email_test_target(&client)
            .err()
            .ok_or_else(Failure::protocol)?;
        assert_eq!(error.code, Code::Unavailable);

        let host = Host::new();
        *host
            .deployment_containers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(vec![
            serde_json::json!({"name":"first","envFrom":[{"configMapRef":{"name":"identity-config"}},{"secretRef":{"name":"identity-secrets"}}]}),
            serde_json::json!({"name":"second","envFrom":[{"configMapRef":{"name":"identity-config"}},{"secretRef":{"name":"identity-secrets"}}]}),
        ]);
        let context = host.context(directory.path()).map_err(Failure::from)?;
        let client = Client::with_principals(&host, &context, &principal);
        client.require_elevated()?;
        let error = email_test_target(&client)
            .err()
            .ok_or_else(Failure::protocol)?;
        assert_eq!(error.code, Code::Unavailable);
        assert!(
            !host
                .log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .any(|line| line.contains("get replicasets"))
        );
        Ok(())
    }

    #[test]
    #[trace("FR-103-AC-1")]
    fn email_test_requires_observed_generation_and_pod_settings_bindings() -> Result<(), Failure> {
        use crate::identity::fixture::{Fake, Host};

        let host = Host::new();
        *host
            .observed_generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(6);
        let directory = tempfile::tempdir().map_err(|_| Failure::protocol())?;
        let context = host.context(directory.path()).map_err(Failure::from)?;
        let principal = Fake::elevated();
        let client = Client::with_principals(&host, &context, &principal);
        let error = email_test_target(&client)
            .err()
            .ok_or_else(Failure::protocol)?;
        assert_eq!(error.code, Code::Unavailable);
        assert!(
            !host
                .log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .any(|line| line.contains("get replicasets"))
        );

        let host = Host::new();
        *host
            .pods
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(vec![serde_json::json!({
            "metadata":{"name":"identity-3-current","uid":"identity-current-pod-uid","ownerReferences":[{"kind":"ReplicaSet","uid":"identity-rs-uid"}]},
            "spec":{"containers":[{"name":"fastapi"}]},
            "status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}],"containerStatuses":[{"name":"fastapi","ready":true}]}
        })]);
        let context = host.context(directory.path()).map_err(Failure::from)?;
        let client = Client::with_principals(&host, &context, &principal);
        let error = email_test_target(&client)
            .err()
            .ok_or_else(Failure::protocol)?;
        assert_eq!(error.code, Code::Unavailable);

        let host = Host::new();
        let binding = serde_json::json!([
            {"configMapRef":{"name":"identity-config"}},
            {"secretRef":{"name":"identity-secrets"}}
        ]);
        *host
            .pods
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(vec![serde_json::json!({
            "metadata":{"name":"identity-3-current","uid":"identity-current-pod-uid","ownerReferences":[{"kind":"ReplicaSet","uid":"identity-rs-uid"}]},
            "spec":{"containers":[{"name":"fastapi","envFrom":binding},{"name":"sidecar","envFrom":binding}]},
            "status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}],"containerStatuses":[{"name":"fastapi","ready":true},{"name":"sidecar","ready":true}]}
        })]);
        let context = host.context(directory.path()).map_err(Failure::from)?;
        let client = Client::with_principals(&host, &context, &principal);
        let error = email_test_target(&client)
            .err()
            .ok_or_else(Failure::protocol)?;
        assert_eq!(error.code, Code::Unavailable);
        Ok(())
    }

    #[test]
    #[trace("FR-103-AC-1")]
    fn email_test_refuses_missing_portforward_authority() -> Result<(), Failure> {
        use crate::identity::fixture::{Fake, Host};

        let host = Host::new();
        *host
            .denied_permission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some("--subresource=portforward".into());
        let directory = tempfile::tempdir().map_err(|_| Failure::protocol())?;
        let context = host.context(directory.path()).map_err(Failure::from)?;
        let principal = Fake::elevated();
        let client = Client::with_principals(&host, &context, &principal);
        client.require_elevated()?;
        let error = email_test_target(&client)
            .err()
            .ok_or_else(Failure::protocol)?;
        assert_eq!(error.code, Code::Denied);
        Ok(())
    }

    fn request_server(
        status: &'static str,
        location: Option<String>,
        response_body: &'static str,
    ) -> Result<
        (
            SocketAddr,
            std::thread::JoinHandle<io::Result<(String, Vec<u8>)>>,
        ),
        io::Error,
    > {
        use std::io::{BufRead as _, BufReader, Read as _, Write as _};

        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let address = listener.local_addr()?;
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept()?;
            let mut reader = BufReader::new(stream.try_clone()?);
            let mut request_line = String::new();
            reader.read_line(&mut request_line)?;
            let mut content_length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line)?;
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    content_length = value.trim().parse().unwrap_or_default();
                }
            }
            let mut body = vec![0; content_length];
            reader.read_exact(&mut body)?;
            let location = location.map_or(String::new(), |value| format!("Location: {value}\r\n"));
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{location}\r\n{response_body}",
                response_body.len()
            );
            stream.write_all(response.as_bytes())?;
            Ok((request_line, body))
        });
        Ok((address, server))
    }

    #[test]
    #[trace("FR-103-AC-1")]
    fn email_test_http_request_is_one_local_json_post_and_does_not_follow_redirects()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::identity::fixture::{Fake, Host};

        let redirected = TcpListener::bind(("127.0.0.1", 0))?;
        redirected.set_nonblocking(true)?;
        let (address, server) = request_server(
            "302 Found",
            Some(format!("http://{}/other", redirected.local_addr()?)),
            "provider diagnostic canary",
        )?;
        let body = br#"{"to":"person@example.test"}"#;
        let host = Host::new();
        let directory = tempfile::tempdir()?;
        let context = host.context(directory.path())?;
        let principal = Fake::elevated();
        let client = Client::with_principals(&host, &context, &principal);
        let error = post_test_email(&client, address, body)
            .err()
            .ok_or("redirect was accepted")?;
        assert_eq!(error.code, Code::Failed);
        assert!(!error.to_string().contains("provider diagnostic canary"));
        let (request_line, received_body) = server.join().map_err(|_| "server panicked")??;
        assert!(request_line.starts_with("POST /internal/email/test HTTP/1.1"));
        assert_eq!(received_body, body);
        assert!(
            matches!(redirected.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        );
        Ok(())
    }

    #[test]
    #[trace("FR-103-AC-1")]
    fn email_test_http_request_accepts_success_status() -> Result<(), Box<dyn std::error::Error>> {
        use crate::identity::fixture::{Fake, Host};

        let (address, server) = request_server("204 No Content", None, "")?;
        let host = Host::new();
        let directory = tempfile::tempdir()?;
        let context = host.context(directory.path())?;
        let principal = Fake::elevated();
        let client = Client::with_principals(&host, &context, &principal);
        post_test_email(&client, address, br#"{"to":"person@example.test"}"#)?;
        let (request_line, body) = server.join().map_err(|_| "server panicked")??;
        assert!(request_line.starts_with("POST /internal/email/test HTTP/1.1"));
        assert_eq!(body, br#"{"to":"person@example.test"}"#);
        Ok(())
    }

    #[test]
    #[trace("FR-103-AC-1")]
    fn email_test_parses_complete_forward_and_http_status_lines() -> Result<(), Failure> {
        let mut output = std::io::Cursor::new(
            b"Starting port forward\nForwarding from 127.0.0.1:40123 -> 8000\nHandling connection for 8000\n",
        );
        assert_eq!(
            read_forward_address(&mut output),
            Some("127.0.0.1:40123".parse().map_err(|_| Failure::protocol())?)
        );
        let mut remaining = String::new();
        output
            .read_to_string(&mut remaining)
            .map_err(|_| Failure::protocol())?;
        assert_eq!(remaining, "Handling connection for 8000\n");

        assert!(successful_http_status_line(b"HTTP/1.1 204 No Content\r\n"));
        assert!(!successful_http_status_line(b"garbage 204 No Content\r\n"));
        assert!(!successful_http_status_line(b"HTTP/1.1 204 No Content"));
        assert!(!successful_http_status_line(b"HTTP/1.1 500 Error\r\n"));
        Ok(())
    }

    #[test]
    #[trace("FR-103-AC-1")]
    fn email_test_http_cancellation_closes_the_pending_response()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::identity::fixture::{Fake, Host};
        use std::io::{BufRead as _, BufReader, Read as _, Write as _};
        use std::sync::atomic::Ordering;

        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let address = listener.local_addr()?;
        let host = Host::new();
        let cancelled = host.cancelled.clone();
        let server = std::thread::spawn(move || -> io::Result<bool> {
            let (mut stream, _) = listener.accept()?;
            let mut reader = BufReader::new(stream.try_clone()?);
            let mut line = String::new();
            reader.read_line(&mut line)?;
            let mut length = 0;
            loop {
                line.clear();
                reader.read_line(&mut line)?;
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap_or_default();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body)?;
            cancelled.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(150));
            stream.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")?;
            let mut byte = [0];
            Ok(matches!(stream.read(&mut byte), Ok(0)))
        });
        let directory = tempfile::tempdir()?;
        let context = host.context(directory.path())?;
        let principal = Fake::elevated();
        let client = Client::with_principals(&host, &context, &principal);
        let error = post_test_email(&client, address, br#"{"to":"person@example.test"}"#)
            .err()
            .ok_or("cancellation was ignored")?;
        assert_eq!(error.code, Code::Interrupted);
        assert!(server.join().map_err(|_| "server panicked")??);
        Ok(())
    }

    #[test]
    #[trace("FR-103-AC-3", "FR-103-AC-4", "FR-103-AC-5")]
    fn reference_restore_race_never_deletes_its_secret() -> Result<(), Failure> {
        let fixture = Recorded::default();
        fixture.settings.borrow_mut().insert(PROVIDERS.into(), r#"[{
            "id":"fixture","display_name":"Fixture","type":"oidc","client_id":"client",
            "issuer":"https://auth.example.test","client_secret_ref":"IDENTITY_SOCIAL_FIXTURE_CLIENT_SECRET"
        }]"#.into());
        fixture
            .settings
            .borrow_mut()
            .insert("UNRELATED".into(), "preserve".into());
        fixture.secrets.borrow_mut().insert(
            secret_key("fixture"),
            STANDARD.encode("synthetic credential"),
        );
        fixture.restore_reference.set(true);
        let operation = || request(Command::SocialRemove("fixture".into()));
        let first = run_with(operation(), &fixture, || Err(Failure::protocol()));
        assert_eq!(first.err().map(|error| error.code), Some(Code::Conflict));
        assert!(fixture.settings.borrow().contains_key(PROVIDERS));
        let report = run_with(operation(), &fixture, || Err(Failure::protocol()))?;
        assert!(!fixture.settings.borrow().contains_key(PROVIDERS));
        assert_eq!(
            fixture
                .settings
                .borrow()
                .get("UNRELATED")
                .map(String::as_str),
            Some("preserve")
        );
        assert_eq!(fixture.secret_writes.get(), 0);
        assert!(
            fixture
                .secrets
                .borrow()
                .contains_key(&secret_key("fixture"))
        );
        assert!(
            report
                .fields
                .iter()
                .any(|(key, value)| *key == "Credential cleanup" && value == "deferred")
        );
        Ok(())
    }

    #[test]
    #[trace("FR-103-AC-1", "FR-103-AC-2", "FR-104-AC-1", "FR-055-AC-2")]
    fn settings_preserve_reset_email_invariants_and_hide_password() -> Result<(), Failure> {
        let fixture = Recorded::default();
        let denied = run_with(request(Command::ModeSet(RESET, "email")), &fixture, || {
            Err(Failure::protocol())
        });
        assert_eq!(denied.err().map(|error| error.code), Some(Code::Policy));
        assert_eq!(fixture.config_writes.get(), 0);
        let credential = "synthetic-smtp";
        run_with(
            request(Command::EmailEnable(Smtp {
                host: "smtp.example.test".into(),
                port: 587,
                user: "smtp".into(),
                from: "sender@example.test".into(),
                starttls: true,
                password_input: true,
            })),
            &fixture,
            || Ok(Zeroizing::new(credential.into())),
        )?;
        let shows = run_with(request(Command::EmailShow), &fixture, || {
            Err(Failure::protocol())
        })?;
        assert!(
            shows
                .fields
                .iter()
                .all(|(_, value)| !value.contains(credential))
        );
        run_with(request(Command::ModeSet(RESET, "email")), &fixture, || {
            Err(Failure::protocol())
        })?;
        let denied = run_with(request(Command::EmailDisable), &fixture, || {
            Err(Failure::protocol())
        });
        assert_eq!(denied.err().map(|error| error.code), Some(Code::Policy));
        assert_eq!(fixture.config_writes.get(), 2);
        assert_eq!(fixture.secret_writes.get(), 1);
        Ok(())
    }

    #[test]
    #[trace("FR-103-AC-6")]
    fn credential_replacement_or_removal_prevents_rollout_success() {
        for (stage, expected_config_writes, expected_rollouts) in [
            (ChangeStage::AfterSecretWrite, 0, 0),
            (ChangeStage::AfterConfigWrite, 1, 0),
            (ChangeStage::DuringRollout, 1, 1),
        ] {
            for change in [SecretChange::Replace, SecretChange::Remove] {
                let fixture = Recorded::default();
                fixture
                    .secrets
                    .borrow_mut()
                    .insert("NEIGHBOR".into(), "untouched".into());
                fixture.credential_change.set(Some((stage, change)));
                let result = run_with(
                    request(Command::EmailEnable(Smtp {
                        host: "fixture.example.test".into(),
                        port: 587,
                        user: "fixture".into(),
                        from: "user@example.test".into(),
                        starttls: true,
                        password_input: true,
                    })),
                    &fixture,
                    || Ok(Zeroizing::new("test-smtp-credential".into())),
                );
                assert_eq!(result.err().map(|error| error.code), Some(Code::Conflict));
                assert_eq!(fixture.config_writes.get(), expected_config_writes);
                assert_eq!(fixture.rollouts.get(), expected_rollouts);
                assert_eq!(
                    fixture.secrets.borrow().get("NEIGHBOR").map(String::as_str),
                    Some("untouched")
                );
            }
        }
    }
}
