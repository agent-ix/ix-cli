// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! IT-003-SC-04 and SC-05: exposure of one release beside its namesake.
//!
//! The connector is a chart without Cloudflare. It shows the hosts that `ix` routes.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::published::{Organization, Package};
use super::{Lab, Test, host_turn, run, text};

const PUBLIC: &str = "docs.tunnel.test";
const LAN: [&str; 2] = ["docs.apps.lan.test", "docs.private.lan.test"];

pub(super) const DOCS: [(&str, &str); 4] = [
    ("Chart.yaml", "apiVersion: v2\nname: docs\nversion: 1.0.0\n"),
    (
        "values.yaml",
        "global: {tunnelBaseDomains: []}\nix-service: {ingress: {enabled: true, exposeOnTunnel: false, extraHosts: []}}\n",
    ),
    (
        "templates/all.yaml",
        r#"{{- $ingress := index .Values "ix-service" "ingress" }}
{{- $hosts := list (printf "%s.%s.lan.test" .Release.Name .Release.Namespace) }}
{{- if $ingress.exposeOnTunnel }}{{ range .Values.global.tunnelBaseDomains }}{{ $hosts = append $hosts (printf "%s.%s" $.Release.Name .) }}{{ end }}{{ end }}
{{- range $ingress.extraHosts }}{{ $hosts = append $hosts . }}{{ end }}
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata: {name: {{ .Release.Name }}}
spec:
  rules:
    {{- range $hosts }}
    - host: {{ . }}
      http: {paths: [{path: /, pathType: Prefix, backend: {service: {name: web, port: {number: 80}}}}]}
    {{- end }}
"#,
    ),
    // Helm runs this hook after the route changed, so an interrupt can arrive between both.
    (
        "templates/settle.yaml",
        r#"apiVersion: batch/v1
kind: Job
metadata:
  name: settle
  annotations: {helm.sh/hook: post-upgrade, helm.sh/hook-delete-policy: "before-hook-creation,hook-succeeded"}
spec:
  template:
    spec:
      restartPolicy: Never
      terminationGracePeriodSeconds: 1
      containers: [{name: main, image: "busybox:1.36", command: [sleep, "8"]}]
"#,
    ),
];

const CONNECTOR: &str = r#"apiVersion: v1
kind: ConfigMap
metadata: {name: cloudflared}
data:
  config.yaml: |
    ingress:
      {{- range .Values.routing.hosts }}
      - hostname: {{ . }}
        service: https://ingress-nginx-controller.ingress-nginx.svc.cluster.local:443
      {{- end }}
      - service: http_status:404
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: cloudflared}
spec:
  selector: {matchLabels: {app: cloudflared}}
  template:
    metadata: {labels: {app: cloudflared, app.kubernetes.io/name: cloudflared}}
    spec:
      terminationGracePeriodSeconds: 1
      containers:
        - name: main
          image: busybox:1.36
          command: [sleep, "100000"]
          env:
            - name: TUNNEL_TOKEN
              {{- if .Values.tunnelTokenSecret.name }}
              valueFrom: {secretKeyRef: {{ toJson .Values.tunnelTokenSecret }}}
              {{- else }}
              value: {{ .Values.tunnelToken | quote }}
              {{- end }}
"#;

fn connector(version: &str) -> [(&'static str, String); 3] {
    [
        (
            "Chart.yaml",
            format!("apiVersion: v2\nname: cloudflared\nversion: {version}\n"),
        ),
        (
            "values.yaml",
            "tunnelToken: \"\"\ntunnelTokenSecret: {name: \"\", key: token}\nrouting: {hosts: []}\n"
                .to_owned(),
        ),
        ("templates/all.yaml", CONNECTOR.to_owned()),
    ]
}

fn package(repository: &str, namespace: &str, files: &[(&str, String)]) -> Test<Package> {
    let files: Vec<_> = files
        .iter()
        .map(|(name, text)| (*name, text.as_str()))
        .collect();
    Package::new(repository, namespace, None, "tunnel", &files)
}

/// Two releases with the name `docs`, one of which the routing profile admits.
struct Site {
    lab: Lab,
    docs: PathBuf,
}

impl Site {
    fn create() -> Test<Self> {
        let lab = Lab::create()?;
        let docs = Package::new("charts/docs", "apps", None, "docs", &DOCS)?;
        let archive = lab.path("docs-1.0.0.tgz");
        fs::write(&archive, docs.archive())?;
        let connector = package("helm-charts/cloudflared", "platform", &connector("1.0.0"))?;
        lab.operator_file(
            "tunnel/routing-profile.yaml",
            &format!(
                "version: 1\nconnector: {{organization: agent-ix, repository: helm-charts/cloudflared, \
                 version: 1.0.0, digest: {}}}\nedge: {{hosts: exact, host_header: unchanged}}\n\
                 routes:\n  - {{host: {PUBLIC}, cluster: {}, namespace: apps, release: docs}}\n",
                connector.digest(),
                lab.target
            ),
        )?;
        Organization(vec![docs, connector]).cache(&lab.path("cache/ix"))?;
        let site = Self { lab, docs: archive };
        for namespace in ["apps", "private"] {
            site.helm(
                &["install", "docs"],
                namespace,
                &[site.docs.to_str().ok_or("path")?, "--create-namespace"],
            )?;
        }
        Ok(site)
    }

    fn intent(&self, exposed: &str) -> Test {
        self.lab.operator_file(
            "config.d/local.yaml",
            &format!(
                "tunnel:\n  autoStart: true\n  baseDomain: tunnel.test\n  exposed: {exposed}\n"
            ),
        )
    }

    fn settings(&self) -> Test<String> {
        Ok(fs::read_to_string(
            self.lab.path("config/ix/config.d/local.yaml"),
        )?)
    }

    /// The legacy exposure keys of the shared settings.
    fn legacy(&self) -> Test<Vec<String>> {
        let settings: Value = yaml_serde::from_str(&self.settings()?)?;
        Ok(settings
            .pointer("/tunnel/exposed")
            .and_then(Value::as_object)
            .map(|exposed| exposed.keys().cloned().collect())
            .unwrap_or_default())
    }

    fn helm(&self, command: &[&str], namespace: &str, flags: &[&str]) -> Test<String> {
        run(Command::new("helm")
            .args(command)
            .args(["-n", namespace])
            .args(flags)
            .arg("--kubeconfig")
            .arg(self.lab.kubeconfig())
            .args(["--kube-context", &format!("kind-{}", self.lab.target)])
            .env("HOME", self.lab.path("home")))
    }

    /// Revision and state of the last revision of one `docs` release.
    fn revision(&self, namespace: &str) -> Test<(u64, String)> {
        let rows = self.helm(&["history", "docs"], namespace, &["-o", "json"])?;
        let rows: Vec<Value> = serde_json::from_str(&rows)?;
        let last = rows.last().ok_or("the release has no revision")?;
        Ok((
            last.get("revision")
                .and_then(Value::as_u64)
                .ok_or("revision")?,
            last.get("status")
                .and_then(Value::as_str)
                .ok_or("status")?
                .to_owned(),
        ))
    }

    /// Every host that an Ingress of the target serves.
    fn hosts(&self) -> Test<Vec<String>> {
        let hosts = self.lab.kubectl(
            &self.lab.target,
            &[
                "get",
                "ingress",
                "-A",
                "-o",
                "jsonpath={.items[*].spec.rules[*].host}",
            ],
        )?;
        let mut hosts: Vec<_> = hosts.split_whitespace().map(str::to_owned).collect();
        hosts.sort_unstable();
        Ok(hosts)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.lab.command(&["tunnel"]);
        command
            .args(args)
            .env("IX_CF_TUNNEL_TOKEN", "synthetic-tunnel")
            .env("IX_GHCR_TOKEN", "synthetic");
        command
    }

    fn tunnel(&self, args: &[&str]) -> Test<String> {
        run(&mut self.command(args))
    }

    fn refused(&self, args: &[&str]) -> Test<String> {
        let output = self.command(args).output()?;
        if output.status.code() == Some(1) {
            Ok(text(&output))
        } else {
            Err(format!("ix tunnel {args:?}: {}", text(&output)).into())
        }
    }

    fn state(&self) -> Test<Value> {
        Ok(serde_json::from_slice(&fs::read(
            self.lab.path("config/ix/tunnel/state.json"),
        )?)?)
    }
}

#[test]
#[ignore = "needs Docker, kind, kubectl and Helm; creates two disposable clusters"]
#[trace(
    "FR-055-AC-4",
    "FR-055-AC-7",
    "FR-128-AC-2",
    "FR-129-AC-3",
    "IT-003-SC-04"
)]
fn an_interrupted_removal_ends_at_the_next_start_and_a_namesake_stays_private() -> Test {
    let _turn = host_turn()?;
    let site = Site::create()?;
    site.intent("{docs: {}, other: {}}")?;
    let namesake = site.revision("private")?;
    let public = [LAN[0], LAN[1], PUBLIC];

    // The legacy name fits both releases, so it exposes none.
    site.tunnel(&["up"])?;
    assert_eq!(site.hosts()?, LAN);
    let several = site.refused(&["expose", "docs"])?;
    assert!(several.contains("--namespace"), "{several}");
    site.refused(&["expose", "docs", "--namespace", "apps"])?;
    let target = |namespace: &str| format!("{}/{namespace}", site.lab.target);
    site.refused(&["expose", "docs", "--resolve-legacy", &target("private")])?;
    assert_eq!(site.hosts()?, LAN);
    assert_eq!(site.legacy()?, ["docs", "other"]);

    site.tunnel(&["expose", "docs", "--resolve-legacy", &target("apps")])?;
    let mut exposed = public.map(str::to_owned);
    exposed.sort_unstable();
    assert_eq!(site.hosts()?, exposed);
    // The bound entry stays until the removal.
    assert_eq!(site.legacy()?, ["docs", "other"]);
    let release = site.revision("apps")?.0;

    // Kill the removal after Helm changed the route and before the intent is final.
    let mut removal = site
        .command(&["unexpose", "docs", "--namespace", "apps"])
        .spawn()?;
    let removed = site
        .lab
        .until("the removal of the route", |_| Ok(site.hosts()? == LAN));
    let early = removal.try_wait()?;
    removal.kill()?;
    removal.wait()?;
    removed?;
    assert_eq!(early, None, "the removal ended before the interrupt");
    assert_eq!(site.legacy()?, ["other"]);
    assert!(
        site.state()?.to_string().contains("removing"),
        "{}",
        site.state()?
    );
    // Helm outlives its parent and records the revision when the hook has ended.
    site.lab.until("the end of the Helm upgrade", |_| {
        Ok(site.revision("apps")? == (release + 1, "deployed".to_owned()))
    })?;

    site.lab.use_context(&site.lab.sentinel)?;
    site.lab.ix(&["local", "cluster", "stop"])?;
    let started = site
        .lab
        .command(&["local", "cluster", "start"])
        .env("IX_CF_TUNNEL_TOKEN", "synthetic-tunnel")
        .env("IX_GHCR_TOKEN", "synthetic")
        .output()?;
    assert!(started.status.success(), "{}", text(&started));
    assert_eq!(
        site.state()?.pointer("/exposures"),
        Some(&json!([])),
        "{}",
        text(&started)
    );
    assert_eq!(site.hosts()?, LAN);

    site.tunnel(&["up"])?;
    assert_eq!(site.hosts()?, LAN);
    assert_eq!(site.legacy()?, ["other"]);
    assert_eq!(site.revision("private")?, namesake);
    Ok(())
}

/// A registry on a port of this host, for the npm launcher that reads no cached chart.
struct Registry(String);

impl Registry {
    fn start() -> Test<Self> {
        let name = format!("ix-it-{}-registry", std::process::id());
        run(Command::new("docker").args([
            "run",
            "--detach",
            "--rm",
            "--publish",
            "127.0.0.1::5000",
            "--name",
            &name,
            "registry:2",
        ]))?;
        Ok(Self(name))
    }

    fn address(&self) -> Test<String> {
        let ports = run(Command::new("docker").args(["port", &self.0, "5000/tcp"]))?;
        let port = ports
            .lines()
            .next()
            .and_then(|line| line.rsplit(':').next())
            .ok_or("the registry has no port")?;
        Ok(format!("localhost:{port}"))
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        let removed = Command::new("docker")
            .args(["rm", "--force", &self.0])
            .output();
        if !removed.is_ok_and(|output| output.status.success()) {
            eprintln!("remove the test registry by hand: {}", self.0);
        }
    }
}

#[test]
#[ignore = "needs Docker, kind, kubectl, Helm and the pinned npm launcher in IX_BASELINE_LAUNCHER; creates two disposable clusters"]
#[trace("FR-055-AC-5", "FR-128-AC-1", "IT-003-SC-05")]
fn an_exposure_of_the_npm_binary_is_removed_for_both_binaries() -> Test {
    let launcher =
        std::env::var_os("IX_BASELINE_LAUNCHER").ok_or("pinned npm launcher required")?;
    let _turn = host_turn()?;
    let registry = Registry::start()?;
    let address = registry.address()?;
    let site = Site::create()?;
    site.intent("{other: {}}")?;

    // The npm launcher installs its own release of the connector.
    let connector = package("helm-charts/cloudflared", "platform", &connector("0.11.0"))?;
    let archive = site.lab.path("cloudflared-0.11.0.tgz");
    fs::write(&archive, connector.archive())?;
    for (archive, repository) in [(&site.docs, "charts"), (&archive, "helm-charts")] {
        let push = || {
            run(Command::new("helm")
                .arg("push")
                .arg(archive)
                .arg(format!("oci://{address}/agent-ix/{repository}"))
                .env("HOME", site.lab.path("home")))
        };
        // The registry opens its port shortly after the container started.
        site.lab
            .until("a push to the registry", |_| Ok(push().is_ok()))?;
    }
    let known = site.lab.path("cache/ix-local");
    fs::create_dir_all(&known)?;
    fs::write(
        known.join("registry.json"),
        json!({
            "org": "agent-ix",
            "fetchedAt": SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
            "deployables": [{
                "name": "docs", "chartRepository": "agent-ix/charts", "version": "1.0.0",
                "role": "service", "title": null, "category": null, "tags": [],
                "source": null, "entry": null, "namespace": "apps",
            }],
        })
        .to_string(),
    )?;
    let npm = |args: &[&str]| -> Test<Output> {
        let node = std::env::var_os("IX_BASELINE_NODE").unwrap_or_else(|| "node".into());
        let mut command = Command::new(node);
        command.arg(&launcher).arg("tunnel").args(args);
        site.lab.isolate(&mut command);
        Ok(command
            .env("IX_HELM_CHART_REGISTRY", &address)
            .env("IX_CF_TUNNEL_TOKEN", "synthetic-tunnel")
            .env("IX_GHCR_TOKEN", "synthetic")
            .output()?)
    };

    // The npm binary follows the current context, which is the target here.
    let exposed = npm(&["expose", "docs"])?;
    assert!(exposed.status.success(), "{}", text(&exposed));
    assert!(site.hosts()?.iter().any(|host| host == PUBLIC));
    assert_eq!(site.legacy()?, ["docs", "other"]);

    let before = (site.settings()?, site.revision("apps")?);
    let unresolved = site.refused(&["unexpose", "docs", "--namespace", "apps"])?;
    assert!(unresolved.contains("legacy"), "{unresolved}");
    assert_eq!((site.settings()?, site.revision("apps")?), before);

    let target = format!("{}/apps", site.lab.target);
    site.tunnel(&["unexpose", "docs", "--resolve-legacy", &target])?;
    assert_eq!(site.hosts()?, LAN);
    assert_eq!(site.legacy()?, ["other"]);
    let settled = site.revision("apps")?;

    // Each binary refuses the connector that the other one owns.
    site.helm(
        &["uninstall", "cloudflared"],
        "platform",
        &["--ignore-not-found"],
    )?;
    site.lab.kubectl(
        &site.lab.target,
        &[
            "delete",
            "secret",
            "ix-cloudflared-token",
            "-n",
            "platform",
            "--ignore-not-found",
        ],
    )?;
    let restarted = npm(&["up"])?;
    assert!(restarted.status.success(), "{}", text(&restarted));
    assert_eq!(site.hosts()?, LAN);
    assert_eq!(site.revision("apps")?, settled);
    Ok(())
}
