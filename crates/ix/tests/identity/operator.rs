// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The issued operator kubeconfig against a local provider that enforces `ix-operator/1`.
//!
//! The provider applies the Kubernetes rights of the bearer, the scopes and tenant of the
//! exchanged token and the memberships of its own store. Only its store decides whether a
//! mutation happened.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::process::Output;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::{ISSUED, OPERATOR, PRINCIPAL, Request, Site, TENANT, Test, kubeconfig, trust};

const UNLISTED: &str = "0f9d2c1a-7f43-4b0c-8a7e-5d2f6f1f8a10";
const USER: &str = "d55b9574-9bd5-4d8a-98fb-25706ded5d1c";
const OUTSIDER: &str = "5b1f1d0e-34f4-4a55-9d8f-0c4a4c8c2b11";
const WRITE: &str = "identity:memberships:write";
const READ: &str = "identity:memberships:read";
const LOOKUP: &str = "identity:internal:users_lookup";
const SUBJECT_TOKEN: &str = "subject-token";
const AUTH_SERVICE: &str = "/api/v1/namespaces/auth/services/http:auth-service:80/proxy";
const IDENTITY: &str = "/api/v1/namespaces/auth/services/http:identity:80/proxy";

/// User, tenant and role of each membership.
type Memberships = BTreeSet<(&'static str, &'static str, String)>;

struct Provider {
    /// Scopes that the configuration grants to the operator in `TENANT`.
    granted: BTreeSet<&'static str>,
    memberships: Memberships,
    /// Scopes of each exchanged token. Each one names `TENANT`.
    tokens: BTreeMap<String, BTreeSet<String>>,
    /// Operator requests that Kubernetes denied.
    forbidden: Vec<String>,
    /// Requests that reached identity.
    identity: Vec<String>,
}

fn refused(status: u16, code: &str) -> (u16, Value) {
    (status, json!({ "error": code }))
}

impl Provider {
    fn answer(&mut self, request: &Request) -> (u16, Value) {
        let operator = request.authorization == format!("Bearer {ISSUED}");
        let path = request.path.as_str();
        if path == "/apis/authentication.k8s.io/v1/selfsubjectreviews" {
            let username = if operator {
                OPERATOR
            } else {
                "kubernetes-admin"
            };
            return (
                201,
                json!({
                    "apiVersion":"authentication.k8s.io/v1", "kind":"SelfSubjectReview",
                    "status":{"userInfo":{"username":username}},
                }),
            );
        }
        if path == "/apis/authorization.k8s.io/v1/selfsubjectrulesreviews" && operator {
            return (201, rules(&request.body));
        }
        let method = request.method.as_str();
        let token = "/api/v1/namespaces/system/serviceaccounts/ix-cli-admin/token";
        match (method, path) {
            _ if !operator => (404, json!({})),
            ("POST", path) if path == token => (201, json!({"status":{"token":SUBJECT_TOKEN}})),
            ("POST", path) if path == format!("{AUTH_SERVICE}/api/v1/token/operator") => {
                self.exchange(&request.body)
            }
            ("GET" | "POST" | "PATCH" | "DELETE", path) if path.starts_with(IDENTITY) => {
                let route = path.trim_start_matches(IDENTITY);
                self.identity.push(format!("{method} {route}"));
                self.administer(method, route, request)
            }
            _ => {
                self.forbidden.push(format!("{method} {path}"));
                (403, json!({"kind":"Status", "reason":"Forbidden"}))
            }
        }
    }

    fn exchange(&mut self, body: &[u8]) -> (u16, Value) {
        let form = url::form_urlencoded::parse(body)
            .into_owned()
            .collect::<BTreeMap<_, _>>();
        let field = |name: &str| form.get(name).map(String::as_str);
        if field("subject_token") != Some(SUBJECT_TOKEN)
            || field("audience") != Some("identity:operator")
        {
            return refused(403, "access_denied");
        }
        if field("tenant_id").is_some_and(|tenant| tenant != TENANT) {
            return refused(403, "invalid_target");
        }
        let scope = field("scope").unwrap_or_default();
        let scopes = scope.split(' ').map(str::to_owned).collect::<BTreeSet<_>>();
        if !scopes
            .iter()
            .all(|scope| self.granted.contains(scope.as_str()))
        {
            return refused(400, "invalid_scope");
        }
        let token = format!("scoped-token-{}", self.tokens.len());
        self.tokens.insert(token.clone(), scopes);
        (
            200,
            json!({
                "access_token":token,
                "issued_token_type":"urn:ietf:params:oauth:token-type:access_token",
                "token_type":"Bearer", "expires_in":300, "scope":scope,
                "tenant_id":TENANT, "contract":"ix-operator/1",
            }),
        )
    }

    fn administer(&mut self, method: &str, route: &str, request: &Request) -> (u16, Value) {
        let Some(scopes) = request
            .operator
            .strip_prefix("Bearer ")
            .and_then(|token| self.tokens.get(token))
            .cloned()
        else {
            return refused(401, "invalid_token");
        };
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        let known = |id: &str| [USER, OUTSIDER].into_iter().find(|user| *user == id);
        let named = match body.get("email").and_then(Value::as_str) {
            Some("person@example.test") => Some(USER),
            Some("outsider@example.test") => Some(OUTSIDER),
            _ => None,
        };
        let permits = |scope: &str| scopes.contains(scope);
        let parts = route
            .trim_start_matches("/internal/")
            .split('/')
            .collect::<Vec<_>>();
        match (method, parts.as_slice()) {
            ("GET", ["operator", "grant"]) => (
                200,
                json!({
                    "contract":"ix-operator/1", "subject":OPERATOR, "tenant_id":TENANT,
                    "tenant_status":"active", "scopes":scopes,
                    "registration_mode":"invite_only", "password_reset_mode":"email",
                    "reset_expiry_hours":{"minimum":1,"maximum":12},
                }),
            ),
            ("POST", ["users", "lookup"]) if permits(LOOKUP) => {
                match named.filter(|user| self.is_member(user)) {
                    Some(user) => (
                        200,
                        json!({"user_id":user, "tenant_id":TENANT, "account_state":"claimed"}),
                    ),
                    None => refused(404, "user_not_found"),
                }
            }
            ("POST", ["operator", "memberships"]) if permits(WRITE) => {
                if body.get("tenant_id") != Some(&json!(TENANT)) {
                    return refused(403, "tenant_not_found");
                }
                let role = body.get("role").and_then(Value::as_str).unwrap_or_default();
                match named {
                    Some(user) if !self.is_member(user) => {
                        self.memberships.insert((user, TENANT, role.to_owned()));
                        (201, json!({}))
                    }
                    Some(_) => refused(409, "membership_exists"),
                    None => refused(404, "user_not_found"),
                }
            }
            ("GET", ["operator", "users", user, "memberships"]) if permits(READ) => {
                let rows = self
                    .memberships
                    .iter()
                    .filter(|(member, tenant, _)| member == user && *tenant == TENANT)
                    .map(|(_, tenant, role)| {
                        json!({"tenant_id":tenant, "role":role, "status":"active", "is_default":true})
                    })
                    .collect::<Vec<_>>();
                (200, json!({ "memberships": rows }))
            }
            ("DELETE", ["operator", "users", user, "memberships", TENANT]) if permits(WRITE) => {
                let member = known(user).filter(|user| self.is_member(user));
                self.memberships
                    .retain(|(user, tenant, _)| Some(*user) != member || *tenant != TENANT);
                member.map_or_else(
                    || refused(404, "membership_not_found"),
                    |_| (200, json!({})),
                )
            }
            _ => refused(403, "insufficient_scope"),
        }
    }

    fn is_member(&self, user: &str) -> bool {
        self.memberships
            .iter()
            .any(|(member, tenant, _)| *member == user && *tenant == TENANT)
    }
}

/// The rights of the operator bearer in the namespace of one review.
fn rules(body: &[u8]) -> Value {
    let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let rule = |resource: &str, name: &str, verbs: &[&str]| json!({"apiGroups":[""], "resources":[resource], "resourceNames":[name], "verbs":verbs});
    let rules = match body.pointer("/spec/namespace").and_then(Value::as_str) {
        Some("system") => vec![rule("serviceaccounts/token", "ix-cli-admin", &["create"])],
        Some("auth") => vec![
            rule("services/proxy", "http:auth-service:80", &["create"]),
            rule(
                "services/proxy",
                "http:identity:80",
                &["get", "create", "patch", "delete"],
            ),
        ],
        _ => Vec::new(),
    };
    json!({
        "apiVersion":"authorization.k8s.io/v1", "kind":"SelfSubjectRulesReview",
        "status":{"resourceRules":rules, "nonResourceRules":[], "incomplete":false},
    })
}

struct Operated {
    site: Site,
    provider: Arc<Mutex<Provider>>,
}

impl Operated {
    fn new(granted: &[&'static str]) -> Test<Self> {
        let provider = Arc::new(Mutex::new(Provider {
            granted: granted.iter().copied().collect(),
            memberships: Memberships::from([(OUTSIDER, UNLISTED, "member".to_owned())]),
            tokens: BTreeMap::new(),
            forbidden: Vec::new(),
            identity: Vec::new(),
        }));
        let served = Arc::clone(&provider);
        let site = Site::serving(
            Arc::new(Mutex::new(OPERATOR)),
            Arc::new(move |request| {
                served
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .answer(request)
            }),
        )?;
        Ok(Self { site, provider })
    }

    fn provider(&self) -> MutexGuard<'_, Provider> {
        self.provider.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn elevated(&self, route: &[&str]) -> Test<Output> {
        let ambient = kubeconfig("work", &self.site.server, &trust(), PRINCIPAL);
        self.site.run("kubernetes-admin", &ambient, route)
    }

    /// Issue the operator kubeconfig under the elevated context.
    fn issue(&self) -> Test {
        let output = self.site.path("operator.kubeconfig");
        let output = output.to_str().ok_or("no path")?;
        let issued = self.elevated(&["kubeconfig", "issue", "--output", output])?;
        assert!(issued.status.success(), "{issued:?}");
        for stream in [&issued.stdout, &issued.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains(ISSUED));
        }
        Ok(())
    }

    /// Run one route with only the issued file as the client configuration.
    fn operate(&self, route: &[&str]) -> Test<Output> {
        let issued = fs::read_to_string(self.site.path("operator.kubeconfig"))?;
        assert!(issued.contains(ISSUED) && !issued.contains(PRINCIPAL));
        self.provider().identity.clear();
        self.site.run(OPERATOR, &issued, route)
    }

    /// Run a route that must fail and leave every membership as it was.
    fn denied(&self, route: &[&str]) -> Test<String> {
        let before = self.provider().memberships.clone();
        let output = self.operate(route)?;
        assert_eq!(output.status.code(), Some(1), "{route:?}: {output:?}");
        assert_eq!(output.stdout, b"", "{route:?}");
        assert_eq!(self.provider().memberships, before, "{route:?}");
        Ok(String::from_utf8(output.stderr)?)
    }
}

#[test]
#[trace("FR-055-AC-1", "FR-102-AC-1", "FR-151-AC-1")]
fn the_issued_kubeconfig_administers_its_tenant() -> Test {
    let operated = Operated::new(&[LOOKUP, READ, WRITE])?;
    operated.issue()?;
    let person = "person@example.test";

    let added = operated.operate(&["tenant", "add", person, "--tenant", TENANT])?;
    assert!(added.status.success(), "{added:?}");
    assert!(operated.provider().is_member(USER));

    let listed = operated.operate(&["tenant", "list", person])?;
    assert!(listed.status.success(), "{listed:?}");
    let text = String::from_utf8(listed.stdout)?;
    assert!(text.contains(TENANT) && !text.contains(UNLISTED), "{text}");

    let removed = operated.operate(&["tenant", "remove", person, "--tenant", TENANT])?;
    assert!(removed.status.success(), "{removed:?}");
    let provider = operated.provider();
    assert_eq!(
        provider.memberships,
        Memberships::from([(OUTSIDER, UNLISTED, "member".to_owned())])
    );
    assert_eq!(provider.forbidden, [] as [String; 0]);
    drop(provider);
    // The operator needs no `kubectl` right for its routes.
    assert!(!operated.site.path("forbidden").exists());
    Ok(())
}

#[test]
#[trace("FR-055-AC-1", "FR-101-AC-2")]
fn a_wrong_tenant_or_a_missing_scope_changes_no_membership() -> Test {
    let operated = Operated::new(&[LOOKUP, READ, WRITE])?;
    operated.issue()?;
    let person = "person@example.test";
    let outsider = "outsider@example.test";

    operated.denied(&["tenant", "add", person, "--tenant", UNLISTED])?;
    assert_eq!(operated.provider().identity, [] as [String; 0]);
    operated.denied(&["tenant", "remove", outsider, "--tenant", UNLISTED])?;
    assert_eq!(operated.provider().identity, [] as [String; 0]);
    for route in [
        ["tenant", "remove", outsider, "--tenant", TENANT].as_slice(),
        &["tenant", "set-default", outsider, "--tenant", TENANT],
        &["tenant", "list", outsider],
    ] {
        let cause = operated.denied(route)?;
        assert!(cause.contains("No user matched"), "{route:?}: {cause}");
        assert!(!cause.contains(UNLISTED), "{cause}");
    }

    operated.provider().granted = BTreeSet::from([LOOKUP, READ]);
    operated.denied(&["tenant", "add", person, "--tenant", TENANT])?;
    assert_eq!(operated.provider().identity, [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-045-AC-14", "FR-055-AC-1", "FR-150-AC-5", "FR-150-AC-6")]
fn recovery_and_issuance_need_the_elevated_context() -> Test {
    let operated = Operated::new(&[LOOKUP, READ, WRITE])?;
    operated.issue()?;
    let second = operated.site.path("second.kubeconfig");
    let output = second.to_str().ok_or("no path")?;
    for route in [
        ["reset-admin"].as_slice(),
        &["kubeconfig", "issue", "--output", output],
        &["kubeconfig", "rotate", "--force"],
    ] {
        let cause = operated.denied(route)?;
        assert!(cause.contains("elevated context"), "{route:?}: {cause}");
        assert_eq!(operated.provider().identity, [] as [String; 0]);
        // The refusal precedes every cluster step after the read of the configuration.
        assert_eq!(
            fs::read_to_string(operated.site.path("steps"))?
                .lines()
                .count(),
            1
        );
    }
    assert!(!second.exists());

    let recovered = operated.elevated(&["reset-admin"])?;
    assert!(recovered.status.success(), "{recovered:?}");
    let steps = fs::read_to_string(operated.site.path("steps"))?;
    assert!(steps.lines().any(|step| step.contains(" exec ")), "{steps}");

    let routine = operated.elevated(&["tenant", "list", "person@example.test"])?;
    assert_eq!(routine.status.code(), Some(1), "{routine:?}");
    let provider = operated.provider();
    assert_eq!(provider.identity, [] as [String; 0]);
    assert!(provider.tokens.is_empty());
    Ok(())
}
