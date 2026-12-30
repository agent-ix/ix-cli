// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Read-only preview, render classification and redaction evidence.

use std::collections::BTreeSet;

use ix_cluster::{Cluster, Environment, Target};
use ix_discovery::Namespace;
use ix_trace_rs::trace;
use tempfile::TempDir;

use super::*;

/// Preview `demo` through the bound cluster context, as a host does.
fn preview(
    root: &Path,
    provider: &Provider,
    mode: PreviewMode,
) -> Result<Vec<Preview>, Box<dyn std::error::Error>> {
    let lock_root = root.join("locks");
    let cluster = Cluster::connect(
        provider,
        Target::try_new(Some("example".as_ref()))?,
        Environment {
            docker_context: None,
            docker_host: Some("unix:///synthetic/docker.sock".as_ref()),
            kubeconfig: None,
            lock_root: &lock_root,
        },
    )?;
    let bound = cluster.deployment_context()?;
    Ok(Helm::new(provider).preview(bound.context(), source(root, &["demo"], None)?, mode)?)
}

fn config(name: &str, value: &str) -> String {
    object(
        "demo",
        "v1",
        "ConfigMap",
        name,
        &format!("data:\n  value: {value}\n"),
    )
}

#[test]
#[trace("FR-114-AC-5")]
fn a_preview_without_served_api_needs_never_opens_the_api() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let provider = Provider::rendering(config("settings", "wanted"));
    let lock_root = root.path().join("locks");
    let cluster = Cluster::connect(
        &provider,
        Target::try_new(Some("example".as_ref()))?,
        Environment {
            docker_context: None,
            docker_host: Some("unix:///synthetic/docker.sock".as_ref()),
            kubeconfig: None,
            lock_root: &lock_root,
        },
    )?;
    let bound = cluster.deployment_context()?;
    for mode in [PreviewMode::Plan, PreviewMode::Diff, PreviewMode::DryRun] {
        let rows = Helm::new(&provider).preview_verified(
            bound.context(),
            || Err(Box::<dyn std::error::Error>::from("the API was opened")),
            source(root.path(), &["demo"], None)?,
            mode,
        )?;
        assert_eq!(rows.len(), 1);
    }
    Ok(())
}

#[test]
#[trace("FR-19491-AC-5")]
fn openshell_preview_refuses_missing_agent_sandbox_discovery() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let plan = source(root.path(), &["demo"], None)?.map_releases(|mut release| {
        release.grant = Some(crate::grant::Grant::OpenShell);
        release.authority = Some(Box::new(()));
        assert_eq!(
            release.binding().grant,
            Some(crate::grant::Grant::OpenShell)
        );
        Ok(release)
    })?;
    let provider = Provider::rendering(config("settings", "wanted"));
    let lock_root = root.path().join("locks");
    let cluster = Cluster::connect(
        &provider,
        Target::try_new(Some("example".as_ref()))?,
        Environment {
            docker_context: None,
            docker_host: Some("unix:///synthetic/docker.sock".as_ref()),
            kubeconfig: None,
            lock_root: &lock_root,
        },
    )?;
    let bound = cluster.deployment_context()?;
    let api = crate::synthetic::Api::new();
    let error = Helm::new(&provider)
        .preview_verified(
            bound.context(),
            || Ok::<_, DeployError>(Box::new(api)),
            plan,
            PreviewMode::DryRun,
        )
        .err()
        .ok_or("preview accepted an unavailable Agent Sandbox API")?;
    assert_eq!(error.code(), DeployErrorCode::Unavailable);
    assert!(error.to_string().contains("required Agent Sandbox API"));
    Ok(())
}

#[test]
#[trace(
    "FR-109-AC-2",
    "FR-114-AC-1",
    "FR-114-AC-2",
    "FR-114-AC-4",
    "FR-054-AC-2"
)]
fn native_diff_compares_the_mode_specific_render_with_the_exact_revision() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let wanted = config("settings", "wanted");
    let live = || Provider::rendering(&*wanted).deployed("apps", &*wanted);
    let pending = |status: &str| {
        let mut provider = live();
        provider.list = provider.list.map(|rows| rows.replace("deployed", status));
        provider
    };
    let mut absent = Provider::rendering(&*wanted);
    absent.upgrade = "invalid: [".to_owned();
    let mut upgrade_only = live();
    upgrade_only.install = config("settings", "install");
    let mut unreadable = live();
    unreadable.manifest = None;
    let mut unlisted = live();
    unlisted.list = None;
    let cases = [
        ("absent", absent, Change::Install),
        ("equal upgrade render", upgrade_only, Change::Unchanged),
        (
            "changed content",
            live().deployed("apps", config("settings", "applied")),
            Change::Upgrade,
        ),
        (
            "pruned object",
            live().deployed("apps", [&*wanted, &*config("removed", "x")].concat()),
            Change::Upgrade,
        ),
        ("unreadable revision", unreadable, Change::Indeterminate),
        ("unreadable list", unlisted, Change::Indeterminate),
        (
            "pending install",
            pending("pending-install"),
            Change::Indeterminate,
        ),
        (
            "uninstalling",
            pending("uninstalling"),
            Change::Indeterminate,
        ),
        (
            "foreign namespace",
            live().deployed("elsewhere", &*wanted),
            Change::Indeterminate,
        ),
    ];
    for (name, mut provider, expected) in cases {
        for major in [3, 4] {
            provider.major = major;
            let rows = preview(root.path(), &provider, PreviewMode::Diff)?;
            assert_eq!(
                rows.first().and_then(|row| row.change),
                Some(expected),
                "{name} under Helm {major}"
            );
        }
        assert!(
            provider.verbs().iter().all(|verb| matches!(
                verb.as_str(),
                "list --max" | "get manifest" | "get hooks" | "template demo"
            )),
            "{name}: {:?}",
            provider.verbs()
        );
        for call in provider.calls.borrow().iter() {
            let bound = call
                .args
                .windows(2)
                .any(|pair| pair == ["--kube-context", "kind-example"]);
            assert_eq!(
                bound,
                call.args.first().is_some_and(|verb| verb != "template")
            );
            assert!(
                call.args
                    .windows(2)
                    .any(|pair| pair == ["--namespace", "apps"])
            );
        }
    }
    let provider = Provider::rendering(&*wanted);
    let rows = preview(root.path(), &provider, PreviewMode::Plan)?;
    assert_eq!(rows.first().and_then(|row| row.change), None);
    assert!(
        provider.verbs().is_empty(),
        "a source plan reads no release"
    );
    Ok(())
}

#[test]
#[trace("FR-114-AC-1", "FR-114-AC-2", "FR-054-AC-2")]
fn dry_run_validates_the_observed_mode_and_refuses_an_unknown_one() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let wanted = config("settings", "wanted");
    let mut provider = Provider::rendering(&*wanted).deployed("apps", &*wanted);
    provider.install = "invalid: [".to_owned();
    let rows = preview(root.path(), &provider, PreviewMode::DryRun)?;
    assert_eq!(
        rows.first().and_then(|row| row.change),
        Some(Change::Upgrade)
    );
    provider.list = None;
    let refused = preview(root.path(), &provider, PreviewMode::DryRun)
        .err()
        .and_then(|error| error.downcast::<DeployError>().ok());
    assert_eq!(
        refused.map(|error| error.code()),
        Some(DeployErrorCode::Indeterminate)
    );
    Ok(())
}

#[test]
#[trace("FR-108-AC-2", "FR-114-AC-3")]
fn reports_and_failures_never_carry_provider_or_manifest_payloads() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    write(
        &root.path().join("config/values.d/demo.yaml"),
        format!("password: {SENTINEL}\n"),
    )?;
    let secret = object(
        "demo",
        "v1",
        "Secret",
        "demo",
        &format!("stringData:\n  password: {SENTINEL}\n"),
    );
    let previous = secret.replace("password:", "former:");
    let provider = Provider::rendering(&*secret).deployed("apps", previous);
    for mode in [PreviewMode::Plan, PreviewMode::Diff, PreviewMode::DryRun] {
        let rows = preview(root.path(), &provider, mode)?;
        let text = format!("{rows:?}{}", serde_json::to_string(&rows)?);
        assert!(!text.contains(SENTINEL));
        assert!(text.contains("values.d/demo.yaml"));
    }
    let mut refused = Provider::rendering(&*secret);
    refused.refuse_render = true;
    let malformed = format!("apiVersion: v1\nkind: {SENTINEL}\nmetadata: [{SENTINEL}\n");
    for provider in [refused, Provider::rendering(malformed)] {
        let error = preview(root.path(), &provider, PreviewMode::DryRun)
            .err()
            .ok_or_else(|| io::Error::other("expected a refusal"))?;
        assert!(!format!("{error}{error:?}").contains(SENTINEL));
    }
    Ok(())
}

#[test]
#[trace("FR-112-AC-1", "FR-112-AC-3")]
fn upgrade_scope_selects_upgrade_hooks_with_their_exact_deletion_policies() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let plan = source(root.path(), &["demo"], None)?;
    let release = first(&plan)?;
    let hook = |name: &str, phase: &str, policy: &str| {
        let policy = if policy.is_empty() {
            String::new()
        } else {
            format!("    helm.sh/hook-delete-policy: {policy}\n")
        };
        object(
            "demo",
            "batch/v1",
            "Job",
            name,
            &format!("  annotations:\n    helm.sh/hook: {phase}\n{policy}"),
        )
    };
    let text = [
        hook("installed", "post-install", ""),
        hook(
            "upgraded",
            "pre-upgrade,post-upgrade",
            "hook-succeeded, hook-failed",
        ),
        hook("both", "pre-install,pre-upgrade", ""),
        hook("tested", "test", ""),
        config("settings", "wanted"),
    ]
    .concat();
    let scope = |text: &str, mode| Helm::new(&Provider::rendering(text)).render(release, mode);
    let selected = |mode| -> Result<_, DeployError> {
        let scope = scope(&text, mode)?;
        assert_eq!(scope.mode(), mode);
        Ok(scope
            .objects()
            .map(|key| (key.name().to_owned(), scope.hook(key).cloned()))
            .collect::<Vec<_>>())
    };
    let default = Some(BTreeSet::from([HookDeletion::BeforeCreation]));
    assert_eq!(
        selected(RenderMode::Install)?,
        [
            ("both".to_owned(), default.clone()),
            ("installed".to_owned(), default.clone()),
            ("settings".to_owned(), None),
        ]
    );
    assert_eq!(
        selected(RenderMode::Upgrade)?,
        [
            ("both".to_owned(), default),
            (
                "upgraded".to_owned(),
                Some(BTreeSet::from([
                    HookDeletion::Succeeded,
                    HookDeletion::Failed
                ]))
            ),
            ("settings".to_owned(), None),
        ]
    );
    for unknown in [
        hook("odd", "mid-upgrade", ""),
        hook("odd", "pre-upgrade", "sometimes"),
    ] {
        assert_eq!(
            code(scope(&unknown, RenderMode::Upgrade)),
            Some(DeployErrorCode::Invalid)
        );
    }
    let duplicate = config("settings", "one").repeat(2);
    assert_eq!(
        code(scope(&duplicate, RenderMode::Upgrade)),
        Some(DeployErrorCode::Conflict)
    );
    Ok(())
}

#[test]
#[trace("FR-106-AC-1", "FR-114-AC-2")]
fn a_release_uses_the_inputs_captured_before_the_checkout_changed() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let checkout = root.path().join("dev/demo");
    write(&checkout.join("Makefile"), "build:\n")?;
    let provider = Provider::rendering(config("settings", "wanted"));
    let before = source(root.path(), &["demo"], None)?;
    write(
        &checkout.join("helm/Chart.yaml"),
        "name: replaced\nversion: 9.9.9\n",
    )?;
    write(&checkout.join("helm/values.yaml"), "value: edited\n")?;
    write(&checkout.join("helm/templates/new.yaml"), "edited")?;
    write(
        &checkout.join("ix-local.secrets.yaml"),
        "secrets:\n  - name: added\n    keys:\n      - secretKey: value\n        generate: uuidV4\n",
    )?;
    write(
        &checkout.join("Makefile"),
        "build:\nkind-load:\n\tkind load docker-image x --name $(IX_KIND_CLUSTER_NAME)\n",
    )?;
    let release = first(&before)?;
    Helm::new(&provider).render(release, RenderMode::Install)?;
    assert_eq!(
        fs::read_to_string(release.chart().join("Chart.yaml"))?,
        CHART
    );
    assert_eq!(
        fs::read_to_string(release.chart().join("values.yaml"))?,
        "value: default\n"
    );
    assert!(!release.chart().join("templates").exists());
    assert_eq!(
        provider
            .calls
            .borrow()
            .first()
            .map(|call| call.values.clone()),
        Some(vec!["value: default\n".to_owned()])
    );
    assert!(release.secret_contracts().is_empty());
    assert!(!release.requires_local_build());
    assert_eq!(release.key().namespace(), &Namespace::try_new("apps")?);
    Ok(())
}
