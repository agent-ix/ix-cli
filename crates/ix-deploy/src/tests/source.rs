// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Source selection, values, dependency and build-target evidence.

use std::collections::BTreeSet;
use std::io;

use ix_discovery::Namespace;
use ix_trace_rs::trace;
use tempfile::TempDir;

use super::*;

const APP: &str = "name: app\ndependencies:\n  - name: child\n    version: 1.0.0\n";

#[test]
#[trace(
    "FR-106-AC-1",
    "FR-106-AC-4",
    "FR-108-AC-1",
    "FR-108-AC-3",
    "FR-114-AC-2"
)]
fn source_override_and_value_order_through_real_helm_argument_builder() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "standalone")?;
    project(root.path(), "child")?;
    write(&root.path().join("dev/app/helm/app/Chart.yaml"), APP)?;
    write(
        &root.path().join("dev/app/helm/app/values-demo.yaml"),
        "global:\n  repository: true\nchild:\n  value: app\n",
    )?;
    write(
        &root.path().join("config/values.d/app.yaml"),
        "child:\n  value: site\n",
    )?;
    let plan = source(
        root.path(),
        &["standalone", "app"],
        Some(Namespace::try_new("preview")?),
    )?;
    let report = plan.preview(None)?;
    assert_eq!(report.len(), 2);
    assert!(
        report
            .iter()
            .all(|row| row.key.namespace().as_str() == "preview")
    );
    let child = plan
        .releases()
        .iter()
        .find(|release| release.key().name().as_str() == "child")
        .ok_or_else(|| io::Error::other("no planned child"))?;
    let fixture = Provider::rendering(deployment("child", "child"));
    let scope = Helm::new(&fixture).render(child, RenderMode::Install)?;
    assert_eq!(
        scope
            .objects()
            .map(|object| object.namespace().as_str())
            .collect::<Vec<_>>(),
        ["preview"]
    );
    let calls = fixture.calls.borrow();
    let call = calls
        .first()
        .ok_or_else(|| io::Error::other("no render call"))?;
    assert_eq!(
        call.values,
        [
            "value: default\n",
            "global:\n  repository: true\nvalue: app\n",
            "value: site\n"
        ]
    );
    let set_strings = call.args.iter().position(|arg| arg == "--set-string");
    assert!(call.args.iter().rposition(|arg| arg == "--values") < set_strings);
    assert!(
        call.args
            .contains(&"global.imageTag=sample\\,v=evil".to_owned())
    );
    Ok(())
}

#[test]
#[trace("FR-108-AC-2", "FR-112-AC-1", "FR-114-AC-3")]
fn malformed_values_and_rendered_scope_refuse_without_exposing_payload() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "one")?;
    write(
        &root.path().join("config/values.d/two.yaml"),
        format!("[{SENTINEL}]\n"),
    )?;
    let error = source(root.path(), &["missing", "two"], None)
        .err()
        .ok_or_else(|| io::Error::other("expected values refusal"))?;
    assert!(error.to_string().contains("two.yaml"));
    assert!(!error.to_string().contains(SENTINEL));
    let plan = source(root.path(), &["one"], None)?;
    let elsewhere = object("one", "apps/v1", "Deployment", "one", "  namespace: auth\n");
    assert_eq!(
        code(Helm::new(&Provider::rendering(elsewhere)).render(first(&plan)?, RenderMode::Install)),
        Some(DeployErrorCode::Conflict)
    );
    let crd = object(
        "one",
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        "traps.synthetic.invalid",
        "",
    );
    assert_eq!(
        code(Helm::new(&Provider::rendering(crd)).render(first(&plan)?, RenderMode::Install)),
        Some(DeployErrorCode::Invalid)
    );
    Ok(())
}

#[test]
#[trace("FR-105-AC-3")]
fn equal_release_names_in_distinct_namespaces_are_distinct_plan_targets() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let one = source(root.path(), &["demo"], None)?;
    let two = source(root.path(), &["demo"], Some(Namespace::try_new("preview")?))?;
    let plan = Plan::new(
        "fixture".to_owned(),
        one.releases.into_iter().chain(two.releases).collect(),
    )?;
    let keys = plan
        .releases()
        .iter()
        .map(|release| {
            (
                release.key().namespace().as_str(),
                release.key().name().as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(keys, [("apps", "demo"), ("preview", "demo")]);
    Ok(())
}

/// Declare one generated Secret and, optionally, a reference to another release's Secret.
fn linked(root: &Path, name: &str, needs: Option<&str>) -> io::Result<()> {
    project(root, name)?;
    let reference = needs.map_or_else(String::new, |other| {
        format!(
            "  - name: {name}-uses\n    keys:\n      - secretKey: value\n        valueFrom:\n          secretKeyRef:\n            namespace: apps\n            name: {other}-gives\n            key: value\n"
        )
    });
    write(
        &root.join(format!("dev/{name}/helm/ix-local.secrets.yaml")),
        format!(
            "secrets:\n  - name: {name}-gives\n    keys:\n      - secretKey: value\n        generate: uuidV4\n{reference}"
        ),
    )
}

#[test]
#[trace("FR-105-AC-2")]
fn releases_order_by_prerequisite_and_refuse_cycles_or_conflicting_inputs() -> Test {
    let root = TempDir::new()?;
    linked(root.path(), "last", Some("middle"))?;
    linked(root.path(), "middle", Some("base"))?;
    linked(root.path(), "base", None)?;
    project(root.path(), "independent")?;
    let selected = ["last", "independent", "middle", "base"];
    let umbrella = images::Umbrella::new()?;
    for _ in 0..2 {
        let releases = umbrella
            .prepared()?
            .releases
            .into_iter()
            .chain(source(root.path(), &selected, None)?.releases)
            .collect();
        let plan = Plan::new("fixture".to_owned(), releases)?;
        assert_eq!(
            plan.releases()
                .iter()
                .map(|release| release.key().name().as_str())
                .collect::<Vec<_>>(),
            ["demo", "independent", "base", "middle", "last"]
        );
    }

    let merged = |tag| -> Result<_, DeployError> {
        let first = planned(root.path(), &["independent"], |_| ())?;
        let second = planned(root.path(), &["independent"], |options| {
            options.image_tag = tag;
        })?;
        Plan::new(
            "fixture".to_owned(),
            first.releases.into_iter().chain(second.releases).collect(),
        )
    };
    assert_eq!(merged("sample,v=evil")?.releases().len(), 1);
    assert_eq!(code(merged("another")), Some(DeployErrorCode::Conflict));

    linked(root.path(), "base", Some("last"))?;
    assert_eq!(
        code(source(root.path(), &selected, None)),
        Some(DeployErrorCode::Conflict)
    );
    Ok(())
}

#[test]
#[trace("FR-106-AC-2")]
fn vendored_dependencies_need_no_resolution_and_offline_needs_refuse() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let chart = root.path().join("dev/demo/helm");
    write(
        &chart.join("Chart.yaml"),
        "name: demo\ndependencies:\n  - name: base\n    version: 2.0.0\n    repository: oci://registry.invalid/charts\n",
    )?;
    let online = |refresh| {
        planned(root.path(), &["demo"], |options| {
            options.offline = false;
            options.refresh = refresh;
        })
    };
    assert_eq!(
        code(source(root.path(), &["demo"], None)),
        Some(DeployErrorCode::Unavailable)
    );
    // A missing dependency is only named by a plan and never rendered unresolved.
    let missing = online(false)?;
    assert_eq!(
        missing
            .preview(None)?
            .first()
            .map(|row| row.prerequisites.clone()),
        Some(vec!["resolved_chart_dependencies"])
    );
    let provider = Provider::rendering(deployment("demo", "demo"));
    let helm = Helm::new(&provider);
    assert_eq!(
        code(helm.render(first(&missing)?, RenderMode::Install)),
        Some(DeployErrorCode::Unavailable)
    );
    assert!(provider.verbs().is_empty());
    assert_eq!(
        code(helm.resolve_dependencies(missing)),
        Some(DeployErrorCode::Unavailable),
        "a resolver that supplies nothing is not a verified resolution"
    );

    let mut provider = Provider::rendering(deployment("demo", "demo"));
    provider.supplies = vec!["base-2.0.0.tgz"];
    let helm = Helm::new(&provider);
    let before = online(false)?;
    let intent = first(&before)?.intent()?;
    let resolved = helm.resolve_dependencies(before)?;
    let release = first(&resolved)?;
    assert!(!release.requires_dependency_resolution());
    assert!(release.chart().join("charts/base-2.0.0.tgz").is_file());
    assert!(!chart.join("charts").exists(), "the checkout is unchanged");
    assert!(
        release.intent()? != intent,
        "resolved bytes change the intent"
    );
    helm.render(release, RenderMode::Install)?;
    assert_eq!(provider.verbs(), ["dependency update", "template demo"]);

    write(&chart.join("charts/base-2.0.0.tgz"), "vendored")?;
    let vendored = Provider::rendering(deployment("demo", "demo"));
    let plan = source(root.path(), &["demo"], None)?;
    Helm::new(&vendored).resolve_dependencies(plan)?;
    assert!(vendored.verbs().is_empty());
    assert!(first(&online(true)?)?.requires_dependency_resolution());
    assert_eq!(
        code(planned(root.path(), &["demo"], |options| options.refresh = true)),
        Some(DeployErrorCode::Unavailable)
    );
    Ok(())
}

#[test]
#[trace("FR-106-AC-2")]
fn dependency_repositories_outside_the_admitted_remotes_never_reach_helm() -> Test {
    for repository in [
        "file:///etc",
        "file://../shared",
        "http://charts.invalid",
        "https://user:secret@charts.invalid",
        "",
    ] {
        let root = TempDir::new()?;
        project(root.path(), "demo")?;
        write(
            &root.path().join("dev/demo/helm/Chart.yaml"),
            format!(
                "name: demo\ndependencies:\n  - name: base\n    version: 2.0.0\n    repository: '{repository}'\n"
            ),
        )?;
        let plan = planned(root.path(), &["demo"], |options| options.offline = false)?;
        let provider = Provider::rendering("");
        assert_eq!(
            code(Helm::new(&provider).resolve_dependencies(plan)),
            Some(DeployErrorCode::Unavailable),
            "{repository}"
        );
        assert!(provider.verbs().is_empty(), "{repository}");
    }
    Ok(())
}

#[test]
#[trace("FR-106-AC-3")]
fn only_a_load_recipe_bound_to_the_selected_cluster_is_admitted() -> Test {
    let bound = "build:\n\tmake image\nkind-load: build\n\t@kind load docker-image $(IMAGE) --name $(IX_KIND_CLUSTER_NAME)\n";
    let ambient = "build:\nkind-load:\n\t@CLUSTER=$$(kubectl config current-context); kind load docker-image x --name platform\n";
    let chained = "build:\nkind-load:\n\tkind load docker-image x --name $(IX_KIND_CLUSTER_NAME); kind load docker-image x --name platform\n";
    let repeated = "build:\nkind-load:\n\tkind load docker-image x --name $(IX_KIND_CLUSTER_NAME) --name=platform\n";
    let build = "verified_local_build";
    let target = "target_bound_image_load";
    for (makefile, expected) in [
        (bound, vec![build]),
        (ambient, vec![build, target]),
        (chained, vec![build, target]),
        (repeated, vec![build, target]),
        ("build:\nkind-load:\n", vec![build, target]),
        ("build:\n", vec![]),
        ("kind-load:\n\tkubectl config current-context\n", vec![]),
    ] {
        let root = TempDir::new()?;
        project(root.path(), "demo")?;
        write(&root.path().join("dev/demo/Makefile"), makefile)?;
        let plan = source(root.path(), &["demo"], None)?;
        assert_eq!(
            plan.preview(None)?
                .first()
                .map(|row| row.prerequisites.clone()),
            Some(expected),
            "{makefile}"
        );
    }
    Ok(())
}

#[test]
#[trace("FR-113-AC-1", "FR-113-AC-2")]
fn source_secret_references_order_releases_and_reserve_helm_storage() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "consumer")?;
    project(root.path(), "producer")?;
    let contract = |name: &str| {
        format!(
            "secrets:\n  - name: {name}\n    keys:\n      - secretKey: value\n        generate: uuidV4\n"
        )
    };
    write(
        &root.path().join("dev/producer/helm/ix-local.secrets.yaml"),
        contract("supplied"),
    )?;
    write(
        &root.path().join("dev/consumer/ix-local.secrets.yaml"),
        "secrets:\n  - name: demanded\n    keys:\n      - secretKey: use\n        valueFrom:\n          secretKeyRef:\n            namespace: preview\n            name: supplied\n            key: value\n",
    )?;
    let preview = Namespace::try_new("preview")?;
    let plan = source(
        root.path(),
        &["consumer", "producer"],
        Some(preview.clone()),
    )?;
    assert_eq!(
        plan.releases()
            .iter()
            .map(|release| release.key().name().as_str())
            .collect::<Vec<_>>(),
        ["producer", "consumer"],
    );
    assert!(
        plan.secret_destinations(&BTreeSet::new())?
            .iter()
            .all(|secret| secret.key.namespace() == &preview)
    );
    write(
        &root.path().join("dev/producer/helm/ix-local.secrets.yaml"),
        contract("sh.helm.release.v1.producer.v1"),
    )?;
    assert_eq!(
        code(source(root.path(), &["producer"], None)),
        Some(DeployErrorCode::Conflict)
    );
    Ok(())
}
