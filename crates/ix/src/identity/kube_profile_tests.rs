// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! FR-150 profile checks during issuance.

use ix_trace_rs::trace;

use super::*;
use crate::identity::fixture::{Call, Fake, Host, subject_reply};
use serde_json::{Value, json};

fn rule(group: &str, resource: &str, name: Option<&str>, verbs: &[&str]) -> Value {
    json!({
        "apiGroups":[group], "resources":[resource], "verbs":verbs,
        "resourceNames": name.into_iter().collect::<Vec<_>>(),
    })
}

fn profile_rules(namespace: &str) -> Vec<Value> {
    let proxy = |name: &str, verbs: &[&str]| rule("", "services/proxy", Some(name), verbs);
    // `system:basic-user` binds these reviews to every authenticated principal.
    let mut rules = vec![
        rule(
            "authorization.k8s.io",
            "selfsubjectaccessreviews",
            None,
            &["create"],
        ),
        rule(
            "authorization.k8s.io",
            "selfsubjectrulesreviews",
            None,
            &["create"],
        ),
        rule(
            "authentication.k8s.io",
            "selfsubjectreviews",
            None,
            &["create"],
        ),
    ];
    match namespace {
        "system" => rules.push(rule(
            "",
            "serviceaccounts/token",
            Some("ix-cli-admin"),
            &["create"],
        )),
        "auth" => rules.extend([
            proxy("http:auth-service:80", &["create"]),
            proxy("http:identity:80", &["get", "create", "patch", "delete"]),
        ]),
        _ => {}
    }
    rules
}

/// What Kubernetes binds to every `ServiceAccount`: `system:discovery`,
/// `system:public-info-viewer` and `system:service-account-issuer-discovery`.
fn default_paths() -> Value {
    json!([
        {"verbs":["get"],"nonResourceURLs":[
            "/api", "/api/*", "/apis", "/apis/*", "/healthz", "/livez",
            "/openapi", "/openapi/*", "/readyz", "/version", "/version/",
        ]},
        {"verbs":["get"],"nonResourceURLs":[
            "/healthz", "/livez", "/readyz", "/version", "/version/",
        ]},
        {"verbs":["get"],"nonResourceURLs":[
            "/.well-known/openid-configuration", "/.well-known/openid-configuration/",
            "/openid/v1/jwks", "/openid/v1/jwks/",
        ]},
    ])
}

type Rules = fn(&str) -> (Vec<Value>, bool);

fn cluster(rules: Rules) -> Fake {
    Fake::new(move |call: &Call| {
        if call.path.ends_with("/selfsubjectreviews") {
            return Some(subject_reply(if call.bearer.is_some() {
                OPERATOR
            } else {
                "kubernetes-admin"
            }));
        }
        let body: Value = serde_json::from_str(&call.body).ok()?;
        let (resources, incomplete) = rules(body.pointer("/spec/namespace")?.as_str()?);
        Some((
            201,
            json!({
                "apiVersion":"authorization.k8s.io/v1", "kind":"SelfSubjectRulesReview",
                "status":{
                    "resourceRules":resources,
                    "nonResourceRules":default_paths(),
                    "incomplete":incomplete,
                }
            })
            .to_string(),
        ))
    })
}

/// Issue over an existing file with force, and report the result and what the file holds.
fn issue_over(
    host: &Host,
    api: &Fake,
) -> Result<(Option<Code>, Vec<u8>), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let context = host.context(directory.path())?;
    let client = Client::with_principals(host, &context, api);
    let output = directory.path().join("issued");
    std::fs::write(&output, b"previous")?;
    let result = Issue {
        path: output.clone(),
        context_name: "ix-local".into(),
        force: true,
    }
    .issue(&client);
    Ok((
        result.err().map(|error| error.code),
        std::fs::read(&output)?,
    ))
}

#[test]
#[trace("FR-150-AC-1", "FR-102-AC-1")]
fn the_exact_profile_publishes_after_one_candidate_review_per_namespace()
-> Result<(), Box<dyn std::error::Error>> {
    let api = cluster(|namespace| (profile_rules(namespace), false));
    let (code, file) = issue_over(&Host::new(), &api)?;
    assert_eq!(code, None);
    assert!(String::from_utf8_lossy(&file).contains("synthetic-candidate"));
    let reviews = api
        .calls()
        .into_iter()
        .filter(|call| call.path.ends_with("/selfsubjectrulesreviews"))
        .collect::<Vec<_>>();
    assert_eq!(reviews.len(), 4);
    assert!(
        reviews
            .iter()
            .all(|call| call.bearer.as_deref() == Some("synthetic-candidate"))
    );
    Ok(())
}

#[test]
#[trace("FR-150-AC-2", "FR-150-AC-3", "FR-150-AC-4")]
fn any_other_profile_publishes_nothing() -> Result<(), Box<dyn std::error::Error>> {
    fn with(namespace: &str, target: &str, extra: Value) -> (Vec<Value>, bool) {
        let mut rules = profile_rules(namespace);
        if namespace == target {
            rules.push(extra);
        }
        (rules, false)
    }
    let cases: [(Rules, Code); 9] = [
        (
            |namespace| {
                let mut rules = profile_rules(namespace);
                if namespace == "system" {
                    rules.pop();
                }
                (rules, false)
            },
            Code::Policy,
        ),
        (
            |namespace| {
                let rules = if namespace == "auth" {
                    vec![rule("", "services/proxy", Some("identity-*"), &["get"])]
                } else {
                    profile_rules(namespace)
                };
                (rules, false)
            },
            Code::Policy,
        ),
        (
            |namespace| with(namespace, "auth", rule("", "pods/exec", None, &["create"])),
            Code::Denied,
        ),
        (
            |namespace| with(namespace, "platform", rule("", "secrets", None, &["get"])),
            Code::Denied,
        ),
        (
            |namespace| {
                with(
                    namespace,
                    "unrelated",
                    rule("", "pods/portforward", None, &["create"]),
                )
            },
            Code::Denied,
        ),
        (
            |namespace| {
                with(
                    namespace,
                    "auth",
                    rule("", "services/proxy", None, &["get"]),
                )
            },
            Code::Denied,
        ),
        (
            |namespace| with(namespace, "system", rule("*", "*", None, &["*"])),
            Code::Denied,
        ),
        (
            |namespace| (profile_rules(namespace), namespace == "unrelated"),
            Code::Denied,
        ),
        (|_| (vec![json!("malformed")], false), Code::Denied),
    ];
    for (rules, expected) in cases {
        let (code, file) = issue_over(&Host::new(), &cluster(rules))?;
        assert_eq!(code, Some(expected));
        assert_eq!(file, b"previous");
    }
    let mut denied = Host::new();
    denied.namespaces = None;
    let (code, file) = issue_over(&denied, &cluster(|name| (profile_rules(name), false)))?;
    assert!(code.is_some());
    assert_eq!(file, b"previous");
    Ok(())
}
