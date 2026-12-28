// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! IT-003-SC-02 and SC-03: plans, values, one failed rollout and its retry.

use std::fs;
use std::process::{Command, Stdio};

use ix_trace_rs::trace;

use super::published::{Organization, Package};
use super::terminal::Terminal;
use super::{Lab, Test, host_turn, run, stack, text, tunnel};

const CHILD: &str = r#"apiVersion: v1
kind: ConfigMap
metadata: {name: {{ .Chart.Name }}, namespace: {{ .Release.Namespace }}}
data: {marker: {{ .Values.marker | quote }}, quoted: {{ .Values.quoted | quote }}}
{{- if .Values.extra }}
---
apiVersion: v1
kind: ConfigMap
metadata: {name: {{ .Chart.Name }}-extra, namespace: {{ .Release.Namespace }}}
{{- end }}
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: {{ .Chart.Name }}, namespace: {{ .Release.Namespace }}}
spec:
  progressDeadlineSeconds: 60
  selector: {matchLabels: {app: {{ .Chart.Name }}}}
  template:
    metadata: {labels: {app: {{ .Chart.Name }}}}
    spec:
      terminationGracePeriodSeconds: 1
      containers:
        - name: main
          image: busybox:1.36
          command: [sleep, "100000"]
          readinessProbe: {exec: {command: [{{ .Values.healthy | quote }}]}, periodSeconds: 1}
          volumeMounts: [{name: settings, mountPath: /settings}]
      volumes: [{name: settings, configMap: {name: {{ .Chart.Name }}, defaultMode: 0755}}]
"#;

const CHILD_VALUES: &str = "marker: from-chart\nquoted: \"\"\nextra: on\nhealthy: true\n";

/// An umbrella with the workloads `web` and `worker`.
pub(super) fn portal() -> Test<Package> {
    Package::new(
        "charts/portal",
        "apps",
        Some("web"),
        "ix-core",
        &[
            (
                "Chart.yaml",
                "apiVersion: v2\nname: portal\nversion: 1.0.0\ndependencies:\n  - {name: web, version: 1.0.0, repository: \"\"}\n  - {name: worker, version: 1.0.0, repository: \"\"}\n",
            ),
            (
                "values.yaml",
                "web: {marker: from-umbrella}\nworker: {marker: from-umbrella}\n",
            ),
            (
                "charts/web/Chart.yaml",
                "apiVersion: v2\nname: web\nversion: 1.0.0\n",
            ),
            ("charts/web/values.yaml", CHILD_VALUES),
            ("charts/web/templates/all.yaml", CHILD),
            (
                "charts/worker/Chart.yaml",
                "apiVersion: v2\nname: worker\nversion: 1.0.0\n",
            ),
            ("charts/worker/values.yaml", CHILD_VALUES),
            ("charts/worker/templates/all.yaml", CHILD),
        ],
    )
}

/// Every object that a deployment could change.
fn objects(lab: &Lab) -> Test<String> {
    lab.kubectl(
        &lab.target,
        &[
            "get",
            "namespaces,secrets,configmaps,deployments,ingresses",
            "-A",
            "-o",
            "name",
        ],
    )
}

fn create() -> Test<Lab> {
    let lab = Lab::create()?;
    Organization(vec![
        portal()?,
        Package::new("charts/docs", "apps", None, "docs", &tunnel::DOCS)?,
    ])
    .cache(&lab.path("cache/ix"))?;
    lab.use_context(&lab.sentinel)?;
    Ok(lab)
}

fn marker(lab: &Lab, name: &str, key: &str) -> Test<String> {
    lab.kubectl(
        &lab.target,
        &[
            "get",
            "configmap",
            name,
            "-n",
            "apps",
            "-o",
            &format!("jsonpath={{.data.{key}}}"),
        ],
    )
}

#[test]
#[ignore = "needs Docker, kind, kubectl and Helm; creates two disposable clusters"]
#[trace(
    "FR-105-AC-1",
    "FR-108-AC-1",
    "FR-108-AC-2",
    "FR-108-AC-4",
    "FR-160-AC-11",
    "FR-181-AC-5",
    "IT-003-SC-02"
)]
fn only_a_valid_plan_with_a_current_receipt_changes_the_target() -> Test {
    let _turn = host_turn()?;
    let lab = create()?;
    let before = objects(&lab)?;
    let up = ["local", "up", "portal"];

    for mode in ["--plan", "--diff", "--dry-run"] {
        let shown = lab.ix(&[&up[..], &[mode]].concat())?;
        assert!(shown.contains("portal"), "{shown}");
    }
    lab.operator_file("values.d/portal.yaml", "web: [broken\n")?;
    let malformed = lab.refused(&up, 3)?;
    assert!(malformed.contains("values.d/portal.yaml"), "{malformed}");
    lab.operator_file("values.d/portal.yaml", "{}\n")?;
    let charts = lab.path("cache/ix/deployments/charts");
    fs::rename(&charts, lab.path("away"))?;
    let missing = lab.refused(&[&up[..], &["--offline"]].concat(), 1)?;
    assert!(missing.contains("no verified local package"), "{missing}");
    fs::remove_dir_all(&charts).or_else(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Ok(())
        } else {
            Err(error)
        }
    })?;
    fs::rename(lab.path("away"), &charts)?;
    assert_eq!(objects(&lab)?, before);

    replace_the_receipt_of_a_plan(&lab)?;
    assert_eq!(objects(&lab)?, before);

    lab.operator_file(
        "values.d/portal.yaml",
        "web: {marker: from-site, quoted: \"0755\", extra: off}\n",
    )?;
    let converged = lab.ix(&up)?;
    assert!(converged.contains("apps/portal: converged"), "{converged}");
    for workload in ["apps/web: ready", "apps/worker: ready"] {
        assert!(converged.contains(workload), "{converged}");
    }
    assert_eq!(marker(&lab, "web", "marker")?, "from-site");
    assert_eq!(marker(&lab, "web", "quoted")?, "0755");
    assert_eq!(marker(&lab, "worker", "marker")?, "from-umbrella");
    // `off` is false for Helm, and the chart default `on` is true.
    let settings = lab.names("apps", "configmaps")?;
    assert!(!settings.contains("web-extra"), "{settings}");
    assert!(settings.contains("worker-extra"), "{settings}");
    assert_eq!(lab.revisions("apps")?, 1);
    Ok(())
}

/// Install another version of a module while Helm renders the plan of the first one.
fn replace_the_receipt_of_a_plan(lab: &Lab) -> Test {
    let link = |version: &str| -> Test {
        let source = lab.path(&format!("stack-{version}"));
        stack::linked_stack(&source, version, stack::API_DEFAULTS)?;
        let mut terminal = Terminal::start(lab.command(&["link", source.to_str().ok_or("path")?]))?;
        terminal.answer("?", "y")?;
        let (status, shown) = terminal.finish()?;
        assert!(status.success(), "{shown}");
        Ok(())
    };
    link("1.0.0")?;
    let path = lab.shim(
        "helm",
        "echo \"$1\" >> \"$lab/helm-calls\"\nif test \"$1\" = template && test -e \"$lab/hold\"; then\n  \
         touch \"$lab/rendering\"\n  while test -e \"$lab/hold\"; do sleep 0.1; done\nfi",
    )?;
    fs::write(lab.path("hold"), "")?;
    let mut applied = lab
        .command(&["local", "up", "--profile"])
        .arg(format!("{}:development", stack::STACK))
        .env("PATH", path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let rendering = lab.until("the render", |lab| {
        Ok(lab.path("rendering").exists() || applied.try_wait()?.is_some())
    });
    let replaced = rendering.and_then(|()| link("2.0.0"));
    fs::remove_file(lab.path("hold"))?;
    if replaced.is_err() {
        applied.kill()?;
    }
    let output = applied.wait_with_output()?;
    replaced?;
    assert!(!output.status.success(), "{}", text(&output));
    let shown = text(&output);
    assert!(shown.contains("receipt"), "{shown}");
    let calls = fs::read_to_string(lab.path("helm-calls"))?;
    assert!(
        !calls
            .lines()
            .any(|call| ["upgrade", "install", "uninstall"].contains(&call)),
        "{calls}"
    );
    Ok(())
}

#[test]
#[ignore = "needs Docker, kind, kubectl and Helm; creates two disposable clusters"]
#[trace("FR-110-AC-1", "FR-110-AC-2", "FR-047-AC-1", "IT-003-SC-03")]
fn a_failed_rollout_keeps_its_neighbour_and_a_retry_finishes_it() -> Test {
    let _turn = host_turn()?;
    let lab = create()?;
    let up = ["local", "up", "docs", "portal"];
    lab.operator_file("values.d/portal.yaml", "worker: {healthy: false}\n")?;

    let failed = lab.refused(&up, 1)?;
    for row in [
        "apps/docs: converged",
        "apps/portal: failed",
        "apps/web: ready",
        "apps/worker: failed",
        "1 of 2 release(s) did not converge",
    ] {
        assert!(failed.contains(row), "missing {row:?}: {failed}");
    }
    let docs = || {
        run(Command::new("helm")
            .args(["history", "docs", "-n", "apps", "-o", "json"])
            .arg("--kubeconfig")
            .arg(lab.kubeconfig())
            .args(["--kube-context", &format!("kind-{}", lab.target)])
            .env("HOME", lab.path("home")))
    };
    let retained = docs()?;

    lab.operator_file("values.d/portal.yaml", "{}\n")?;
    // The alias retries the release that the canonical route left unfinished.
    let retried = lab.ix(&["up", "docs", "portal"])?;
    assert!(retried.contains("apps/docs: unchanged"), "{retried}");
    assert!(retried.contains("apps/portal: converged"), "{retried}");
    assert_eq!(docs()?, retained);
    let repeated = lab.ix(&up)?;
    assert!(repeated.contains("apps/portal: unchanged"), "{repeated}");

    for route in [&["list"][..], &["local", "list"]] {
        let shown = lab.ix(route)?;
        assert!(
            shown.contains("portal") && shown.contains("docs"),
            "{shown}"
        );
    }
    // The chart `docs` has no workload, so the status does not list it.
    let status = lab.ix(&["local", "status", "--json"])?;
    assert!(status.contains(r#""name":"portal""#), "{status}");
    // A refresh reads the organization, and the registry refuses this credential.
    let before = objects(&lab)?;
    let refresh = lab
        .command(&["local", "refresh"])
        .env("IX_GHCR_TOKEN", "synthetic")
        .output()?;
    assert_eq!(refresh.status.code(), Some(1), "{}", text(&refresh));
    assert!(
        text(&refresh).contains("registry metadata access was refused"),
        "{}",
        text(&refresh)
    );
    assert_eq!(objects(&lab)?, before);
    assert!(lab.ix(&["list"])?.contains("portal"));

    lab.ix(&["down", "portal"])?;
    assert_eq!(lab.names("apps", "deployments")?, "");
    assert_eq!(docs()?, retained);
    lab.ix(&["local", "halt", "docs"])?;
    assert_eq!(lab.revisions("apps")?, 0);
    lab.ready_report()?;
    Ok(())
}
