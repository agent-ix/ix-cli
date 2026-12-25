// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Which Kubernetes principal a route runs under, and what that principal may do (FR-150).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;

use ix_cluster::{ApiMethod, ApiRequest, Context, KubernetesApi};
use ix_trace_rs::implements;
use serde::Deserialize;
use zeroize::Zeroizing;

use super::{Code, Failure};

pub(super) const OPERATOR: &str = "system:serviceaccount:system:ix-cli-admin";
const REPLY_LIMIT: u64 = 1024 * 1024;

/// Non-resource paths that Kubernetes lets every authenticated `ServiceAccount` read.
const DISCOVERY: [&str; 15] = [
    "/.well-known/openid-configuration",
    "/.well-known/openid-configuration/",
    "/api",
    "/api/*",
    "/apis",
    "/apis/*",
    "/healthz",
    "/livez",
    "/openapi",
    "/openapi/*",
    "/openid/v1/jwks",
    "/openid/v1/jwks/",
    "/readyz",
    "/version",
    "/version/",
];

/// The API access of one invocation: its selected principal, or one candidate bearer alone.
pub(super) trait Principals {
    fn selected(&self) -> Result<Box<dyn KubernetesApi>, Failure>;
    fn bearer(&self, token: &str) -> Result<Box<dyn KubernetesApi>, Failure>;
}

impl Principals for Context {
    fn selected(&self) -> Result<Box<dyn KubernetesApi>, Failure> {
        Ok(Box::new(self.api()?))
    }

    fn bearer(&self, token: &str) -> Result<Box<dyn KubernetesApi>, Failure> {
        Ok(Box::new(self.bearer_api(token)?))
    }
}

/// Connects to the Kubernetes API of a verified context.
pub(crate) type OpenApi<'a> =
    dyn Fn(&Context) -> Result<Box<dyn KubernetesApi>, ix_cluster::Error> + 'a;

/// A context whose selected principal is reached through the invocation's API provider.
pub(super) struct Opened<'a> {
    pub(super) context: &'a Context,
    pub(super) open: &'a OpenApi<'a>,
}

impl Principals for Opened<'_> {
    fn selected(&self) -> Result<Box<dyn KubernetesApi>, Failure> {
        Ok((self.open)(self.context)?)
    }

    fn bearer(&self, token: &str) -> Result<Box<dyn KubernetesApi>, Failure> {
        self.context.bearer(token)
    }
}

/// One reply with its bounded body.
pub(super) struct Reply {
    pub(super) status: u16,
    pub(super) body: Zeroizing<Vec<u8>>,
}

/// Send one request, without a retry, and read a bounded reply.
///
/// `None` means that no complete reply arrived, so a write may or may not have happened.
pub(super) fn exchange(
    api: &dyn KubernetesApi,
    request: ApiRequest<'_>,
    operator: Option<&str>,
) -> Option<Reply> {
    let reply = match operator {
        Some(token) => api.send_as_operator(request, token),
        None => api.send(request),
    }
    .ok()?;
    let mut body = Zeroizing::new(Vec::new());
    reply
        .body
        .take(REPLY_LIMIT + 1)
        .read_to_end(&mut body)
        .ok()?;
    (u64::try_from(body.len()).ok()? <= REPLY_LIMIT).then_some(Reply {
        status: reply.status,
        body,
    })
}

fn post<'a>(path: &'a str, body: &'a [u8]) -> ApiRequest<'a> {
    ApiRequest {
        method: ApiMethod::Post,
        path,
        accept: None,
        content_type: None,
        body,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubjectReview {
    api_version: String,
    kind: String,
    status: SubjectStatus,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubjectStatus {
    user_info: SubjectUser,
}

#[derive(Deserialize)]
struct SubjectUser {
    username: String,
}

/// The username the API server authenticates for this access.
#[implements("FR-102-AC-1", "FR-102-AC-4")]
pub(super) fn subject(api: &dyn KubernetesApi) -> Result<String, Failure> {
    const VERSION: &str = "authentication.k8s.io/v1";
    const KIND: &str = "SelfSubjectReview";
    let denied = || {
        Failure::new(
            Code::Denied,
            "The verified Kubernetes API could not authenticate the selected credential.",
        )
    };
    let reply = exchange(
        api,
        post(
            "/apis/authentication.k8s.io/v1/selfsubjectreviews",
            br#"{"apiVersion":"authentication.k8s.io/v1","kind":"SelfSubjectReview"}"#,
        ),
        None,
    )
    .filter(|reply| matches!(reply.status, 200 | 201))
    .ok_or_else(denied)?;
    let review: SubjectReview = serde_json::from_slice(&reply.body).map_err(|_| denied())?;
    if review.api_version != VERSION || review.kind != KIND {
        return Err(denied());
    }
    Ok(review.status.user_info.username)
}

/// Routine routes act only as the operator principal.
#[implements("FR-150-AC-5")]
pub(super) fn require_operator(api: &dyn KubernetesApi) -> Result<String, Failure> {
    let username = subject(api)?;
    if username == OPERATOR {
        Ok(username)
    } else {
        Err(Failure::new(
            Code::Denied,
            "This route needs the operator kubeconfig. Run `ix local auth kubeconfig issue` and select that file.",
        ))
    }
}

/// Seed, recovery, issuance and settings never run as the operator principal.
#[implements("FR-150-AC-6")]
pub(super) fn require_elevated(api: &dyn KubernetesApi) -> Result<(), Failure> {
    if subject(api)? == OPERATOR {
        Err(Failure::new(
            Code::Denied,
            "This route needs a separately selected elevated context, not the operator principal.",
        ))
    } else {
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RulesReview {
    api_version: String,
    kind: String,
    status: RulesStatus,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RulesStatus {
    resource_rules: Vec<ResourceRule>,
    non_resource_rules: Vec<NonResourceRule>,
    incomplete: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResourceRule {
    verbs: Vec<String>,
    #[serde(default)]
    api_groups: Vec<String>,
    #[serde(default)]
    resources: Vec<String>,
    #[serde(default)]
    resource_names: Vec<String>,
}

#[derive(Deserialize)]
struct NonResourceRule {
    verbs: Vec<String>,
    #[serde(default, rename = "nonResourceURLs")]
    urls: Vec<String>,
}

/// One granted verb on one resource name in one API group.
#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct Right {
    group: String,
    resource: String,
    name: Option<String>,
    verb: String,
}

impl Right {
    fn core(resource: &str, name: &str, verb: &str) -> Self {
        Self {
            group: String::new(),
            resource: resource.to_owned(),
            name: Some(name.to_owned()),
            verb: verb.to_owned(),
        }
    }

    /// The self-review rights Kubernetes grants to every authenticated principal.
    fn is_self_review(&self) -> bool {
        self.name.is_none()
            && self.verb == "create"
            && matches!(
                (self.group.as_str(), self.resource.as_str()),
                (
                    "authorization.k8s.io",
                    "selfsubjectaccessreviews" | "selfsubjectrulesreviews"
                ) | ("authentication.k8s.io", "selfsubjectreviews")
            )
    }
}

/// The closed operator profile of one namespace.
fn profile(namespace: &str) -> BTreeSet<Right> {
    match namespace {
        "system" => BTreeSet::from([Right::core(
            "serviceaccounts/token",
            "ix-cli-admin",
            "create",
        )]),
        "auth" => {
            let identity = ["get", "create", "patch", "delete"]
                .map(|verb| Right::core("services/proxy", "http:identity:80", verb));
            let mut rights = BTreeSet::from(identity);
            rights.insert(Right::core(
                "services/proxy",
                "http:auth-service:80",
                "create",
            ));
            rights
        }
        _ => BTreeSet::new(),
    }
}

fn review(api: &dyn KubernetesApi, namespace: &str) -> Result<RulesStatus, Failure> {
    const VERSION: &str = "authorization.k8s.io/v1";
    const KIND: &str = "SelfSubjectRulesReview";
    let refused = || {
        Failure::new(
            Code::Denied,
            "The operator's rights could not be reviewed completely in every namespace.",
        )
    };
    let body = serde_json::to_vec(&serde_json::json!({
        "apiVersion": VERSION,
        "kind": KIND,
        "spec": {"namespace": namespace},
    }))
    .map_err(|_| Failure::protocol())?;
    let reply = exchange(
        api,
        post(
            "/apis/authorization.k8s.io/v1/selfsubjectrulesreviews",
            &body,
        ),
        None,
    )
    .filter(|reply| matches!(reply.status, 200 | 201))
    .ok_or_else(refused)?;
    let review: RulesReview = serde_json::from_slice(&reply.body).map_err(|_| refused())?;
    if review.api_version != VERSION || review.kind != KIND || review.status.incomplete {
        return Err(refused());
    }
    Ok(review.status)
}

/// Require the candidate to hold the operator profile and nothing else, in every namespace.
#[implements("FR-150-AC-1", "FR-150-AC-2", "FR-150-AC-3", "FR-150-AC-4")]
pub(super) fn verify_profile(
    candidate: &dyn KubernetesApi,
    namespaces: &[String],
) -> Result<(), Failure> {
    let mut held = BTreeMap::new();
    let mut extra_paths = false;
    for namespace in namespaces {
        let status = review(candidate, namespace)?;
        extra_paths |= status.non_resource_rules.iter().any(|rule| {
            rule.verbs.iter().any(|verb| verb != "get")
                || rule
                    .urls
                    .iter()
                    .any(|url| !DISCOVERY.contains(&url.as_str()))
        });
        let mut rights = BTreeSet::new();
        for rule in status.resource_rules {
            let names = if rule.resource_names.is_empty() {
                vec![None]
            } else {
                rule.resource_names.into_iter().map(Some).collect()
            };
            for group in &rule.api_groups {
                for resource in &rule.resources {
                    for name in &names {
                        for verb in &rule.verbs {
                            let right = Right {
                                group: group.clone(),
                                resource: resource.clone(),
                                name: name.clone(),
                                verb: verb.clone(),
                            };
                            if !right.is_self_review() {
                                rights.insert(right);
                            }
                        }
                    }
                }
            }
        }
        held.insert(namespace.as_str(), rights);
    }
    let missing = ["system", "auth"].iter().any(|namespace| {
        held.get(namespace)
            .is_none_or(|rights| !profile(namespace).is_subset(rights))
    });
    if missing {
        return Err(Failure::new(
            Code::Policy,
            "The installed identity chart is incompatible: the operator profile is missing a required rule. Upgrade the auth release.",
        ));
    }
    if extra_paths
        || held
            .iter()
            .any(|(namespace, rights)| !rights.is_subset(&profile(namespace)))
    {
        return Err(Failure::new(
            Code::Denied,
            "The operator principal is over-broad: it holds rights outside the scoped operator profile.",
        ));
    }
    Ok(())
}
