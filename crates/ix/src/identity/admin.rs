// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Explicit in-pod administrator recovery and AGE-2349 bootstrap callback.

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ix_cluster::{Context, Error, ErrorCode, Executor, ProtectedCommandResult};
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::kube::{AUTH, Client, SYSTEM};
use super::{Code, Failure, Report, accounts};

const DEPLOYMENT: &str = "deployment/identity";
const SECRET: &str = "secret/admin-bootstrap";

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
    login_url: String,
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
    fn parse(bytes: &[u8]) -> Result<Self, Failure> {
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
        let login_url = url::Url::parse(&result.login_url)
            .ok()
            .filter(|url| {
                url.scheme() == "https"
                    && url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none()
            })
            .ok_or_else(Failure::protocol)?;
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
            login_url,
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

    fn report(&self) -> Report {
        let mut details = Report::new("Administrator credential published.");
        details.field("User ID", &self.user_id);
        details.field("Username", &self.username);
        details.field("Email", &self.email);
        details.field("Temp password", self.password.expose_secret());
        details.field("Expires", self.expires_at.to_string());
        details.field("Log in at", self.login_url.as_str());
        details.field("Secret", "system/admin-bootstrap");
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

#[implements("FR-096-AC-1", "FR-096-AC-3", "FR-097-AC-1", "FR-097-AC-2")]
fn execute(
    client: &Client<'_, impl Executor>,
    menu: Menu,
    selector: Option<&Selector>,
    email: &str,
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
    if result.code == Some(0) {
        return Credential::parse(&result.stdout)
            .map(ExecOutcome::Credential)
            .map_err(|_| unknown());
    }
    let failure = remote_failure(&result);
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

fn preflight(client: &Client<'_, impl Executor>) -> Result<(), Failure> {
    client.allow("get", "deployments/identity", AUTH)?;
    client.allow("list", "pods", AUTH)?;
    client.allow_exec()?;
    client.allow("get", "secrets/admin-bootstrap", SYSTEM)?;
    client.allow("patch", "secrets/admin-bootstrap", SYSTEM)?;
    client.allow("create", "secrets", SYSTEM)?;
    if client.get(AUTH, DEPLOYMENT)?.is_none() {
        return Err(Failure::new(
            Code::Missing,
            "The identity deployment is missing.",
        ));
    }
    Ok(())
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

fn seed(client: &Client<'_, impl Executor>, email: &str) -> Result<Credential, Failure> {
    match execute(client, Menu::Seed, None, email)? {
        ExecOutcome::Credential(credential) => Ok(credential),
        ExecOutcome::AdminExists => {
            let _observed = client.get(SYSTEM, SECRET)?;
            Err(Failure::new(
                Code::Unresolved,
                "An administrator already exists. Bootstrap publication could not be verified. Check known administrator access before using explicit recovery.",
            ))
        }
        ExecOutcome::AdminAbsent => Err(Failure::protocol()),
    }
}

#[implements("FR-097-AC-1", "FR-097-AC-2")]
pub(super) fn recover(
    client: &Client<'_, impl Executor>,
    selector: Option<Selector>,
    domain: &str,
) -> Result<Report, Failure> {
    let address = admin_email(domain)?;
    preflight(client)?;
    let credential = match execute(client, Menu::Recover, selector.as_ref(), &address)? {
        ExecOutcome::Credential(credential) => credential,
        ExecOutcome::AdminAbsent => seed(client, &address)?,
        ExecOutcome::AdminExists => return Err(Failure::protocol()),
    };
    publish_credential(client, &credential)?;
    Ok(credential.report())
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

/// Identity stage for the selected deployment provider's AGE-2349 bootstrap adapter.
#[implements("FR-096-AC-1", "FR-096-AC-2", "FR-096-AC-4")]
pub(super) fn seed_admin(
    executor: &impl Executor,
    context: &Context,
    domain: &str,
) -> Result<(), Error> {
    let client = Client::new(executor, context);
    let operation = || -> Result<(), Failure> {
        let address = admin_email(domain)?;
        preflight(&client)?;
        let credential = seed(&client, &address)?;
        publish_credential(&client, &credential)
    };
    operation().map_err(|failure| {
        Error::new(
            if failure.code == Code::Interrupted {
                ErrorCode::Interrupted
            } else {
                ErrorCode::Failed
            },
            failure.to_string(),
        )
    })
}
