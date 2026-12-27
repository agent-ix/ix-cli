// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The scoped provider against a fixture that implements `ix-operator/1`.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ix_cluster::ApiMethod;
use ix_trace_rs::trace;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::super::{Request, run};
use crate::identity::fixture::{Call, Fake, Host, subject_reply};
use crate::identity::principal::OPERATOR;
use crate::identity::{Code, Failure, Report, kube};

const TENANT: &str = "72c658aa-34a4-4d76-925a-dbe31d72c0ad";
const USER: &str = "d55b9574-9bd5-4d8a-98fb-25706ded5d1c";
const EMAIL: &str = "sentinel@example.test";
const SUBJECT_TOKEN: &str = "sentinel-subject-token";
const SCOPED_TOKEN: &str = "sentinel-scoped-token";

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;
type Reply = Option<(u16, String)>;

#[expect(
    clippy::unnecessary_wraps,
    reason = "a reply is absent when the provider loses it"
)]
fn ok(body: &Value) -> Reply {
    Some((200, body.to_string()))
}

fn field(body: &str, name: &str) -> String {
    url::form_urlencoded::parse(body.as_bytes())
        .find_map(|(key, value)| (key == name).then(|| value.into_owned()))
        .unwrap_or_default()
}

/// The reply with one field replaced or added.
fn altered(mut reply: Value, name: &str, value: &Value) -> Value {
    if let Some(fields) = reply.as_object_mut() {
        fields.insert(name.to_owned(), value.clone());
    }
    reply
}

fn exchange_reply(scope: &str) -> Value {
    json!({
        "access_token":SCOPED_TOKEN,
        "issued_token_type":"urn:ietf:params:oauth:token-type:access_token",
        "token_type":"Bearer", "expires_in":300, "scope":scope,
        "tenant_id":TENANT, "contract":"ix-operator/1",
    })
}

fn grant_reply(scope: &str) -> Value {
    json!({
        "contract":"ix-operator/1", "subject":OPERATOR, "tenant_id":TENANT,
        "tenant_status":"active",
        "scopes":scope.split(' ').collect::<Vec<_>>(),
        "registration_mode":"invite_only", "password_reset_mode":"email",
        "reset_expiry_hours":{"minimum":1,"maximum":12},
    })
}

/// A provider that honors the contract, except where `change` answers first.
fn provider(change: impl Fn(&Call, &str) -> Option<Reply> + Send + Sync + 'static) -> Fake {
    let scope = Arc::new(Mutex::new(String::new()));
    Fake::new(move |call| {
        let mut scope = scope.lock().unwrap_or_else(PoisonError::into_inner);
        if call.path.ends_with("/api/v1/token/operator") {
            *scope = field(&call.body, "scope");
        }
        if let Some(reply) = change(call, &scope) {
            return reply;
        }
        let path = call.path.as_str();
        if path.ends_with("/selfsubjectreviews") {
            Some(subject_reply(OPERATOR))
        } else if path.ends_with("/ix-cli-admin/token") {
            ok(&json!({"status":{"token":SUBJECT_TOKEN}}))
        } else if path.ends_with("/api/v1/token/operator") {
            ok(&exchange_reply(&scope))
        } else if path.ends_with("/internal/operator/grant") {
            ok(&grant_reply(&scope))
        } else if path.ends_with("/internal/operator/contract") {
            ok(&json!({"contract":"ix-operator/1"}))
        } else if path.ends_with("/internal/users/lookup") {
            ok(&json!({"user_id":USER,"tenant_id":TENANT,"account_state":"claimed"}))
        } else if path.ends_with("/internal/users/invite") {
            ok(&json!({
                "invite_url":"https://identity.example.test/invite?token=sentinel-invite",
                "expires_at":"2034-01-01T00:00:00Z","email_sent":false
            }))
        } else if path.ends_with("/internal/users/accept-invite") {
            ok(&json!({"user_id":USER,"tenant_id":TENANT,
                "access_token":"sentinel-session","refresh_token":"sentinel-refresh"}))
        } else if path.ends_with("/internal/users/reset") {
            ok(
                &json!({"reset_url":"https://identity.example.test/reset?token=fixture",
                "expires_at":"2034-01-01T00:00:00Z"}),
            )
        } else if path.ends_with("/proxy/api/v1/token") {
            ok(&json!({"rotate_token":"sentinel-rotate"}))
        } else if path.ends_with("/memberships") && call.method == ApiMethod::Get {
            ok(&json!({"memberships":[
                {"tenant_id":TENANT,"role":"member","status":"active","is_default":true}
            ]}))
        } else {
            ok(&json!({}))
        }
    })
}

fn invoke(host: &Host, api: &Fake, argv: &[&str], input: &str) -> Outcome<Result<Report, Failure>> {
    let directory = tempfile::tempdir()?;
    let context = host.context(directory.path())?;
    let client = kube::Client::with_principals(host, &context, api);
    let command = ["ix", "local", "auth"]
        .into_iter()
        .chain(argv.iter().copied());
    let matches = crate::routes::command().try_get_matches_from(command)?;
    let mut leaf = matches
        .subcommand_matches("local")
        .and_then(|args| args.subcommand_matches("auth"))
        .ok_or("missing auth route")?;
    let mut route = Vec::new();
    while let Some((name, args)) = leaf.subcommand() {
        route.push(name);
        leaf = args;
    }
    let request = Request::parse(&route, leaf)?;
    Ok(run(
        request,
        &client,
        || Ok(Zeroizing::new(input.to_owned())),
        &mut crate::identity::events::Events::new(&mut |_| {}),
    ))
}

fn identity_calls(api: &Fake) -> Vec<Call> {
    api.calls()
        .into_iter()
        .filter(|call| call.path.contains("http:identity:80"))
        .collect()
}

fn count(api: &Fake, suffix: &str) -> usize {
    api.calls()
        .iter()
        .filter(|call| call.path.ends_with(suffix))
        .count()
}

struct Route {
    argv: Vec<&'static str>,
    scope: &'static str,
    named_tenant: bool,
    requests: Vec<(ApiMethod, String)>,
}

fn routes() -> Vec<Route> {
    let route =
        |argv: &[&'static str], scope, named_tenant, requests: &[(ApiMethod, &str)]| Route {
            argv: argv.to_vec(),
            scope,
            named_tenant,
            requests: [(ApiMethod::Get, "/internal/operator/grant")]
                .iter()
                .chain(requests)
                .map(|(method, path)| (*method, (*path).to_owned()))
                .collect(),
        };
    let member = format!("/internal/operator/users/{USER}/memberships/{TENANT}");
    let list = format!("/internal/operator/users/{USER}/memberships");
    let lookup = (ApiMethod::Post, "/internal/users/lookup");
    vec![
        route(
            &["invite", EMAIL],
            "identity:internal:user_invite",
            false,
            &[(ApiMethod::Post, "/internal/users/invite")],
        ),
        route(
            &["uninvite", EMAIL],
            "identity:internal:user_uninvite",
            false,
            &[(ApiMethod::Post, "/internal/users/uninvite")],
        ),
        route(
            &["reset-user", EMAIL, "--ttl", "5"],
            "identity:internal:user_reset",
            false,
            &[(ApiMethod::Post, "/internal/users/reset")],
        ),
        route(
            &["tenant", "list", EMAIL],
            "identity:internal:users_lookup identity:memberships:read",
            false,
            &[lookup, (ApiMethod::Get, &list)],
        ),
        route(
            &["tenant", "add", EMAIL, "--tenant", TENANT],
            "identity:memberships:write",
            true,
            &[(ApiMethod::Post, "/internal/operator/memberships")],
        ),
        route(
            &["tenant", "set-default", EMAIL, "--tenant", TENANT],
            "identity:internal:users_lookup identity:memberships:write",
            true,
            &[lookup, (ApiMethod::Patch, &member)],
        ),
        route(
            &["tenant", "remove", EMAIL, "--tenant", TENANT],
            "identity:internal:users_lookup identity:memberships:write",
            true,
            &[lookup, (ApiMethod::Delete, &member)],
        ),
    ]
}

#[test]
#[trace(
    "FR-151-AC-1",
    "FR-151-AC-3",
    "FR-151-AC-5",
    "FR-152-AC-1",
    "FR-152-AC-5",
    "FR-101-AC-1",
    "FR-055-AC-2"
)]
fn each_scoped_route_makes_one_exchange_and_its_exact_requests() -> Outcome {
    for route in routes() {
        let api = provider(|_, _| None);
        let host = Host::new();
        invoke(&host, &api, &route.argv, "")??;
        assert_eq!(count(&api, "/ix-cli-admin/token"), 1, "{:?}", route.argv);
        let calls = api.calls();
        let exchanges = calls
            .iter()
            .filter(|call| call.path.ends_with("/api/v1/token/operator"))
            .collect::<Vec<_>>();
        assert_eq!(exchanges.len(), 1);
        for call in &exchanges {
            assert_eq!(field(&call.body, "scope"), route.scope);
            assert_eq!(field(&call.body, "audience"), "identity:operator");
            assert_eq!(field(&call.body, "subject_token"), SUBJECT_TOKEN);
            assert_eq!(
                field(&call.body, "tenant_id"),
                if route.named_tenant { TENANT } else { "" }
            );
        }
        let sent = identity_calls(&api)
            .iter()
            .map(|call| {
                assert_eq!(call.operator.as_deref(), Some(SCOPED_TOKEN));
                let path = call.path.split_once("/proxy").map_or("", |(_, path)| path);
                (call.method, path.to_owned())
            })
            .collect::<Vec<_>>();
        assert!(sent == route.requests, "{:?}", route.argv);
        assert!(calls.iter().all(|call| !call.path.contains("sentinel")));
        let log = host.log.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(log.iter().all(|line| !line.contains("sentinel-")));
    }
    Ok(())
}

#[test]
#[trace(
    "FR-151-AC-1",
    "FR-152-AC-1",
    "FR-152-AC-6",
    "FR-152-AC-7",
    "FR-055-AC-2"
)]
fn acceptance_and_rotation_check_the_contract_and_make_no_exchange() -> Outcome {
    let api = provider(|_, _| None);
    let report = invoke(
        &Host::new(),
        &api,
        &["accept-invite", "sentinel-invite", "--generate"],
        "",
    )??;
    assert!(
        report
            .fields
            .iter()
            .all(|(_, value)| !value.contains("sentinel"))
    );
    assert!(report.disclose.is_none());
    let calls = identity_calls(&api);
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| call.operator.is_none()));
    assert!(matches!(calls.as_slice(), [contract, accept]
        if contract.path.ends_with("/internal/operator/contract")
            && accept.body.contains("sentinel-invite")));
    assert_eq!(count(&api, "/ix-cli-admin/token"), 0);

    let api = provider(|_, _| None);
    invoke(
        &Host::new(),
        &api,
        &[
            "rotate-password",
            EMAIL,
            "--current-password-stdin",
            "--new-password-stdin",
        ],
        "current password\nnew password\n",
    )??;
    assert_eq!(count(&api, "/internal/operator/contract"), 1);
    assert_eq!(count(&api, "/proxy/api/v1/token"), 1);
    assert_eq!(count(&api, "/api/v1/token/operator"), 0);
    let rotation = identity_calls(&api).pop().ok_or("no rotation")?;
    assert!(rotation.path.ends_with("/users/me/password"));
    assert_eq!(rotation.operator.as_deref(), Some("sentinel-rotate"));
    Ok(())
}

#[test]
#[trace("FR-152-AC-3")]
fn an_older_release_receives_no_invitation_token_or_password() -> Outcome {
    for reply in [
        (404, "{}".to_owned()),
        (200, json!({"contract":"ix-operator/0"}).to_string()),
    ] {
        for argv in [
            &["accept-invite", "sentinel-invite", "--generate"][..],
            &[
                "rotate-password",
                EMAIL,
                "--current-password-stdin",
                "--generate",
            ][..],
        ] {
            let reply = reply.clone();
            let api = provider(move |call, _| {
                call.path
                    .ends_with("/internal/operator/contract")
                    .then(|| Some(reply.clone()))
            });
            let result = invoke(&Host::new(), &api, argv, "current password\n")?;
            let error = result.err().ok_or("admitted")?;
            assert_eq!(error.code, Code::Unavailable);
            assert!(error.to_string().contains("auth release"));
            assert_eq!(identity_calls(&api).len(), 1);
            assert_eq!(count(&api, "/proxy/api/v1/token"), 0);
            assert!(
                api.calls()
                    .iter()
                    .all(|call| !call.body.contains("sentinel") && !call.body.contains("password"))
            );
        }
    }
    Ok(())
}

#[test]
#[trace("FR-151-AC-2")]
fn a_reply_that_differs_from_the_request_reaches_no_identity_route() -> Outcome {
    let changes: [(&str, Value); 9] = [
        (
            "scope",
            json!("identity:internal:user_invite identity:internal:user_reset"),
        ),
        ("scope", json!("")),
        ("scope", json!("*")),
        ("tenant_id", json!(USER)),
        ("tenant_id", json!("")),
        ("contract", json!("ix-operator/2")),
        ("token_type", json!("MAC")),
        ("refresh_token", json!("extra")),
        ("expires_in", json!(301)),
    ];
    for (name, value) in changes {
        let api = provider(move |call, scope| {
            call.path
                .ends_with("/api/v1/token/operator")
                .then(|| ok(&altered(exchange_reply(scope), name, &value)))
        });
        let argv = ["tenant", "add", EMAIL, "--tenant", TENANT];
        assert!(invoke(&Host::new(), &api, &argv, "")?.is_err(), "{name}");
        assert_eq!(identity_calls(&api).len(), 0, "{name}");
    }
    Ok(())
}

#[test]
#[trace("FR-151-AC-3", "FR-151-AC-4", "FR-151-AC-5", "FR-095-AC-3")]
fn each_failed_step_refuses_without_another_credential_path() -> Outcome {
    for step in ["/ix-cli-admin/token", "/api/v1/token/operator"] {
        for reply in [
            Some((404, "{}".to_owned())),
            Some((403, json!({"error":"access_denied"}).to_string())),
            Some((400, json!({"error":"tenant_required"}).to_string())),
            Some((200, "sentinel-scoped-token not json".to_owned())),
            Some((302, "{}".to_owned())),
            None,
        ] {
            let api = provider(move |call, _| call.path.ends_with(step).then(|| reply.clone()));
            let error = invoke(&Host::new(), &api, &["invite", EMAIL], "")?
                .err()
                .ok_or("admitted")?;
            assert!(!error.to_string().contains("sentinel"));
            assert_eq!(identity_calls(&api).len(), 0);
            assert_eq!(count(&api, "/proxy/api/v1/token"), 0);
        }
    }
    Ok(())
}

#[test]
#[trace("FR-152-AC-2", "FR-152-AC-3")]
fn an_unrecognized_grant_reaches_no_account_route() -> Outcome {
    let changes: [Option<(&str, Value)>; 6] = [
        None,
        Some(("contract", json!("ix-operator/2"))),
        Some(("subject", json!("system:serviceaccount:other:ix-cli-admin"))),
        Some(("tenant_id", json!(USER))),
        Some(("scopes", json!(["identity:internal:user_reset"]))),
        Some(("tenant_status", json!("suspended"))),
    ];
    for change in changes {
        let api = provider(move |call, scope| {
            call.path
                .ends_with("/internal/operator/grant")
                .then(|| match &change {
                    None => Some((404, "{}".to_owned())),
                    Some((name, value)) => ok(&altered(grant_reply(scope), name, value)),
                })
        });
        assert!(invoke(&Host::new(), &api, &["invite", EMAIL], "")?.is_err());
        assert_eq!(identity_calls(&api).len(), 1);
    }
    Ok(())
}

#[test]
#[trace("FR-152-AC-4", "FR-098-AC-2", "FR-100-AC-1")]
fn policy_refuses_before_the_mutation_and_at_commit() -> Outcome {
    for (name, value, argv) in [
        ("registration_mode", json!("closed"), &["invite", EMAIL][..]),
        (
            "password_reset_mode",
            json!("disabled"),
            &["reset-user", EMAIL][..],
        ),
        (
            "reset_expiry_hours",
            json!({"minimum":1,"maximum":4}),
            &["reset-user", EMAIL, "--ttl", "5"][..],
        ),
    ] {
        let api = provider(move |call, scope| {
            call.path
                .ends_with("/internal/operator/grant")
                .then(|| ok(&altered(grant_reply(scope), name, &value)))
        });
        let error = invoke(&Host::new(), &api, argv, "")?
            .err()
            .ok_or("admitted")?;
        assert_eq!(error.code, Code::Policy);
        assert_eq!(identity_calls(&api).len(), 1);
    }
    let api = provider(|call, _| {
        call.path
            .ends_with("/internal/users/reset")
            .then(|| Some((403, json!({"error":"password_reset_disabled"}).to_string())))
    });
    let error = invoke(&Host::new(), &api, &["reset-user", EMAIL], "")?
        .err()
        .ok_or("admitted")?;
    assert_eq!(error.code, Code::Policy);
    Ok(())
}

/// Answer the last request of `route` with `reply` and return the failure and the provider.
///
/// No request may follow that answer.
fn answered(route: &Route, reply: Reply) -> Outcome<(Failure, Fake)> {
    let (method, path) = route.requests.last().cloned().ok_or("no request")?;
    let api = provider(move |call, _| {
        (call.method == method && call.path.ends_with(&path)).then(|| reply.clone())
    });
    let failure = invoke(&Host::new(), &api, &route.argv, "")?
        .err()
        .ok_or("the change was reported as done")?;
    let sent = identity_calls(&api)
        .iter()
        .map(|call| {
            let path = call.path.split_once("/proxy").map_or("", |(_, path)| path);
            (call.method, path.to_owned())
        })
        .collect::<Vec<_>>();
    assert!(sent == route.requests, "{:?}", route.argv);
    Ok((failure, api))
}

#[test]
#[trace("FR-101-AC-3")]
fn a_refused_or_lost_membership_change_is_sent_once_and_keeps_the_default() -> Outcome {
    let mut messages = std::collections::BTreeSet::new();
    for (action, error) in [
        ("add", "membership_exists"),
        ("set-default", "suspended_cannot_set_default"),
        ("remove", "would_violate_default_invariant"),
    ] {
        let route = routes()
            .into_iter()
            .find(|route| route.argv.get(1) == Some(&action))
            .ok_or("no route")?;
        let body = json!({ "error": error }).to_string();
        let (failure, api) = answered(&route, Some((409, body)))?;
        assert_eq!(failure.code, Code::Conflict, "{action}");
        messages.insert(failure.to_string());
        let observed = invoke(&Host::new(), &api, &["tenant", "list", EMAIL], "")??;
        assert!(
            observed
                .fields
                .iter()
                .any(|(_, value)| value.contains(TENANT) && value.contains("default=true"))
        );

        for reply in [None, Some((503, "{}".to_owned()))] {
            let (failure, api) = answered(&route, reply)?;
            assert_eq!(failure.code, Code::Unresolved, "{action}");
            assert!(failure.to_string().contains("Observe the account"));
            invoke(&Host::new(), &api, &["tenant", "list", EMAIL], "")??;
        }
    }
    assert_eq!(messages.len(), 3);
    Ok(())
}

#[test]
#[trace("FR-098-AC-4")]
fn a_lost_invitation_reply_is_uncertain_and_starts_no_other_change() -> Outcome {
    for action in ["invite", "uninvite"] {
        let route = routes()
            .into_iter()
            .find(|route| route.argv.first() == Some(&action))
            .ok_or("no route")?;
        for reply in [None, Some((502, "{}".to_owned()))] {
            let (failure, _) = answered(&route, reply)?;
            assert_eq!(failure.code, Code::Unresolved, "{action}");
            assert!(failure.to_string().contains("may or may not"));
        }
    }
    Ok(())
}

#[test]
#[trace("FR-151-AC-6")]
fn expiry_between_create_user_stages_stops_further_writes() -> Outcome {
    for (expire_at, writes) in [("/internal/users/lookup", 0), ("/internal/users/invite", 1)] {
        let host = Host::new();
        let elapsed = Arc::clone(&host.elapsed);
        let api = provider(move |call, _| {
            if call.path.ends_with(expire_at) {
                *elapsed.lock().unwrap_or_else(PoisonError::into_inner) = Duration::from_secs(301);
            }
            call.path
                .ends_with("/internal/users/lookup")
                .then(|| Some((404, json!({"error":"user_not_found"}).to_string())))
        });
        let result = invoke(&host, &api, &["create-user", EMAIL, "--tenant", TENANT], "")?;
        match result {
            Ok(report) => assert_eq!(
                report.status.map(|error| error.code),
                Some(Code::Unresolved)
            ),
            Err(error) => assert_eq!(error.code, Code::Denied),
        }
        assert_eq!(count(&api, "/internal/users/invite"), writes);
        assert_eq!(count(&api, "/internal/users/accept-invite"), 0);
    }
    Ok(())
}

#[test]
#[trace("FR-150-AC-5")]
fn a_cluster_administrator_is_refused_a_routine_route() -> Outcome {
    let api = Fake::elevated();
    let error = invoke(&Host::new(), &api, &["invite", EMAIL], "")?
        .err()
        .ok_or("admitted")?;
    assert_eq!(error.code, Code::Denied);
    assert!(error.to_string().contains("ix local auth kubeconfig issue"));
    assert_eq!(api.calls().len(), 1);
    Ok(())
}
