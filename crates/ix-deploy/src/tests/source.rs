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
    "FR-114-AC-2",
    "FR-054-AC-2"
)]
fn source_override_and_value_order_through_real_helm_argument_builder() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "standalone")?;
    project(root.path(), "child")?;
    write(
        &root.path().join("dev/child/helm/Chart.yaml"),
        CHART.replace("namespace: apps", "namespace: auth"),
    )?;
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
            .filter_map(|object| Some(object.namespace()?.as_str()))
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
    let elsewhere = object(
        "child",
        "apps/v1",
        "Deployment",
        "child",
        "  namespace: auth\n",
    );
    assert_eq!(
        code(Helm::new(&Provider::rendering(elsewhere)).render(child, RenderMode::Install)),
        Some(DeployErrorCode::Conflict),
        "a child may not render into its original namespace"
    );
    let declared = source(root.path(), &["app"], None)?;
    assert_eq!(first(&declared)?.key().namespace().as_str(), "auth");
    Ok(())
}

#[test]
#[trace("FR-106-AC-1")]
fn app_children_use_their_own_checkout_and_tags() -> Test {
    let root = TempDir::new()?;
    let app = root.path().join("dev/app/helm");
    write(
        &app.join("app/Chart.yaml"),
        "name: app\ndependencies:\n  - name: embedded\n    version: 1.0.0\n  - name: both\n    version: 1.0.0\n  - name: hidden\n    version: 1.0.0\n",
    )?;
    write(&app.join("app/values.yaml"), "global: {}\n")?;
    let tagged = |path: &Path, tags: &str, origin: &str| -> io::Result<()> {
        write(
            &path.join("Chart.yaml"),
            format!("name: demo\nannotations:\n  org.agent-ix.tags: {tags}\n"),
        )?;
        write(&path.join("values.yaml"), format!("origin: {origin}\n"))
    };
    let both = root.path().join("dev/both/helm");
    tagged(&app.join("embedded"), "edge, web", "embedded")?;
    tagged(&app.join("both"), "web", "embedded")?;
    tagged(&both, "edge", "standalone")?;
    tagged(&app.join("hidden"), "edge, internal", "embedded")?;
    let selected = |include: &[&str], exclude: &[&str]| -> Result<_, DeployError> {
        let owned = |tags: &[&str]| tags.iter().map(|&tag| tag.to_owned()).collect::<Vec<_>>();
        let (include, exclude) = (owned(include), owned(exclude));
        let settings = BTreeMap::new();
        plan_source(SourceRequest {
            cluster: "fixture-instance".to_owned(),
            development_root: &root.path().join("dev"),
            config_root: &root.path().join("config"),
            names: &names(&["app"])?,
            options: SourceOptions {
                namespace: None,
                include_tags: &include,
                exclude_tags: &exclude,
                profile: "demo",
                image_tag: "latest",
                settings: &settings,
                auth_audience: None,
                refresh: false,
                offline: true,
            },
        })
    };
    for (include, exclude, expected) in [
        (&[][..], &[][..], &["embedded", "both", "hidden"][..]),
        (&["edge"], &["internal"], &["embedded", "both"]),
        (&["edge", "web"], &[], &["embedded"]),
        (&[], &["edge"], &[]),
    ] {
        let plan = selected(include, exclude);
        if expected.is_empty() {
            assert_eq!(code(plan), Some(DeployErrorCode::Invalid));
            continue;
        }
        let plan = plan?;
        assert_eq!(
            plan.releases()
                .iter()
                .map(|release| release.key().name().as_str())
                .collect::<Vec<_>>(),
            expected,
            "include {include:?} exclude {exclude:?}"
        );
        for release in plan.releases() {
            let origin = if release.key().name().as_str() == "both" {
                "origin: standalone\n"
            } else {
                "origin: embedded\n"
            };
            assert_eq!(
                fs::read_to_string(release.chart().join("values.yaml"))?,
                origin
            );
        }
    }
    // An existing but broken checkout never falls back to the embedded chart.
    write(&both.join("Chart.yaml"), "name: [broken\n")?;
    assert_eq!(
        code(selected(&[], &[])),
        Some(DeployErrorCode::Invalid),
        "malformed standalone chart"
    );
    fs::remove_file(both.join("Chart.yaml"))?;
    assert_eq!(
        code(selected(&[], &[])),
        Some(DeployErrorCode::Invalid),
        "standalone checkout without a chart"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
#[trace("FR-106-AC-1")]
fn inputs_that_leave_the_source_root_are_refused() -> Test {
    use std::os::unix::fs::symlink;

    let outside = TempDir::new()?;
    project(outside.path(), "demo")?;
    let target = outside.path().join("dev/demo");
    write(&target.join("Makefile"), "build:\n")?;
    let links = [
        ("dev/demo", ""),
        ("dev/demo/helm", "helm"),
        ("dev/demo/Makefile", "Makefile"),
        ("dev/demo/ix-local.secrets.yaml", "helm/Chart.yaml"),
        ("dev/demo/helm/templates", "helm"),
    ];
    for (link, file) in links {
        let root = TempDir::new()?;
        if !matches!(link, "dev/demo" | "dev/demo/helm") {
            project(root.path(), "demo")?;
        }
        let link = root.path().join(link);
        if let Some(parent) = link.parent() {
            fs::create_dir_all(parent)?;
        }
        symlink(target.join(file), &link)?;
        assert_eq!(
            code(source(root.path(), &["demo"], None)),
            Some(DeployErrorCode::Conflict),
            "{}",
            link.display()
        );
    }
    let root = TempDir::new()?;
    write(
        &root.path().join("dev/app/helm/app/Chart.yaml"),
        "name: app\ndependencies:\n  - name: ../../demo\n    version: 1.0.0\n",
    )?;
    write(&root.path().join("dev/app/helm/app/values.yaml"), "{}\n")?;
    assert_eq!(
        code(source(root.path(), &["app"], None)),
        Some(DeployErrorCode::Invalid)
    );
    Ok(())
}

#[test]
#[trace("FR-108-AC-2", "FR-112-AC-1", "FR-114-AC-3", "FR-054-AC-2")]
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
#[trace("FR-105-AC-3", "FR-054-AC-1")]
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
#[trace("FR-105-AC-2", "FR-054-AC-2")]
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
#[trace("FR-106-AC-2", "FR-054-AC-2")]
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
    assert_eq!(provider.verbs(), [] as [String; 0]);
    assert_eq!(
        code(helm.resolve_dependencies(missing)),
        Some(DeployErrorCode::Unavailable),
        "a resolver that supplies nothing is not a verified resolution"
    );

    let mut provider = Provider::rendering(deployment("demo", "demo"));
    provider.supplies = vec![("base", "2.0.0")];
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

    write(
        &chart.join("charts/base-2.0.0.tgz"),
        images::packaged("base", "2.0.0")?,
    )?;
    let vendored = Provider::rendering(deployment("demo", "demo"));
    let plan = source(root.path(), &["demo"], None)?;
    Helm::new(&vendored).resolve_dependencies(plan)?;
    assert_eq!(vendored.verbs(), [] as [String; 0]);
    assert!(first(&online(true)?)?.requires_dependency_resolution());
    assert_eq!(
        code(planned(root.path(), &["demo"], |options| options.refresh = true)),
        Some(DeployErrorCode::Unavailable)
    );
    Ok(())
}

#[test]
#[trace("FR-106-AC-2")]
fn packaged_dependencies_satisfy_a_range_by_their_own_name_and_version() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let chart = root.path().join("dev/demo/helm");
    let ranged = |range: &str| {
        write(
            &chart.join("Chart.yaml"),
            format!(
                "name: demo\ndependencies:\n  - name: base\n    version: '{range}'\n    repository: oci://registry.invalid/charts\n"
            ),
        )
    };
    ranged("~2.0.0")?;
    let online = || planned(root.path(), &["demo"], |options| options.offline = false);
    let mut provider = Provider::rendering(deployment("demo", "demo"));
    provider.supplies = vec![("base", "2.0.3")];
    let helm = Helm::new(&provider);
    let mut intents = Vec::new();
    let mut locks = Vec::new();
    for _ in 0..2 {
        let resolved = helm.resolve_dependencies(online()?)?;
        let release = first(&resolved)?;
        assert!(!release.requires_dependency_resolution());
        intents.push(release.intent()?);
        locks.push(fs::read_to_string(release.chart().join("Chart.lock"))?);
    }
    let same = |pair: &[Intent]| matches!(pair, [one, two] if one == two);
    assert!(same(&intents), "equal inputs have equal intent");
    assert!(
        locks.first() != locks.last(),
        "Helm wrote a new time in each lock"
    );

    let package = chart.join("charts/renamed-by-its-vendor.tgz");
    for (name, version, vendored) in [
        ("base", "2.0.3", true),
        ("base", "2.1.0", false),
        ("base-extra", "2.0.3", false),
    ] {
        write(&package, images::packaged(name, version)?)?;
        assert_eq!(
            source(root.path(), &["demo"], None).is_ok(),
            vendored,
            "{name} {version}"
        );
    }
    write(&package, "not an archive")?;
    assert_eq!(code(online()), Some(DeployErrorCode::Invalid));
    Ok(())
}

#[test]
#[trace("FR-106-AC-2")]
fn version_ranges_follow_helm() {
    for (range, admitted, refused) in [
        ("2.0.0", &["2.0.0", "2.0.0+build"][..], &["2.0.1"][..]),
        ("v2.0.0", &["2.0.0", "v2.0.0"], &["2.0.1"]),
        ("2.x", &["2.0.0", "2.9.9"], &["3.0.0", "2.1.0-rc.1"]),
        ("2", &["2.4.0"], &["1.9.9", "3.0.0"]),
        ("1.2", &["1.2.9"], &["1.3.0"]),
        ("*", &["0.0.1", "9.0.0"], &["9.0.0-rc.1"]),
        ("~2.0.0", &["2.0.3"], &["2.1.0", "1.9.0"]),
        ("~1", &["1.9.0"], &["2.0.0"]),
        ("^1.2.3", &["1.2.3", "1.9.0"], &["1.2.2", "2.0.0"]),
        ("^0.2.3", &["0.2.9"], &["0.3.0"]),
        ("^0.0.3", &["0.0.3"], &["0.0.4"]),
        (">= 1.2.0, < 2.0.0", &["1.2.0"], &["2.0.0", "1.1.9"]),
        (">=1.2.0 <2.0.0", &["1.9.9"], &["2.0.0"]),
        (">1.2", &["1.3.0"], &["1.2.9"]),
        ("<=1.2", &["1.2.9"], &["1.3.0"]),
        ("!=1.2.x", &["1.3.0"], &["1.2.9"]),
        ("1.2 - 1.4.5", &["1.2.0", "1.4.5"], &["1.4.6", "1.1.9"]),
        ("^1.0.0 || ^3.0.0", &["1.1.0", "3.1.0"], &["2.0.0"]),
        (">=1.0.0-0", &["1.1.0-rc.1", "1.1.0"], &["0.9.0"]),
        ("", &[], &["1.0.0"]),
        ("latest", &[], &["1.0.0"]),
        ("1.0.0 || latest", &[], &["1.0.0"]),
        ("1.2.3.4", &[], &["1.2.3"]),
    ] {
        for version in admitted {
            assert!(
                crate::constraint::satisfies(range, version),
                "{range} {version}"
            );
        }
        for version in refused {
            assert!(
                !crate::constraint::satisfies(range, version),
                "{range} {version}"
            );
        }
    }
    assert!(!crate::constraint::satisfies("*", "not-a-version"));
}

#[cfg(unix)]
#[test]
#[trace("FR-106-AC-5")]
fn a_credential_helper_on_the_path_is_never_started() -> Test {
    use std::os::unix::fs::PermissionsExt as _;

    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    write(
        &root.path().join("dev/demo/helm/Chart.yaml"),
        "name: demo\ndependencies:\n  - name: base\n    version: 2.0.0\n    repository: oci://registry.invalid/charts\n",
    )?;
    let started = root.path().join("helper-started");
    let helper = root.path().join("docker-credential-pass");
    write(&helper, format!("#!/bin/sh\n: > '{}'\n", started.display()))?;
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700))?;
    let mut provider = Provider::rendering(deployment("demo", "demo"));
    provider.supplies = vec![("base", "2.0.0")];
    provider.helper = Some(helper);

    let plan = planned(root.path(), &["demo"], |options| options.offline = false)?;
    let staging = first(&plan)?.staging.path().to_owned();
    let helm = Helm::new(&provider);
    let resolved = helm.resolve_dependencies(plan)?;
    helm.render(first(&resolved)?, RenderMode::Install)?;
    assert!(!started.exists(), "Helm must not look for a host login");
    let calls = provider.calls.borrow();
    let stores = calls
        .iter()
        .flat_map(|call| call.args.windows(2))
        .filter_map(|pair| match pair {
            [flag, path] if flag == "--registry-config" => Some(PathBuf::from(path)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(stores.len(), 2);
    assert!(stores.first().is_some_and(|path| path.starts_with(staging)));

    // The fixture starts the helper for the stores after which Helm does.
    drop(calls);
    let chart = root.path().join("control");
    for store in ["", "{}", r#"{"auths":{}}"#] {
        let path = root.path().join("store.json");
        write(&path, store)?;
        let path = path.display().to_string();
        provider.update_dependencies(&chart, &["--registry-config", &path])?;
        assert!(started.exists(), "{store}");
        fs::remove_file(&started)?;
    }
    Ok(())
}

#[test]
#[trace("FR-106-AC-5")]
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
    let bound = "IMAGE = demo:dev\nbuild:\n\tmake image\nkind-load: build\n\t@kind load docker-image $(IMAGE) --name $(IX_KIND_CLUSTER_NAME)\n";
    let ambient = "build:\nkind-load:\n\t@CLUSTER=$$(kubectl config current-context); kind load docker-image x --name platform\n";
    let chained = "build:\nkind-load:\n\tkind load docker-image x --name $(IX_KIND_CLUSTER_NAME); kind load docker-image x --name platform\n";
    let repeated = "build:\nkind-load:\n\tkind load docker-image x --name $(IX_KIND_CLUSTER_NAME) --name=platform\n";
    let build = "verified_local_build";
    let target = "target_bound_image_load";
    let load = "\tkind load docker-image x --name $(IX_KIND_CLUSTER_NAME)\n";
    let other = "\tkind load docker-image x --name platform\n";
    let proven = [
        format!("IX_KIND_CLUSTER_NAME ?= platform\nbuild:\nkind-load:\n{load}"),
        format!("build:\n\tdocker build .\n\nkind-load:\n\n# load both\n{load}\n{load}\nclean:\n\trm x\n"),
        "IMAGE := $(REPOSITORY)/demo\nREPOSITORY = registry.invalid\nTAG ?= v1\nbuild:\n\tdocker build --build-arg TAG=$(TAG) .\nkind-load:\n\tkind load image-archive $(IMAGE):$(TAG) --name $(IX_KIND_CLUSTER_NAME)\n".to_owned(),
        // Commands of an open rule, conditionals and continued values are not opaque.
        load_image("x", "ifeq ($(CI),1)\nMODE = ci\nendif\nall: ## a=b\n\t$(MAKE) image\n\tdocker tag $(A):$(B)\nLIST = a \\\n\t$(MODE)\n"),
        load_image("x", "all:\nifdef CI\n\t$(MAKE) image\nendif\n\t$(MAKE) test\n"),
    ];
    for makefile in &proven {
        assert_eq!(prerequisites(makefile)?, [build], "{makefile}");
    }
    let unproven = [
        // Make continues a recipe across blank lines, comments and conditionals.
        format!("build:\nkind-load:\n{load}\n{other}"),
        format!("build:\nkind-load:\n{load}# next\n{other}"),
        format!("build:\nkind-load:\n{load}ifdef CI\n{other}endif\n"),
        format!("build:\nkind-load:\nifeq ($(CI),1)\n{load}else\n{other}endif\n"),
        // The header can carry a command, another target or an assignment.
        format!("build:\nkind-load: ; kind load docker-image x --name platform\n{load}"),
        format!("build:\nkind-load: other\n{load}other:\n{other}"),
        format!("build:\nkind-load: IX_KIND_CLUSTER_NAME := platform\nkind-load:\n{load}"),
        format!("build kind-load:\n{load}"),
        format!("build:\nkind-load::\n{load}kind-load::\n{other}"),
        format!("build:\nkind-load:\n{load}clean:\nkind-load:\n{other}"),
        // An argument can run a command or add another cluster.
        load_image("$(shell kind load docker-image x --name platform)", ""),
        load_image("$(IMAGE)", ""),
        load_image("$(IMAGE)", "IMAGE = $(shell git rev-parse HEAD)\n"),
        load_image("$(IMAGE)", "IMAGE = x --name platform\n"),
        load_image("$(IMAGE)", "IMAGE = x\nIMAGE += --name=platform\n"),
        load_image("$(IMAGE)", "IMAGE = $(OTHER)\nOTHER = x;id\n"),
        load_image("$(IMAGE)", "IMAGE = $(IMAGE)\n"),
        load_image("$(IMAGE)", "IMAGE = x\n%: IMAGE = --name=platform\n"),
        load_image("--nodes", ""),
        // The Makefile can replace the cluster that IX supplies.
        load_image("x", "IX_KIND_CLUSTER_NAME := platform\n"),
        load_image("x", "\tIX_KIND_CLUSTER_NAME = platform\n"),
        load_image("x", "override IX_KIND_CLUSTER_NAME = platform\n"),
        load_image("x", "%: IX_KIND_CLUSTER_NAME = platform\n"),
        load_image("x", "PREFIX = IX_KIND\n$(PREFIX)_CLUSTER_NAME = platform\n"),
        load_image("x", "define IX_KIND_CLUSTER_NAME\nplatform\nendef\n"),
        load_image("x", "$(eval IX_KIND_CLUSTER_NAME := platform)\n"),
        load_image("x", "include shared.mk\n"),
        load_image("x", "-include shared.mk\n"),
        load_image("x", ".RECIPEPREFIX = >\n"),
        // Make reads a line with a leading tab as syntax while no rule is open.
        load_image("x", "ifneq (,$(wildcard .env))\n\tinclude .env\nendif\n"),
        load_image("x", "all:\nA = 1\n\tinclude .env\n"),
        load_image("x", "vpath %.c src:lib\n\tinclude .env\n"),
        load_image("x", "export A: B\n\tinclude .env\n"),
        load_image("x", "unexport A: B\n\tinclude .env\n"),
        load_image("x", "all: A = 1\n\tinclude .env\n"),
        load_image("x", "ifdef CI\nall:\nendif\n\tinclude .env\n"),
        load_image("x", "ifdef CI\nall:\nelse\n\tinclude .env\nendif\n"),
        load_image("x", "A = 1\n\t$(NAME) = platform\n"),
        // A reference alone on a line can expand to a rule or an assignment.
        load_image(
            "x",
            "RULES = kind-load: ; kind load docker-image x --name platform\n$(RULES)\n",
        ),
        load_image(
            "x",
            "RULES = kind-load: ; kind load docker-image x --name platform\n\t${RULES}\n",
        ),
    ];
    for makefile in &unproven {
        assert_eq!(prerequisites(makefile)?, [build, target], "{makefile}");
    }
    for (makefile, expected) in [
        (bound, vec![build]),
        (ambient, vec![build, target]),
        (chained, vec![build, target]),
        (repeated, vec![build, target]),
        ("build:\nkind-load:\n", vec![build, target]),
        ("build:\n", vec![]),
        // The second line continues a command, so no rule defines `kind-load`.
        ("build:\n\ttrue \\\nkind-load:\n\ttrue\n", vec![]),
        ("kind-load:\n\tkubectl config current-context\n", vec![]),
    ] {
        assert_eq!(prerequisites(makefile)?, expected, "{makefile}");
    }
    Ok(())
}

/// A Makefile that loads one image argument after the given top-level lines.
fn load_image(argument: &str, before: &str) -> String {
    format!(
        "{before}build:\nkind-load:\n\tkind load docker-image {argument} --name $(IX_KIND_CLUSTER_NAME)\n"
    )
}

/// Prerequisites that a preview names for a checkout with this Makefile.
fn prerequisites(makefile: &str) -> Result<Vec<&'static str>, Box<dyn std::error::Error>> {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    write(&root.path().join("dev/demo/Makefile"), makefile)?;
    let rows = source(root.path(), &["demo"], None)?.preview(None)?;
    Ok(rows
        .into_iter()
        .next()
        .ok_or_else(|| io::Error::other("no preview"))?
        .prerequisites)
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
            .all(|secret| secret.key.namespace() == Some(&preview))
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
