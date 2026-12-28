// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The `auth` release deploys the exact scoped operator objects and no other access object.

use aws_lc_rs::digest::{SHA256, digest};
use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::*;
use crate::synthetic::with_record;

const REVIEWER: &str = "auth-service-operator-234d8e2970ba";

/// File name and body of each object that the scoped identity and auth-service charts render.
#[allow(
    clippy::too_many_lines,
    reason = "one literal holds the whole rendered profile"
)]
fn profile() -> Vec<(&'static str, Value)> {
    let rbac = "rbac.authorization.k8s.io/v1";
    let binding = |kind: &str, role: &str, name: &str, subject: (&str, &str)| {
        json!({
            "apiVersion": rbac, "kind": kind, "metadata": {"name": name},
            "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": role, "name": name},
            "subjects": [{"kind": "ServiceAccount", "name": subject.1, "namespace": subject.0}],
        })
    };
    let within = |mut object: Value, namespace: &str| {
        object["metadata"]["namespace"] = namespace.into();
        object
    };
    let operator = ("system", "ix-cli-admin");
    vec![
        (
            "account",
            json!({
                "apiVersion": "v1", "kind": "ServiceAccount",
                "metadata": {
                    "name": "ix-cli-admin", "namespace": "system",
                    "labels": {"app.kubernetes.io/name": "identity", "agent-ix.org/spec-ref": "FR-034"},
                    "annotations": {"agent-ix.org/purpose": "FR-150 scoped operator"},
                },
            }),
        ),
        (
            "token",
            json!({
                "apiVersion": "v1", "kind": "Secret",
                "metadata": {
                    "name": "ix-cli-admin-token", "namespace": "system",
                    "annotations": {"kubernetes.io/service-account.name": "ix-cli-admin"},
                },
                "type": "kubernetes.io/service-account-token",
            }),
        ),
        (
            "token-role",
            json!({
                "apiVersion": rbac, "kind": "Role",
                "metadata": {"name": "ix-cli-operator-token", "namespace": "system"},
                "rules": [{
                    "apiGroups": [""], "resources": ["serviceaccounts/token"],
                    "resourceNames": ["ix-cli-admin"], "verbs": ["create"],
                }],
            }),
        ),
        (
            "token-binding",
            within(
                binding("RoleBinding", "Role", "ix-cli-operator-token", operator),
                "system",
            ),
        ),
        (
            "proxy-role",
            json!({
                "apiVersion": rbac, "kind": "Role",
                "metadata": {"name": "ix-cli-operator-proxy", "namespace": "auth"},
                "rules": [
                    {
                        "apiGroups": [""], "resources": ["services/proxy"],
                        "resourceNames": ["http:auth-service:80"], "verbs": ["create"],
                    },
                    {
                        "apiGroups": [""], "resources": ["services/proxy"],
                        "resourceNames": ["http:identity:80"],
                        "verbs": ["get", "create", "patch", "delete"],
                    },
                ],
            }),
        ),
        (
            "proxy-binding",
            within(
                binding("RoleBinding", "Role", "ix-cli-operator-proxy", operator),
                "auth",
            ),
        ),
        (
            "exchange",
            json!({
                "apiVersion": "v1", "kind": "ServiceAccount",
                "metadata": {"name": "auth-service-operator-exchange", "namespace": "auth"},
                "automountServiceAccountToken": true,
            }),
        ),
        (
            "reviewer",
            json!({
                "apiVersion": rbac, "kind": "ClusterRole", "metadata": {"name": REVIEWER},
                "rules": [{
                    "apiGroups": ["authentication.k8s.io"], "resources": ["tokenreviews"],
                    "verbs": ["create"],
                }],
            }),
        ),
        (
            "reviewer-binding",
            binding(
                "ClusterRoleBinding",
                "ClusterRole",
                REVIEWER,
                ("auth", "auth-service-operator-exchange"),
            ),
        ),
    ]
}

/// Paths of the profile objects in the Kubernetes API.
fn paths() -> [String; 9] {
    let rbac = "/apis/rbac.authorization.k8s.io/v1";
    [
        "/api/v1/namespaces/system/serviceaccounts/ix-cli-admin".to_owned(),
        "/api/v1/namespaces/system/secrets/ix-cli-admin-token".to_owned(),
        format!("{rbac}/namespaces/system/roles/ix-cli-operator-token"),
        format!("{rbac}/namespaces/system/rolebindings/ix-cli-operator-token"),
        format!("{rbac}/namespaces/auth/roles/ix-cli-operator-proxy"),
        format!("{rbac}/namespaces/auth/rolebindings/ix-cli-operator-proxy"),
        "/api/v1/namespaces/auth/serviceaccounts/auth-service-operator-exchange".to_owned(),
        format!("{rbac}/clusterroles/{REVIEWER}"),
        format!("{rbac}/clusterrolebindings/{REVIEWER}"),
    ]
}

/// Write one checkout whose release has the name of its service.
pub(super) fn checkout(
    fixture: &Fixture,
    service: &str,
    namespace: &str,
    objects: &[(&str, Value)],
) -> Test {
    let texts = objects
        .iter()
        .map(|(name, object)| (*name, object.to_string()))
        .collect::<Vec<_>>();
    let mut templates = vec![("config", CONFIG)];
    templates.extend(texts.iter().map(|(name, text)| (*name, text.as_str())));
    fixture.chart(service, &templates)?;
    write(
        &fixture
            .root
            .path()
            .join(format!("dev/{service}/helm/Chart.yaml")),
        CHART
            .replace("apps", namespace)
            .replace("name: demo", &format!("name: {service}")),
    )?;
    Ok(())
}

/// Give the chart of a checkout another name than its release.
pub(super) fn rename_chart(fixture: &Fixture, service: &str) -> Test {
    let path = fixture
        .root
        .path()
        .join(format!("dev/{service}/helm/Chart.yaml"));
    let text = fs::read_to_string(&path)?;
    write(
        &path,
        text.replace(&format!("name: {service}"), "name: demo"),
    )?;
    Ok(())
}

/// Halt one release of a checkout, whose chart has the name of the release.
pub(super) fn halt(
    fixture: &mut Fixture,
    name: &str,
    namespace: &str,
) -> Result<HaltReport, Box<dyn std::error::Error>> {
    let mut releases = targets(&[(name, namespace)])?;
    for release in &mut releases {
        name.clone_into(&mut release.chart);
    }
    fixture.session(|session, _, _| session.halt(&releases, false))
}

/// Cause of the refusal of one plan that must write nothing.
pub(super) fn refusal(
    service: &str,
    namespace: &str,
    objects: &[(&str, Value)],
) -> Result<String, String> {
    let run = || -> Result<String, Box<dyn std::error::Error>> {
        let mut fixture = Fixture::new(None)?;
        checkout(&fixture, service, namespace, objects)?;
        let error = fixture.apply(&[service]).err().ok_or("not refused")?;
        assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
        Ok(error.to_string())
    };
    run().map_err(|error| error.to_string())
}

pub(super) fn installs_and_halts_the_whole_profile(helm: Option<&Path>) -> Test {
    let mut fixture = Fixture::new(helm)?;
    checkout(&fixture, "auth", "auth", &profile())?;
    let reports = fixture.apply(&["auth"])?;
    assert_eq!(outcomes(&reports), [Outcome::Converged], "{reports:?}");
    {
        let state = fixture.api.state();
        for path in paths() {
            assert!(state.get(&path).is_some(), "{path}");
        }
        assert!(state.get("/api/v1/namespaces/system").is_some());
        let role = state.get(&format!(
            "/apis/rbac.authorization.k8s.io/v1/clusterroles/{REVIEWER}"
        ));
        assert_eq!(text(role, "/metadata/namespace"), None);
        assert_eq!(state.unguarded, [] as [String; 0]);
    }
    fixture.api.take_writes();
    assert_eq!(outcomes(&fixture.apply(&["auth"])?), [Outcome::Unchanged]);
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);

    let report = halt(&mut fixture, "auth", "auth")?;
    assert!(report.succeeded(), "{report:?}");
    let state = fixture.api.state();
    for path in paths() {
        assert!(state.get(&path).is_none(), "{path}");
    }
    assert_eq!(state.unguarded, [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-215-AC-1")]
fn the_auth_release_installs_and_halts_the_whole_operator_profile() -> Test {
    installs_and_halts_the_whole_profile(None)
}

#[test]
#[trace("FR-215-AC-1")]
fn the_cluster_scoped_name_is_derived_from_the_release() {
    let digest = digest(&SHA256, b"auth/auth");
    let suffix = digest
        .as_ref()
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    assert_eq!(REVIEWER, format!("auth-service-operator-{suffix}"));
}

#[test]
#[trace("FR-215-AC-2")]
fn a_changed_operator_object_refuses_the_plan() -> Test {
    let changes: [(&str, &str, Value); 13] = [
        ("token-role", "/rules/0/resourceNames", json!(["*"])),
        ("proxy-role", "/rules/1/verbs", json!(["*"])),
        ("proxy-role", "/rules/0/resources", json!(["pods/exec"])),
        ("reviewer", "/rules/0/resources", json!(["*"])),
        ("reviewer", "/aggregationRule", json!({})),
        (
            "reviewer",
            "/metadata/labels",
            json!({"rbac.authorization.k8s.io/aggregate-to-view": "true"}),
        ),
        ("token-binding", "/subjects/0/name", json!("default")),
        ("proxy-binding", "/roleRef/name", json!("admin")),
        ("reviewer-binding", "/subjects/0/namespace", json!("apps")),
        ("token", "/type", json!("Opaque")),
        ("token", "/stringData", json!({"token": "chosen"})),
        (
            "account",
            "/metadata/annotations",
            json!({"helm.sh/resource-policy": "keep"}),
        ),
        (
            "exchange",
            "/metadata/annotations",
            json!({"helm.sh/hook": "pre-install"}),
        ),
    ];
    for (name, pointer, value) in changes {
        let mut objects = profile();
        let object = objects
            .iter_mut()
            .find(|(entry, _)| *entry == name)
            .map(|(_, object)| object)
            .ok_or("no such object")?;
        let (parent, field) = pointer.rsplit_once('/').ok_or("no field")?;
        object.pointer_mut(parent).ok_or("no parent")?[field] = value;
        let cause = refusal("auth", "auth", &objects)?;
        assert!(
            cause.contains("changes an object of the scoped operator profile"),
            "{name}{pointer}: {cause}"
        );
    }
    let mut objects = profile();
    for (name, object) in &mut objects {
        if *name == "proxy-role"
            && let Some(rules) = object["rules"].as_array_mut()
        {
            rules.push(json!({"apiGroups": [""], "resources": ["secrets"], "verbs": ["get"]}));
        }
    }
    let cause = refusal("auth", "auth", &objects)?;
    assert!(cause.contains("changes an object"), "{cause}");
    Ok(())
}

#[test]
#[trace("FR-215-AC-3")]
fn a_partial_operator_profile_refuses_the_plan() -> Test {
    for missing in 0..profile().len() {
        let mut objects = profile();
        let (name, _) = objects.remove(missing);
        let cause = refusal("auth", "auth", &objects)?;
        assert!(cause.contains("only a part"), "{name}: {cause}");
    }
    Ok(())
}

#[test]
#[trace("FR-215-AC-4", "FR-112-AC-1")]
fn only_the_auth_release_holds_the_operator_profile() -> Test {
    for (service, namespace) in [("demo", "auth"), ("auth", "apps")] {
        let cause = refusal(service, namespace, &profile())?;
        assert!(cause.contains("outside the admitted"), "{cause}");
    }
    let mut fixture = Fixture::new(None)?;
    checkout(&fixture, "auth", "auth", &profile())?;
    rename_chart(&fixture, "auth")?;
    let cause = fixture.apply(&["auth"]).err().ok_or("not refused")?;
    assert!(
        cause.to_string().contains("outside the admitted"),
        "{cause}"
    );
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);

    let role = |kind: &str, name: &str, namespace: Option<&str>, resource: &str| {
        let mut role = json!({
            "apiVersion": "rbac.authorization.k8s.io/v1", "kind": kind, "metadata": {"name": name},
            "rules": [{"apiGroups": [""], "resources": [resource], "verbs": ["create"]}],
        });
        if let Some(namespace) = namespace {
            role["metadata"]["namespace"] = namespace.into();
        }
        role
    };
    for object in [
        role("Role", "identity-admin-exec", Some("auth"), "pods/exec"),
        role("ClusterRole", "reader", None, "secrets"),
        json!({"apiVersion": "v1", "kind": "ConfigMap",
               "metadata": {"name": "other", "namespace": "system"}}),
        // The policy that an earlier identity chart rendered beside its exec role.
        json!({"apiVersion": "kyverno.io/v1", "kind": "ClusterPolicy",
               "metadata": {"name": "ix-cli-admin-exec"}, "spec": {"rules": []}}),
    ] {
        let mut objects = profile();
        objects.push(("extra", object));
        let cause = refusal("auth", "auth", &objects)?;
        assert!(cause.contains("outside the admitted"), "{cause}");
    }

    let mut fixture = Fixture::new(None)?;
    checkout(&fixture, "auth", "auth", &profile())?;
    let (root, api) = (fixture.root.path().to_owned(), fixture.api.clone());
    let result = fixture.session(|_, host, cluster| {
        let mut plan = planned_for(cluster, &root, &["auth"], |_| {})?;
        for release in &mut plan.releases {
            release.authority = Some(Box::new(()));
        }
        Helm::new(host).prepare_apply(&api, plan).map(drop)
    });
    let cause = result.err().ok_or("not refused")?.to_string();
    assert!(cause.contains("outside the admitted"), "{cause}");
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-215-AC-5", "FR-112-AC-2")]
fn a_foreign_operator_object_survives_the_plan() -> Test {
    for path in paths() {
        let mut fixture = Fixture::new(None)?;
        checkout(&fixture, "auth", "auth", &profile())?;
        let foreign = json!({"metadata": {"name": "foreign", "labels": {"owner": "other"}}});
        fixture.api.state().insert(&path, foreign);
        fixture.api.take_writes();
        let cause = fixture.apply(&["auth"]).err().ok_or("not refused")?;
        assert!(cause.to_string().contains("ownership"), "{path}: {cause}");
        assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
        let state = fixture.api.state();
        assert_eq!(
            text(state.get(&path), "/metadata/labels/owner"),
            Some("other")
        );
    }
    Ok(())
}

/// The recorded revision `number`, which Helm deployed without the intent of IX.
fn deployed_by_helm(secret: &Value, number: u32) -> Result<Value, Box<dyn std::error::Error>> {
    let mut secret = with_record(secret, |record| record["version"] = json!(number))?;
    secret["metadata"]["name"] = json!(format!("sh.helm.release.v1.auth.v{number}"));
    if let Some(labels) = secret["metadata"]["labels"].as_object_mut() {
        labels.remove("ix.agent-ix.org/intent");
        labels.insert("version".to_owned(), json!(number.to_string()));
    }
    Ok(secret)
}

#[test]
#[trace("FR-215-AC-6")]
fn a_release_with_the_exec_role_needs_one_upgrade_with_helm() -> Test {
    const REVISIONS: &str = "/api/v1/namespaces/auth/secrets/sh.helm.release.v1.auth";
    const ROLE: &str =
        "/apis/rbac.authorization.k8s.io/v1/namespaces/auth/roles/identity-admin-exec";
    let role = json!({
        "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "Role",
        "metadata": {
            "name": "identity-admin-exec", "namespace": "auth",
            "labels": {"app.kubernetes.io/managed-by": "Helm"},
            "annotations": {
                "meta.helm.sh/release-name": "auth", "meta.helm.sh/release-namespace": "auth",
            },
        },
        "rules": [{"apiGroups": [""], "resources": ["pods/exec"], "verbs": ["create"]}],
    });
    let (first, second) = (format!("{REVISIONS}.v1"), format!("{REVISIONS}.v2"));
    let mut fixture = Fixture::new(None)?;
    checkout(&fixture, "auth", "auth", &profile())?;
    fixture.apply(&["auth"])?;
    let complete = fixture
        .api
        .state()
        .get(&first)
        .cloned()
        .ok_or("no revision")?;
    let earlier = with_record(&deployed_by_helm(&complete, 1)?, |record| {
        if let Some(Value::String(manifest)) = record.get_mut("manifest") {
            *manifest = format!("{manifest}---\n# Source: auth/templates/exec.yaml\n{role}\n");
        }
    })?;
    fixture.api.state().insert(&first, earlier);
    fixture.api.state().insert(ROLE, role);
    fixture.api.take_writes();

    for present in [true, false] {
        if !present {
            fixture.api.state().remove(ROLE);
        }
        let applied = fixture.apply(&["auth"]);
        assert!(
            applied
                .as_ref()
                .map_or(true, |reports| outcomes(reports) == [Outcome::Failed]),
            "{present}: {applied:?}"
        );
        let halted = halt(&mut fixture, "auth", "auth");
        assert!(
            halted.as_ref().map_or(true, |report| !report.succeeded()),
            "{present}: {halted:?}"
        );
        assert_eq!(fixture.api.take_writes(), [] as [String; 0], "{present}");
    }

    {
        let mut state = fixture.api.state();
        let past = with_state(state.get(&first).ok_or("no revision")?, "superseded")?;
        state.insert(&first, past);
        state.insert(&second, deployed_by_helm(&complete, 2)?);
    }
    assert_eq!(outcomes(&fixture.apply(&["auth"])?), [Outcome::Converged]);
    assert_eq!(outcomes(&fixture.apply(&["auth"])?), [Outcome::Unchanged]);
    let report = halt(&mut fixture, "auth", "auth")?;
    assert!(report.succeeded(), "{report:?}");
    let state = fixture.api.state();
    for path in paths() {
        assert!(state.get(&path).is_none(), "{path}");
    }
    Ok(())
}
