// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Kubernetes operations bound to the lifecycle context.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use clap::ArgMatches;
use ix_cluster::{CommandRequest, Context, ErrorCode, Executor, Program, ProtectedCommandResult};
use ix_secrets::SecretValue;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::principal::{self, OPERATOR, Principals};
use super::{Code, Failure, Report, required, text};

const DEADLINE: Duration = Duration::from_secs(30);
pub(super) const AUTH: &str = "auth";
pub(super) const SYSTEM: &str = "system";

pub(super) struct Client<'a, E> {
    executor: &'a E,
    context: &'a Context,
    principals: &'a dyn Principals,
}

impl<'a, E: Executor> Client<'a, E> {
    pub(super) fn new(executor: &'a E, context: &'a Context) -> Self {
        Self::with_principals(executor, context, context)
    }

    pub(super) const fn with_principals(
        executor: &'a E,
        context: &'a Context,
        principals: &'a dyn Principals,
    ) -> Self {
        Self {
            executor,
            context,
            principals,
        }
    }

    pub(super) const fn executor(&self) -> &'a E {
        self.executor
    }

    pub(super) const fn context(&self) -> &'a Context {
        self.context
    }

    pub(super) const fn principals(&self) -> &'a dyn Principals {
        self.principals
    }

    /// Refuse an elevated route when the selected principal is the operator.
    pub(super) fn require_elevated(&self) -> Result<(), Failure> {
        principal::require_elevated(self.principals.selected()?.as_ref())
    }

    /// Every namespace of the cluster, as the selected principal lists them.
    fn namespaces(&self) -> Result<Vec<String>, Failure> {
        #[derive(Deserialize)]
        struct List {
            items: Vec<Item>,
        }
        #[derive(Deserialize)]
        struct Item {
            metadata: Name,
        }
        #[derive(Deserialize)]
        struct Name {
            name: String,
        }
        let bytes = self.call(&["get", "namespaces", "-o", "json"], &[], DEADLINE)?;
        let list: List = serde_json::from_slice(&bytes).map_err(|_| Failure::protocol())?;
        Ok(list
            .items
            .into_iter()
            .map(|item| item.metadata.name)
            .collect())
    }

    pub(super) fn call(
        &self,
        args: &[&str],
        input: &[u8],
        timeout: Duration,
    ) -> Result<Zeroizing<Vec<u8>>, Failure> {
        self.command(args, input, timeout, |executor, request| {
            let response = executor.execute(request).map_err(Failure::from)?;
            match response.code {
                Some(0) => Ok(Zeroizing::new(response.stdout)),
                _ => Err(Failure::new(
                    Code::Failed,
                    "The selected Kubernetes request failed.",
                )),
            }
        })
    }

    pub(super) fn exec(&self, args: &[&str]) -> Result<ProtectedCommandResult, Failure> {
        self.command(args, &[], DEADLINE, |executor, request| {
            executor.execute_protected(request).map_err(Failure::from)
        })
    }

    fn command<T>(
        &self,
        args: &[&str],
        input: &[u8],
        timeout: Duration,
        send: impl FnOnce(&E, CommandRequest<'_>) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let mut bound = vec![
            OsString::from("--context"),
            OsString::from(self.context.name()),
        ];
        bound.extend(args.iter().map(OsString::from));
        self.executor.check_cancelled().map_err(Failure::from)?;
        send(
            self.executor,
            CommandRequest {
                program: Program::Kubectl,
                args: &bound,
                input,
                docker_host: None,
                kubeconfig: Some(self.context.kubeconfig().as_os_str()),
                timeout,
            },
        )
    }

    pub(super) fn allow(&self, verb: &str, resource: &str, namespace: &str) -> Result<(), Failure> {
        self.access(&["auth", "can-i", verb, resource, "-n", namespace])
    }

    pub(super) fn allow_exec(&self) -> Result<(), Failure> {
        self.access(&[
            "auth",
            "can-i",
            "create",
            "pods",
            "--subresource=exec",
            "-n",
            AUTH,
        ])
    }

    pub(super) fn allow_portforward(&self) -> Result<(), Failure> {
        self.access(&[
            "auth",
            "can-i",
            "create",
            "pods",
            "--subresource=portforward",
            "-n",
            AUTH,
        ])
    }

    fn access(&self, argv: &[&str]) -> Result<(), Failure> {
        let result = self.call(argv, &[], DEADLINE);
        match result {
            Ok(bytes) if bytes.trim_ascii() == b"yes" => Ok(()),
            Err(error) if error.code == Code::Interrupted => Err(error),
            _ => Err(Failure::new(
                Code::Denied,
                "The selected Kubernetes principal lacks the required operation authority.",
            )),
        }
    }

    pub(super) fn get(
        &self,
        namespace: &str,
        resource: &str,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, Failure> {
        let bytes = self.call(
            &[
                "get",
                resource,
                "-n",
                namespace,
                "--ignore-not-found",
                "-o",
                "json",
            ],
            &[],
            DEADLINE,
        )?;
        Ok((!bytes.trim_ascii().is_empty()).then_some(bytes))
    }

    fn verify(&self, token: SecretValue) -> Result<VerifiedOperatorToken, Failure> {
        self.executor.check_cancelled().map_err(Failure::from)?;
        let candidate = self.principals.bearer(token.expose_secret())?;
        if principal::subject(candidate.as_ref())? != OPERATOR {
            return Err(Failure::new(
                Code::Denied,
                "The candidate credential is not the operator principal.",
            ));
        }
        let namespaces = self.namespaces()?;
        self.executor.check_cancelled().map_err(Failure::from)?;
        principal::verify_profile(candidate.as_ref(), &namespaces)?;
        self.executor.check_cancelled().map_err(Failure::from)?;
        Ok(VerifiedOperatorToken(token))
    }
}

impl From<ix_cluster::Error> for Failure {
    fn from(error: ix_cluster::Error) -> Self {
        match error.code() {
            ErrorCode::Interrupted => Failure::new(
                Code::Interrupted,
                "The local identity operation was interrupted.",
            ),
            ErrorCode::ApiDenied => Failure::new(
                Code::Denied,
                "The bound Kubernetes API denied identity verification.",
            ),
            ErrorCode::Target | ErrorCode::ApiAuthUnsupported => Failure::new(
                Code::Denied,
                "Kubernetes identity could not be verified for the selected target.",
            ),
            _ => Failure::new(
                Code::Failed,
                "The selected Kubernetes provider did not confirm the requested operation.",
            ),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct TokenObject {
    api_version: String,
    kind: String,
    #[serde(rename = "type")]
    secret_type: String,
    metadata: ObjectMetadata,
    data: TokenData,
    #[serde(default, rename = "immutable")]
    _immutable: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct ObjectMetadata {
    pub(super) name: String,
    pub(super) namespace: String,
    #[serde(default)]
    pub(super) annotations: std::collections::BTreeMap<String, String>,
    #[serde(default, rename = "uid")]
    _uid: Option<String>,
    #[serde(default, rename = "labels")]
    _labels: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub(super) resource_version: Option<String>,
    #[serde(default, rename = "creationTimestamp")]
    _creation_timestamp: Option<String>,
    #[serde(default, rename = "managedFields")]
    _managed_fields: Vec<serde_json::Value>,
    #[serde(default, rename = "ownerReferences")]
    _owner_references: Vec<serde_json::Value>,
    #[serde(default, rename = "generation")]
    _generation: Option<u64>,
    #[serde(default, rename = "finalizers")]
    _finalizers: Vec<String>,
    #[serde(default, rename = "deletionTimestamp")]
    _deletion_timestamp: Option<String>,
    #[serde(default, rename = "deletionGracePeriodSeconds")]
    _deletion_grace_period_seconds: Option<u64>,
    #[serde(default, rename = "generateName")]
    _generate_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct TokenData {
    token: String,
    #[serde(default, rename = "ca.crt")]
    _ca: Option<String>,
    #[serde(default, rename = "namespace")]
    _namespace: Option<String>,
}

fn operator_token(bytes: &[u8]) -> Result<SecretValue, Failure> {
    let object: TokenObject = serde_json::from_slice(bytes).map_err(|_| Failure::protocol())?;
    if object.api_version != "v1"
        || object.kind != "Secret"
        || object.secret_type != "kubernetes.io/service-account-token"
        || object.metadata.name != "ix-cli-admin-token"
        || object.metadata.namespace != SYSTEM
        || object
            .metadata
            .annotations
            .get("kubernetes.io/service-account.name")
            .map(String::as_str)
            != Some("ix-cli-admin")
    {
        return Err(Failure::protocol());
    }
    let encoded = Zeroizing::new(object.data.token);
    let decoded = STANDARD
        .decode(&*encoded)
        .map(Zeroizing::new)
        .map_err(|_| Failure::protocol())?;
    let token = std::str::from_utf8(&decoded)
        .ok()
        .filter(|value| {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/=".contains(&byte))
        })
        .ok_or_else(Failure::protocol)?;
    Ok(SecretValue::new(token))
}

struct VerifiedOperatorToken(SecretValue);

pub(super) struct Issue {
    path: PathBuf,
    context_name: String,
    force: bool,
}

impl Issue {
    pub(super) fn parse(args: &ArgMatches) -> Result<Self, Failure> {
        Self::new(
            PathBuf::from(required(args, "output")?),
            text(args, "context-name").unwrap_or("ix-local"),
            args.get_flag("force"),
        )
    }

    /// An issuance that replaces an existing file at `path`, as a rotation needs it.
    pub(super) fn replacing(path: PathBuf) -> Result<Self, Failure> {
        Self::new(path, "ix-local", true)
    }

    fn new(path: PathBuf, context_name: &str, force: bool) -> Result<Self, Failure> {
        if path.file_name().is_none() {
            return Err(Failure::invalid(
                "Choose a file as the kubeconfig destination.",
            ));
        }
        Ok(Self {
            path,
            context_name: super::accounts::label(context_name)?,
            force,
        })
    }

    /// Resolve the folder and the file, and refuse a file that must not be replaced.
    pub(super) fn destination(&self) -> Result<(PathBuf, PathBuf), Failure> {
        if cfg!(not(unix)) {
            return Err(unsupported());
        }
        let parent = self
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let folder = parent
            .canonicalize()
            .map_err(|_| Failure::invalid("The kubeconfig output directory is unavailable."))?;
        let filename = self
            .path
            .file_name()
            .ok_or_else(|| Failure::invalid("Choose a kubeconfig output file."))?;
        let output = folder.join(filename);
        inspect_destination(&output, self.force)?;
        Ok((folder, output))
    }

    #[implements(
        "FR-102-AC-1",
        "FR-102-AC-2",
        "FR-102-AC-3",
        "FR-102-AC-4",
        "FR-150-AC-6"
    )]
    pub(super) fn issue(self, client: &Client<'_, impl Executor>) -> Result<Report, Failure> {
        client.require_elevated()?;
        let (folder, output) = self.destination()?;
        client.allow("get", "secrets/ix-cli-admin-token", SYSTEM)?;
        let bytes = client
            .get(SYSTEM, "secret/ix-cli-admin-token")?
            .ok_or_else(|| Failure::new(Code::Missing, "The operator token Secret is missing."))?;
        let token = client.verify(operator_token(&bytes)?)?;
        let data = encode_kubeconfig(client.context, &self.context_name, &token)?;
        client.executor.check_cancelled()?;
        let durable = publish(&output, &folder, &data, self.force)?;
        let mut report =
            Report::new("Operator kubeconfig written. Select this file with KUBECONFIG.");
        report.field("Destination", output.display().to_string());
        if !durable {
            report.status = Some(Failure::new(
                Code::Unresolved,
                "The operator kubeconfig was published, but directory durability could not be confirmed.",
            ));
            report.summary = "Operator kubeconfig published with unconfirmed durability.";
        }
        Ok(report)
    }
}

#[derive(Serialize)]
struct Named<T> {
    name: String,
    #[serde(flatten)]
    body: T,
}

#[derive(Serialize)]
struct ClusterBlock<'a> {
    cluster: Server<'a>,
}

#[derive(Serialize)]
struct Server<'a> {
    server: &'a str,
    #[serde(rename = "certificate-authority-data")]
    ca: &'a str,
}

#[derive(Serialize)]
struct ContextBlock<'a> {
    context: Selected<'a>,
}

#[derive(Serialize)]
struct Selected<'a> {
    cluster: &'a str,
    user: &'static str,
}

#[derive(Serialize)]
struct UserBlock<'a> {
    user: Credential<'a>,
}

#[derive(Serialize)]
struct Credential<'a> {
    token: &'a str,
}

#[derive(Serialize)]
struct Kubeconfig<'a> {
    #[serde(rename = "apiVersion")]
    api_version: &'static str,
    kind: &'static str,
    #[serde(rename = "current-context")]
    current: &'a str,
    clusters: [Named<ClusterBlock<'a>>; 1],
    contexts: [Named<ContextBlock<'a>>; 1],
    users: [Named<UserBlock<'a>>; 1],
}

fn encode_kubeconfig(
    context: &Context,
    name: &str,
    token: &VerifiedOperatorToken,
) -> Result<Zeroizing<Vec<u8>>, Failure> {
    serde_json::to_vec_pretty(&Kubeconfig {
        api_version: "v1",
        kind: "Config",
        current: name,
        clusters: [Named {
            name: context.cluster_name().into(),
            body: ClusterBlock {
                cluster: Server {
                    server: context.server(),
                    ca: context.ca_data(),
                },
            },
        }],
        contexts: [Named {
            name: name.into(),
            body: ContextBlock {
                context: Selected {
                    cluster: context.cluster_name(),
                    user: "ix-cli-admin",
                },
            },
        }],
        users: [Named {
            name: "ix-cli-admin".into(),
            body: UserBlock {
                user: Credential {
                    token: token.0.expose_secret(),
                },
            },
        }],
    })
    .map(Zeroizing::new)
    .map_err(|_| Failure::protocol())
}

fn inspect_destination(output: &Path, force: bool) -> Result<(), Failure> {
    match output.symlink_metadata() {
        Ok(metadata) if force && metadata.is_file() => Ok(()),
        Ok(_) => Err(Failure::new(
            Code::Conflict,
            "The kubeconfig destination exists or is an unsafe file type.",
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(Failure::new(
            Code::Failed,
            "Could not inspect the kubeconfig destination.",
        )),
    }
}

#[cfg(unix)]
fn publish(output: &Path, folder: &Path, bytes: &[u8], force: bool) -> Result<bool, Failure> {
    use std::fs::File;
    use std::os::unix::fs::PermissionsExt as _;

    let before = || {
        Failure::new(
            Code::Failed,
            "Could not stage the owner-only operator kubeconfig.",
        )
    };
    let mut stage = tempfile::NamedTempFile::new_in(folder).map_err(|_| before())?;
    stage
        .as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(|_| before())?;
    stage.write_all(bytes).map_err(|_| before())?;
    stage.as_file().sync_all().map_err(|_| before())?;
    inspect_destination(output, force)?;
    let result = if force {
        stage.persist(output)
    } else {
        stage.persist_noclobber(output)
    };
    result.map_err(|error| {
        if error.error.kind() == std::io::ErrorKind::AlreadyExists {
            Failure::new(Code::Conflict, "The kubeconfig destination already exists.")
        } else {
            before()
        }
    })?;
    Ok(File::open(folder)
        .and_then(|directory| directory.sync_all())
        .is_ok())
}

fn unsupported() -> Failure {
    Failure::new(
        Code::Unavailable,
        "Owner-only operator kubeconfig publication requires Unix.",
    )
}

#[cfg(not(unix))]
fn publish(_output: &Path, _folder: &Path, _bytes: &[u8], _force: bool) -> Result<bool, Failure> {
    Err(unsupported())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use ix_trace_rs::trace;

    use super::*;

    #[test]
    #[trace("FR-102-AC-2", "FR-102-AC-3", "FR-055-AC-2")]
    fn kubeconfig_publication_is_owner_only_and_no_clobber()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let output = directory.path().join("issued");
        publish(&output, directory.path(), b"first", false)?;
        assert_eq!(output.metadata()?.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            publish(&output, directory.path(), b"second", false)
                .err()
                .map(|error| error.code),
            Some(Code::Conflict)
        );
        assert_eq!(std::fs::read(&output)?, b"first");
        let link = directory.path().join("alias");
        symlink(&output, &link)?;
        assert_eq!(
            publish(&link, directory.path(), b"second", true)
                .err()
                .map(|error| error.code),
            Some(Code::Conflict)
        );
        assert_eq!(std::fs::read(&output)?, b"first");
        publish(&output, directory.path(), b"replacement", true)?;
        assert_eq!(std::fs::read(&output)?, b"replacement");
        assert_eq!(output.metadata()?.permissions().mode() & 0o777, 0o600);
        Ok(())
    }

    #[test]
    #[trace("FR-102-AC-2")]
    fn operator_secret_shape_and_encoding_are_checked() -> Result<(), Box<dyn std::error::Error>> {
        let make = |name: &str, token: &str| {
            serde_json::to_vec(&serde_json::json!({
                "apiVersion":"v1","kind":"Secret","type":"kubernetes.io/service-account-token",
                "metadata":{"name":"ix-cli-admin-token","namespace":"system","annotations":{"kubernetes.io/service-account.name":name}},
                "data":{"token":token}
            }))
        };
        let valid = make("ix-cli-admin", &STANDARD.encode("synthetic-token"))?;
        assert_eq!(operator_token(&valid)?.expose_secret(), "synthetic-token");
        assert!(operator_token(&make("foreign", &STANDARD.encode("synthetic-token"))?).is_err());
        assert!(operator_token(&make("ix-cli-admin", "***")?).is_err());
        Ok(())
    }
}

#[cfg(all(test, unix))]
#[path = "kube_profile_tests.rs"]
pub(super) mod profile_tests;
