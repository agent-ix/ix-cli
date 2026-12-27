// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Replacement of the operator `ServiceAccount`, which revokes every operator token (FR-045).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use clap::ArgMatches;
use ix_cluster::{ApiMethod, ApiRequest, Executor, KubernetesApi};
use ix_trace_rs::implements;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::kube::{Client, Issue, SYSTEM};
use super::principal::{Reply, exchange};
use super::{Code, Failure, Report, text};

const ACCOUNT: &str = "ix-cli-admin";
const TOKEN: &str = "ix-cli-admin-token";
const TOKEN_TYPE: &str = "kubernetes.io/service-account-token";
/// Written by the token controller, except for the account name that a new Secret must give.
const CONTROLLER_PREFIX: &str = "kubernetes.io/";
const ACCOUNT_NAME: &str = "kubernetes.io/service-account.name";
const ACCOUNT_UID: &str = "kubernetes.io/service-account.uid";
const ACCOUNTS: &str = "/api/v1/namespaces/system/serviceaccounts";
const SECRETS: &str = "/api/v1/namespaces/system/secrets";
/// Limit of each wait for the token controller.
const LIMIT: Duration = Duration::from_secs(30);
const STEP: Duration = Duration::from_millis(250);

pub(super) const QUESTION: &str =
    "This will invalidate ALL outstanding ix-local scoped kubeconfigs. Proceed?";

type Entries = BTreeMap<String, String>;

pub(super) struct Rotate {
    reissue: Option<Issue>,
    force: bool,
}

impl Rotate {
    #[implements("FR-045-AC-7")]
    pub(super) fn parse(args: &ArgMatches) -> Result<Self, Failure> {
        let reissue = match (args.get_flag("reissue"), text(args, "output")) {
            (true, Some(path)) => Some(Issue::replacing(PathBuf::from(path))?),
            (true, None) => {
                return Err(Failure::invalid("--reissue requires --output <path>"));
            }
            (false, Some(_)) => {
                return Err(Failure::invalid("--output requires --reissue"));
            }
            (false, None) => None,
        };
        Ok(Self {
            reissue,
            force: args.get_flag("force"),
        })
    }

    /// Refuse a run that can neither ask nor was told to proceed.
    #[implements("FR-045-AC-6")]
    pub(super) fn require_consent(&self, interactive: bool) -> Result<(), Failure> {
        if self.force || interactive {
            Ok(())
        } else {
            Err(Failure::invalid(
                "Rotation invalidates every operator kubeconfig and cannot ask for confirmation here. Pass --force to proceed.",
            ))
        }
    }

    /// Admit, confirm and perform one rotation. `lease` excludes other lifecycle writes.
    #[implements("FR-045-AC-1", "FR-045-AC-14", "FR-150-AC-6")]
    pub(super) fn run<L, E: From<Failure>>(
        self,
        client: &Client<'_, impl Executor>,
        ask: impl FnOnce(&str) -> Result<bool, Failure>,
        lease: impl FnOnce() -> Result<L, E>,
    ) -> Result<Report, E> {
        client.require_elevated()?;
        for (resource, name) in [("serviceaccounts", ACCOUNT), ("secrets", TOKEN)] {
            let named = format!("{resource}/{name}");
            for (verb, resource) in [
                ("get", named.as_str()),
                ("create", resource),
                ("delete", named.as_str()),
            ] {
                client
                    .allow(verb, resource, SYSTEM)
                    .map_err(|error| match error.code {
                        Code::Denied => forbidden(),
                        _ => error,
                    })?;
            }
        }
        if let Some(issue) = &self.reissue {
            issue.destination()?;
        }
        if !self.force && !ask(QUESTION)? {
            return Ok(Report::new(
                "Cancelled. The operator credential is unchanged.",
            ));
        }
        let _lease = lease()?;
        replace(client)?;
        Ok(report(client, self.reissue))
    }
}

/// Report a completed rotation, also when the kubeconfig after it could not be written.
#[implements("FR-045-AC-3", "FR-045-AC-16")]
fn report(client: &Client<'_, impl Executor>, reissue: Option<Issue>) -> Report {
    let mut report = Report::new(
        "Operator credential replaced. Every earlier operator kubeconfig and token is invalid.",
    );
    let Some(issue) = reissue else {
        report.field(
            "Next",
            "ix local auth kubeconfig issue --output ~/.kube/ix-local.yaml --force",
        );
        return report;
    };
    let failure = match issue.issue(client) {
        Ok(issued) => {
            report.fields.extend(issued.fields);
            issued.status
        }
        Err(error) => Some(error),
    };
    report.status = failure.map(|error| {
        Failure::described(
            Code::ReissueFailed,
            format!(
                "The rotation succeeded and every earlier operator kubeconfig is invalid, but the new kubeconfig is not confirmed: {} Do not rotate again. Run `ix local auth kubeconfig issue --output <path> --force`.",
                error.message
            ),
        )
    });
    report
}

#[derive(Deserialize)]
struct Metadata {
    name: String,
    uid: String,
    #[serde(default)]
    labels: Entries,
    #[serde(default)]
    annotations: Entries,
}

#[derive(Deserialize, Serialize)]
struct PullSecret {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Account {
    metadata: Metadata,
    #[serde(default)]
    image_pull_secrets: Vec<PullSecret>,
    automount_service_account_token: Option<bool>,
}

/// The token Secret without its token.
#[derive(Deserialize)]
struct TokenSecret {
    metadata: Metadata,
    #[serde(rename = "type")]
    secret_type: String,
}

/// An object of which only the identity matters.
#[derive(Deserialize)]
struct Named {
    metadata: Metadata,
}

/// The token Secret with a token that stays in the reply buffer.
#[derive(Deserialize)]
struct Filled<'a> {
    metadata: Metadata,
    #[serde(borrow, default)]
    data: Option<Data<'a>>,
}

#[derive(Deserialize)]
struct Data<'a> {
    #[serde(borrow, default)]
    token: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NewObject<'a> {
    api_version: &'static str,
    kind: &'static str,
    metadata: NewMetadata<'a>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    secret_type: Option<&'static str>,
    #[serde(skip_serializing_if = "<[PullSecret]>::is_empty")]
    image_pull_secrets: &'a [PullSecret],
    #[serde(skip_serializing_if = "Option::is_none")]
    automount_service_account_token: Option<bool>,
}

#[derive(Serialize)]
struct NewMetadata<'a> {
    name: &'static str,
    namespace: &'static str,
    labels: &'a Entries,
    annotations: &'a Entries,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeleteOptions<'a> {
    api_version: &'static str,
    kind: &'static str,
    preconditions: Preconditions<'a>,
}

#[derive(Serialize)]
struct Preconditions<'a> {
    uid: &'a str,
}

fn forbidden() -> Failure {
    Failure::new(
        Code::RotationForbidden,
        "Caller cannot replace `system/ix-cli-admin`. Re-run from an elevated kubeconfig.",
    )
}

fn conflict() -> Failure {
    Failure::new(
        Code::RotationConflict,
        "Another process replaced `system/ix-cli-admin` or its Secret during rotation. Earlier kubeconfigs are already invalid. Check for a running deployment, then rotate again.",
    )
}

fn object_path(collection: &str, name: &str) -> String {
    format!("{collection}/{name}")
}

/// Read the raw reply for one object, or `None` when the API reports it absent.
fn fetch(
    api: &dyn KubernetesApi,
    collection: &str,
    name: &str,
) -> Result<Option<Zeroizing<Vec<u8>>>, Failure> {
    let path = object_path(collection, name);
    match exchange(api, ApiRequest::get(&path), None) {
        Some(Reply { status: 200, body }) => Ok(Some(body)),
        Some(Reply { status: 404, .. }) => Ok(None),
        Some(Reply {
            status: 401 | 403, ..
        }) => Err(forbidden()),
        _ => Err(Failure::new(
            Code::Failed,
            "The Kubernetes API did not return the operator ServiceAccount or its Secret.",
        )),
    }
}

fn read<T: DeserializeOwned>(
    api: &dyn KubernetesApi,
    collection: &str,
    name: &str,
) -> Result<Option<T>, Failure> {
    fetch(api, collection, name)?
        .map(|bytes| serde_json::from_slice(&bytes).map_err(|_| Failure::protocol()))
        .transpose()
}

/// Whether the object with the observed UID is still there.
///
/// An object with another UID, or one where none was observed, belongs to another writer.
fn lingers(
    api: &dyn KubernetesApi,
    collection: &str,
    name: &str,
    observed: Option<&str>,
) -> Result<bool, Failure> {
    match read::<Named>(api, collection, name) {
        Ok(None) => Ok(false),
        Ok(Some(live)) if Some(live.metadata.uid.as_str()) == observed => Ok(true),
        Ok(Some(_)) => Err(conflict()),
        // An unanswered read proves nothing. The caller's deadline bounds the repetition.
        Err(_) => Ok(true),
    }
}

/// Replace the account and its token Secret, and wait for the token of the new account.
#[implements(
    "FR-045-AC-2",
    "FR-045-AC-4",
    "FR-045-AC-10",
    "FR-045-AC-13",
    "FR-045-AC-15"
)]
fn replace(client: &Client<'_, impl Executor>) -> Result<(), Failure> {
    let api = client.principals().selected()?;
    let api = api.as_ref();
    let account: Account = read(api, ACCOUNTS, ACCOUNT)?.ok_or_else(|| {
        Failure::new(
            Code::NotProvisioned,
            "The operator ServiceAccount was never provisioned or a rotation was interrupted. Restore it with `helm upgrade auth <chart> -n auth --reuse-values` and the chart version of the release, then rotate again.",
        )
    })?;
    let secret: Option<TokenSecret> = read(api, SECRETS, TOKEN)?;
    if account.metadata.name != ACCOUNT {
        return Err(Failure::protocol());
    }
    if secret.as_ref().is_some_and(|secret| {
        secret.secret_type != TOKEN_TYPE
            || secret
                .metadata
                .annotations
                .get(ACCOUNT_NAME)
                .map(String::as_str)
                != Some(ACCOUNT)
    }) {
        return Err(Failure::new(
            Code::Conflict,
            "`system/ix-cli-admin-token` is not the token Secret of `system/ix-cli-admin`. Nothing was changed.",
        ));
    }
    client.executor().check_cancelled()?;
    delete(api, &account.metadata.uid)?;
    // The auth release does not work without the account, so an interruption waits.
    wait_for_removal(client.executor(), api, &account, secret.as_ref())?;
    let new_account = create(
        api,
        ACCOUNTS,
        &NewObject {
            api_version: "v1",
            kind: "ServiceAccount",
            metadata: NewMetadata {
                name: ACCOUNT,
                namespace: SYSTEM,
                labels: &account.metadata.labels,
                annotations: &account.metadata.annotations,
            },
            secret_type: None,
            image_pull_secrets: &account.image_pull_secrets,
            automount_service_account_token: account.automount_service_account_token,
        },
        "The operator ServiceAccount was deleted and could not be created again. Earlier kubeconfigs are already invalid. Restore it with `helm upgrade auth <chart> -n auth --reuse-values` and the chart version of the release, then rotate again.",
    )?;
    let source = secret
        .as_ref()
        .map_or(&account.metadata, |secret| &secret.metadata);
    let keep = |entries: &Entries| {
        entries
            .iter()
            .filter(|(key, _)| !key.starts_with(CONTROLLER_PREFIX))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect::<Entries>()
    };
    let mut annotations = keep(&source.annotations);
    annotations.insert(ACCOUNT_NAME.to_owned(), ACCOUNT.to_owned());
    let new_secret = create(
        api,
        SECRETS,
        &NewObject {
            api_version: "v1",
            kind: "Secret",
            metadata: NewMetadata {
                name: TOKEN,
                namespace: SYSTEM,
                labels: &keep(&source.labels),
                annotations: &annotations,
            },
            secret_type: Some(TOKEN_TYPE),
            image_pull_secrets: &[],
            automount_service_account_token: None,
        },
        "The operator ServiceAccount was replaced, but its token Secret could not be created. Earlier kubeconfigs are already invalid. Rotate again to create it.",
    )?;
    wait_for_token(client.executor(), api, &new_account, &new_secret)
}

/// Delete exactly the observed account.
///
/// Only a 4xx reply proves that nothing was deleted. A 5xx reply can follow a
/// committed deletion, so it is read back like a lost reply.
#[implements("FR-045-AC-17")]
fn delete(api: &dyn KubernetesApi, uid: &str) -> Result<(), Failure> {
    let path = object_path(ACCOUNTS, ACCOUNT);
    let body = serde_json::to_vec(&DeleteOptions {
        api_version: "v1",
        kind: "DeleteOptions",
        preconditions: Preconditions { uid },
    })
    .map_err(|_| Failure::protocol())?;
    let reply = exchange(
        api,
        ApiRequest {
            method: ApiMethod::Delete,
            path: &path,
            accept: None,
            content_type: None,
            body: &body,
        },
        None,
    );
    match reply.map(|reply| reply.status) {
        Some(200 | 202) => Ok(()),
        Some(401 | 403) => Err(forbidden()),
        // The UID differs or the account is gone, so its tokens are invalid.
        Some(404 | 409) => Err(conflict()),
        Some(400..=499) => Err(Failure::new(
            Code::Failed,
            "The Kubernetes API refused the deletion of the operator ServiceAccount. Nothing was changed.",
        )),
        _ => match read::<Named>(api, ACCOUNTS, ACCOUNT) {
            Ok(None) => Ok(()),
            _ => Err(Failure::new(
                Code::Unresolved,
                "The result of the ServiceAccount deletion is unknown. Earlier kubeconfigs may already be invalid. Rotate again. If the ServiceAccount is missing, that command says how to restore it.",
            )),
        },
    }
}

#[implements("FR-045-AC-11")]
fn wait_for_removal(
    executor: &impl Executor,
    api: &dyn KubernetesApi,
    account: &Account,
    secret: Option<&TokenSecret>,
) -> Result<(), Failure> {
    let deadline = executor.now() + LIMIT;
    let secret = secret.map(|secret| secret.metadata.uid.as_str());
    loop {
        if !lingers(api, ACCOUNTS, ACCOUNT, Some(&account.metadata.uid))?
            && !lingers(api, SECRETS, TOKEN, secret)?
        {
            return Ok(());
        }
        if executor.now() >= deadline {
            return Err(Failure::new(
                Code::RemovalTimeout,
                "The old token Secret was not removed within 30s. Earlier kubeconfigs are already invalid, and the operator ServiceAccount is missing. Restore it with `helm upgrade auth <chart> -n auth --reuse-values` and the chart version of the release, then rotate again.",
            ));
        }
        executor.pause(STEP);
    }
}

/// Create one object at an unoccupied name and return its UID.
#[implements("FR-045-AC-12", "FR-045-AC-17")]
fn create(
    api: &dyn KubernetesApi,
    collection: &str,
    object: &NewObject<'_>,
    refused: &'static str,
) -> Result<String, Failure> {
    let body = serde_json::to_vec(object).map_err(|_| Failure::protocol())?;
    let reply = exchange(
        api,
        ApiRequest {
            method: ApiMethod::Post,
            path: collection,
            accept: None,
            content_type: None,
            body: &body,
        },
        None,
    );
    match reply {
        Some(Reply {
            status: 200..=202,
            body,
        }) => {
            if let Ok(created) = serde_json::from_slice::<Named>(&body) {
                return Ok(created.metadata.uid);
            }
        }
        Some(Reply { status: 409, .. }) => return Err(conflict()),
        Some(Reply {
            status: 400..=499, ..
        }) => return Err(Failure::new(Code::Failed, refused)),
        _ => {}
    }
    Err(Failure::new(
        Code::Unresolved,
        "The result of a create request is unknown. Earlier kubeconfigs are already invalid. Rotate again. If the ServiceAccount is missing, that command says how to restore it.",
    ))
}

#[implements("FR-045-AC-5", "FR-045-AC-8", "FR-045-AC-9")]
fn wait_for_token(
    executor: &impl Executor,
    api: &dyn KubernetesApi,
    account: &str,
    secret: &str,
) -> Result<(), Failure> {
    let deadline = executor.now() + LIMIT;
    loop {
        // Both replacements exist, so an interruption leaves a complete auth release.
        executor.check_cancelled().map_err(|_| {
            Failure::new(
                Code::Interrupted,
                "The rotation was interrupted after the operator ServiceAccount was replaced. Earlier kubeconfigs are already invalid. Run `ix local auth kubeconfig issue --output <path> --force` for a new one.",
            )
        })?;
        if let Ok(Some(bytes)) = fetch(api, SECRETS, TOKEN)
            && let Ok(live) = serde_json::from_slice::<Filled<'_>>(&bytes)
        {
            if live.metadata.uid != secret {
                return Err(conflict());
            }
            let bound = live
                .metadata
                .annotations
                .get(ACCOUNT_UID)
                .is_some_and(|uid| uid == account);
            let token = live.data.and_then(|data| data.token);
            if bound && token.is_some_and(|token| !token.is_empty()) {
                return Ok(());
            }
        }
        if executor.now() >= deadline {
            return Err(Failure::new(
                Code::RecreateTimeout,
                "The token controller did not fill the new Secret within 30s. Earlier kubeconfigs are already invalid. Check `kubectl describe sa -n system ix-cli-admin` and the controller-manager logs, then rotate again.",
            ));
        }
        executor.pause(STEP);
    }
}

#[cfg(all(test, unix))]
#[path = "rotation_tests.rs"]
mod tests;
