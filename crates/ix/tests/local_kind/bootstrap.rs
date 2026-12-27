// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! IT-003-SC-01, SC-07 and SC-09: init, its interruption and its refusals.
//!
//! The identity chart has the names, settings and roles of the real one. Only the
//! program behind its administrator command is synthetic.

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::SystemTime;

use ix_trace_rs::trace;
use serde_json::Value;

use super::published::{Organization, Package};
use super::terminal::Terminal;
use super::{Lab, Test, host_turn, run, text};

const TOKEN: &str = "synthetic-registry-token";
const PASSWORD: &str = "synthetic-once";

const IDENTITY: &str = r#"apiVersion: v1
kind: ConfigMap
metadata: {name: identity-config}
data: {IDENTITY_PUBLIC_BASE_URL: https://identity.first.test}
---
apiVersion: v1
kind: ConfigMap
metadata: {name: identity-cli}
data:
  python: |
    #!/bin/sh
    # python -m identity.cli init-admin --output json --email ADDRESS
    test "$3" = init-admin || exit 9
    echo call >> /calls
    if test "$(wc -l < /calls)" != 1; then echo '{"error":"admin_exists"}' >&2; exit 2; fi
    echo '{"user_id":"6f1c1a52-7a52-4a53-9d0c-0d6f6f2f7d10","email":"'"$7"'","username":"admin","password":"synthetic-once","expires_at":"2099-01-01T00:00:00Z","login_url":"https://identity.first.test/login"}'
---
apiVersion: v1
kind: Secret
metadata: {name: identity-secrets}
stringData: {IDENTITY_POSTGRES_PASSWORD: synthetic}
---
apiVersion: v1
kind: Service
metadata: {name: identity}
spec: {selector: {app: identity}, ports: [{port: 80}]}
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: identity}
spec:
  selector: {matchLabels: {app: identity}}
  template:
    metadata: {labels: {app: identity}}
    spec:
      serviceAccountName: identity
      terminationGracePeriodSeconds: 1
      containers:
        - name: fastapi
          image: busybox:1.36
          command: [sh, -c, 'mkdir /www; echo identity > /www/index.html; exec httpd -f -p 80 -h /www']
          envFrom: [{configMapRef: {name: identity-config}}, {secretRef: {name: identity-secrets}}]
          volumeMounts: [{name: cli, mountPath: /usr/local/bin}]
      volumes: [{name: cli, configMap: {name: identity-cli, defaultMode: 0755}}]
"#;

const OPERATOR: &str = r#"apiVersion: v1
kind: ServiceAccount
metadata: {name: ix-cli-admin, namespace: system}
---
apiVersion: v1
kind: Secret
type: kubernetes.io/service-account-token
metadata: {name: ix-cli-admin-token, namespace: system, annotations: {kubernetes.io/service-account.name: ix-cli-admin}}
---
apiVersion: v1
kind: ServiceAccount
automountServiceAccountToken: true
metadata: {name: auth-service-operator-exchange, namespace: auth}
---
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata: {name: ix-cli-operator-token, namespace: system}
rules: [{apiGroups: [""], resources: [serviceaccounts/token], resourceNames: [ix-cli-admin], verbs: [create]}]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata: {name: ix-cli-operator-token, namespace: system}
roleRef: {apiGroup: rbac.authorization.k8s.io, kind: Role, name: ix-cli-operator-token}
subjects: [{kind: ServiceAccount, namespace: system, name: ix-cli-admin}]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata: {name: ix-cli-operator-proxy, namespace: auth}
rules:
  - {apiGroups: [""], resources: [services/proxy], resourceNames: ["http:auth-service:80"], verbs: [create]}
  - {apiGroups: [""], resources: [services/proxy], resourceNames: ["http:identity:80"], verbs: [get, create, patch, delete]}
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata: {name: ix-cli-operator-proxy, namespace: auth}
roleRef: {apiGroup: rbac.authorization.k8s.io, kind: Role, name: ix-cli-operator-proxy}
subjects: [{kind: ServiceAccount, namespace: system, name: ix-cli-admin}]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata: {name: auth-service-operator-234d8e2970ba}
rules: [{apiGroups: [authentication.k8s.io], resources: [tokenreviews], verbs: [create]}]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRoleBinding
metadata: {name: auth-service-operator-234d8e2970ba}
roleRef: {apiGroup: rbac.authorization.k8s.io, kind: ClusterRole, name: auth-service-operator-234d8e2970ba}
subjects: [{kind: ServiceAccount, namespace: auth, name: auth-service-operator-exchange}]
"#;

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
  progressDeadlineSeconds: 15
  selector: {matchLabels: {app: {{ .Chart.Name }}}}
  template:
    metadata: {labels: {app: {{ .Chart.Name }}}}
    spec:
      terminationGracePeriodSeconds: 1
      containers:
        - name: main
          image: busybox:1.36
          command: [sh, -c, {{ ternary "sleep 100000" "exit 1" .Values.healthy | quote }}]
          volumeMounts: [{name: settings, mountPath: /settings}]
      volumes: [{name: settings, configMap: {name: {{ .Chart.Name }}, defaultMode: 0755}}]
"#;

const CHILD_VALUES: &str = "marker: from-chart\nquoted: \"\"\nextra: on\nhealthy: true\n";

/// An umbrella with the workloads `web` and `worker`.
fn portal() -> Test<Package> {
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

fn auth() -> Test<Package> {
    Package::new(
        "charts/auth",
        "auth",
        Some("identity"),
        "ix-core",
        &[
            (
                "Chart.yaml",
                "apiVersion: v2\nname: auth\nversion: 1.0.0\ndependencies:\n  - {name: identity, version: 1.0.0, repository: \"\"}\n",
            ),
            ("values.yaml", "{}\n"),
            ("templates/operator.yaml", OPERATOR),
            (
                "charts/identity/Chart.yaml",
                "apiVersion: v2\nname: identity\nversion: 1.0.0\n",
            ),
            ("charts/identity/values.yaml", "{}\n"),
            ("charts/identity/templates/all.yaml", IDENTITY),
        ],
    )
}

/// The operator of a target that `ix` creates.
struct Host(Lab);

impl Host {
    fn create() -> Test<Self> {
        let host = Self(Lab::without_target()?);
        let unwanted = Package::new(
            "charts/unwanted",
            "apps",
            None,
            "unwanted",
            &[
                (
                    "Chart.yaml",
                    "apiVersion: v2\nname: unwanted\nversion: 1.0.0\n",
                ),
                ("values.yaml", "{}\n"),
            ],
        )?;
        Organization(vec![auth()?, portal()?, unwanted]).cache(&host.0.path("cache/ix"))?;
        // This host can use the usual ports for something else.
        host.0.operator_file(
            "config.d/clusters.yaml",
            &format!("{}:\n  httpPort: auto\n  httpsPort: auto\n", host.0.target),
        )?;
        host.domains(&["first.test", "second.test"])?;
        Ok(host)
    }

    fn domains(&self, hosts: &[&str]) -> Test {
        self.0.operator_file(
            "config.d/local.yaml",
            &format!(
                "domain:\n  hosts: [{}]\n  publicBaseUrl: https://identity.first.test\n",
                hosts.join(", ")
            ),
        )
    }

    fn ix(&self, args: &[&str]) -> Command {
        let mut command = self.0.command(&["local"]);
        command
            .args(args)
            .env("IX_SECRETS_BACKEND", "age-file")
            .env("IX_AGE_STORE", "isolated")
            // A busy host pulls and starts the infrastructure images slowly.
            .env("IX_CERT_MANAGER_TIMEOUT_SECONDS", "600")
            .env("IX_INGRESS_NGINX_TIMEOUT_SECONDS", "600")
            .env("IX_CERT_WAIT_TIMEOUT_SECONDS", "600")
            .env_remove("IX_GHCR_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_TOKEN");
        for (variable, directory) in [
            ("IX_WORKSPACE_ROOT", "workspace"),
            ("IX_GCP_CREDS_DIR", "gcp"),
            ("IX_VAULT_KEYS_DIR", "vault"),
            ("IX_AGE_VAULT_DATA_DIR", "age"),
            ("IX_PAPERCLIP_DATA_DIR", "paperclip"),
            ("IX_PAPERCLIP_DB_DIR", "paperclip-db"),
        ] {
            command.env(variable, self.0.path(directory));
        }
        command
    }

    fn kubectl(&self, args: &[&str]) -> Test<String> {
        self.0.kubectl(&self.0.target, args)
    }

    fn mounts(&self) -> Test<Value> {
        let mounts = run(Command::new("docker").args([
            "inspect",
            "--format",
            "{{json .HostConfig.Binds}}",
            &format!("{}-control-plane", self.0.target),
        ]))?;
        Ok(serde_json::from_str(&mounts)?)
    }

    fn clusters() -> Test<String> {
        run(Command::new("kind").args(["get", "clusters"]))
    }

    fn may(&self, account: &str, request: &[&str]) -> Test<bool> {
        // The command ends with a failure when the answer is no.
        let output = Command::new("kubectl")
            .arg("--kubeconfig")
            .arg(self.0.kubeconfig())
            .args(["--context", &format!("kind-{}", self.0.target)])
            .args(["auth", "can-i", "--as", account])
            .args(request)
            .output()?;
        match String::from_utf8_lossy(&output.stdout).trim() {
            "yes" => Ok(true),
            "no" => Ok(false),
            _ => Err(text(&output).into()),
        }
    }

    /// Number of administrator commands that the identity pod received.
    fn seeds(&self) -> Test<usize> {
        let calls = self.kubectl(&[
            "exec",
            "-n",
            "auth",
            "deployment/identity",
            "--",
            "sh",
            "-c",
            "cat /calls 2>/dev/null || true",
        ])?;
        Ok(calls.lines().count())
    }

    /// Names and resource versions of the managed Certificates.
    fn certificates(&self) -> Test<Vec<(String, String)>> {
        let rows = self.kubectl(&[
            "get",
            "certificates",
            "-A",
            "-o",
            "jsonpath={range .items[*]}{.metadata.name} {.metadata.resourceVersion}{\"\\n\"}{end}",
        ])?;
        Ok(rows
            .lines()
            .filter_map(|row| row.split_once(' '))
            .map(|(name, version)| (name.to_owned(), version.to_owned()))
            .collect())
    }

    /// Domains of one issued leaf, read from the certificate itself.
    fn issued(&self, namespace: &str, secret: &str) -> Test<Vec<String>> {
        let file = self.0.path("leaf.pem");
        fs::write(
            &file,
            self.kubectl(&[
                "get",
                "secret",
                secret,
                "-n",
                namespace,
                "-o",
                r#"go-template={{index .data "tls.crt" | base64decode}}"#,
            ])?,
        )?;
        let shown = run(Command::new("openssl")
            .args(["x509", "-noout", "-ext", "subjectAltName", "-in"])
            .arg(&file))?;
        let mut names: Vec<_> = shown
            .split([',', '\n'])
            .filter_map(|name| name.trim().strip_prefix("DNS:"))
            .map(str::to_owned)
            .collect();
        names.sort_unstable();
        Ok(names)
    }

    /// What a certificate refresh must leave alone.
    fn foundation(&self) -> Test<String> {
        let authority = self.kubectl(&[
            "get",
            "secrets",
            "-n",
            "cert-manager",
            "--field-selector",
            "type=kubernetes.io/tls",
            "-o",
            "jsonpath={.items[*].data}",
        ])?;
        assert!(authority.contains("tls.crt"), "no authority: {authority}");
        let ingress = self.kubectl(&[
            "get",
            "deployment/ingress-nginx-controller",
            "configmap/ingress-nginx-controller",
            "-n",
            "ingress-nginx",
            "-o",
            "jsonpath={range .items[*]}{.metadata.generation} {.spec} {.data}{end}",
        ])?;
        Ok(format!("{authority}\n{ingress}"))
    }
}

/// Content and change time of the DNS files and trust stores of this host.
fn host_files() -> Test<Vec<(String, SystemTime)>> {
    [
        "/etc/hosts",
        "/etc/resolv.conf",
        "/etc/ssl/certs",
        "/usr/local/share/ca-certificates",
    ]
    .into_iter()
    .filter(|path| Path::new(path).exists())
    .map(|path| {
        let metadata = fs::metadata(path)?;
        let content = if metadata.is_file() {
            fs::read_to_string(path)?
        } else {
            metadata.ino().to_string()
        };
        Ok((content, metadata.modified()?))
    })
    .collect()
}

#[allow(
    clippy::too_many_lines,
    reason = "one ordered run on one cluster that takes minutes to create"
)]
#[test]
#[ignore = "needs Docker, kind, kubectl, Helm, openssl and network; creates two disposable clusters"]
#[trace(
    "FR-054-AC-6",
    "FR-055-AC-6",
    "FR-067-AC-2",
    "FR-096-AC-4",
    "FR-160-AC-11",
    "IT-003-SC-01",
    "IT-003-SC-07"
)]
fn an_interrupted_init_and_an_interrupted_refresh_are_finished_by_a_retry() -> Test {
    let _turn = host_turn()?;
    let host = Host::create()?;
    let lab = &host.0;
    let files = host_files()?;
    let sentinel = (
        Lab::node_id(&lab.sentinel)?,
        lab.kubectl(&lab.sentinel, &["get", "namespaces", "-o", "name"])?,
    );
    let init = [
        "init",
        "--include-tag",
        "ix-core",
        "--exclude-tag",
        "unwanted",
    ];
    let has_target = |lab: &Lab| -> Test<bool> {
        let contexts = run(Command::new("kubectl")
            .arg("--kubeconfig")
            .arg(lab.kubeconfig())
            .args(["config", "get-contexts", "-o", "name"]))?;
        Ok(contexts.contains(&format!("kind-{}", lab.target)))
    };

    let mut first = Terminal::start(host.ix(&init))?;
    first.answer("GitHub Container Registry token", &format!("{TOKEN}\r"))?;
    while !has_target(lab)? {
        assert!(!first.ended()?, "init ended before it created the cluster");
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    first.interrupt()?;
    let (status, shown) = first.finish()?;
    assert_eq!(status.code(), Some(130), "{shown}");
    assert!(!shown.contains(TOKEN), "the terminal shows the credential");
    let node = Lab::node_id(&lab.target)?;
    let mounts = host.mounts()?;
    let workspace = lab.path("workspace");
    assert!(
        mounts
            .to_string()
            .contains(workspace.to_str().ok_or("path")?),
        "{mounts}"
    );

    // The retry has no terminal, so it uses the credential of the first run.
    let retried = host.ix(&init).stdin(Stdio::null()).output()?;
    let shown = text(&retried);
    assert!(retried.status.success(), "{shown}");
    assert!(!shown.contains(TOKEN), "the report shows the credential");
    assert_eq!(Lab::node_id(&lab.target)?, node);
    assert_eq!(host.mounts()?, mounts);
    let address = run(Command::new("docker").args([
        "inspect",
        "--format",
        "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}",
        &format!("{}-control-plane", lab.target),
    ]))?;
    for domain in ["first.test", "second.test"] {
        let guidance = format!("address=/.{domain}/{}", address.trim());
        assert!(shown.contains(&guidance), "missing {guidance}: {shown}");
    }
    assert_eq!(host_files()?, files);

    let releases = host.kubectl(&[
        "get",
        "secrets",
        "-A",
        "-l",
        "owner=helm,status=deployed",
        "-o",
        "jsonpath={range .items[*]}{.metadata.namespace}/{.metadata.labels.name} {end}",
    ])?;
    let mut releases: Vec<_> = releases.split_whitespace().collect();
    releases.sort_unstable();
    assert_eq!(releases, ["apps/portal", "auth/auth"]);

    // The administrator is seeded once, after identity became ready.
    assert_eq!(host.seeds()?, 1);
    let published = host.kubectl(&[
        "get",
        "secret",
        "admin-bootstrap",
        "-n",
        "system",
        "-o",
        "go-template={{.data.password | base64decode}}",
    ])?;
    assert_eq!(published, PASSWORD);
    let identity = "system:serviceaccount:auth:identity";
    let deletion = |name: &str| ["delete", "-n", "system", name].map(str::to_owned);
    let may = |account: &str, request: [String; 4]| {
        host.may(account, &request.each_ref().map(String::as_str))
    };
    assert!(may(identity, deletion("secrets/admin-bootstrap"))?);
    assert!(!may(identity, deletion("secrets/other"))?);
    assert!(!may(identity, deletion("configmaps/admin-bootstrap"))?);
    assert!(!may(
        "system:serviceaccount:auth:default",
        deletion("secrets/admin-bootstrap")
    )?);
    let policies = host.kubectl(&["get", "networkpolicies", "-n", "system", "-o", "name"])?;
    assert!(policies.contains("system-deny-all-ingress"), "{policies}");

    // The issued file administers identity and nothing of the cluster.
    let issued = lab.path("operator.yaml");
    let issued = issued.to_str().ok_or("path")?;
    run(&mut host.ix(&["auth", "kubeconfig", "issue", "--output", issued]))?;
    let scoped = |args: &[&str]| -> Test<String> {
        run(Command::new("kubectl")
            .args(["--kubeconfig", issued])
            .args(args))
    };
    let page = "/api/v1/namespaces/auth/services/http:identity:80/proxy/";
    assert_eq!(scoped(&["get", "--raw", page])?.trim(), "identity");
    let denied = scoped(&["get", "nodes"]);
    assert!(
        denied
            .as_ref()
            .is_err_and(|error| error.to_string().contains("Forbidden")),
        "{denied:?}"
    );

    interrupt_between_the_certificates(&host)?;

    assert_eq!(host_files()?, files);
    assert_eq!(
        (
            Lab::node_id(&lab.sentinel)?,
            lab.kubectl(&lab.sentinel, &["get", "namespaces", "-o", "name"])?
        ),
        sentinel
    );
    Ok(())
}

/// Extend the domains and interrupt the refresh after its first Certificate.
fn interrupt_between_the_certificates(host: &Host) -> Test {
    let lab = &host.0;
    lab.use_context(&lab.sentinel)?;
    let foundation = host.foundation()?;
    let before = host.certificates()?;
    let version = |rows: &[(String, String)], name: &str| {
        rows.iter()
            .find(|(row, _)| row == name)
            .map(|(_, version)| version.clone())
    };
    host.domains(&["first.test", "second.test", "third.test"])?;
    let path = lab.shim(
        "kubectl",
        "case \" $* \" in *' apply '*)\n  if test -e \"$lab/applied\"; then touch \"$lab/held\"; exec sleep 600; fi\n  \
         touch \"$lab/applied\" ;;\nesac",
    )?;
    let mut refresh = Terminal::start({
        let mut command = host.ix(&["cluster", "refresh-cert"]);
        command.env("PATH", path);
        command
    })?;
    lab.until("the second Certificate", |lab| {
        Ok(lab.path("held").exists())
    })?;
    assert!(!refresh.ended()?);
    refresh.interrupt()?;
    let (status, shown) = refresh.finish()?;
    assert_eq!(status.code(), Some(130), "{shown}");
    assert!(shown.contains("may have completed"), "{shown}");
    let partial = host.certificates()?;
    assert_ne!(
        version(&partial, "ix-dev-wildcard-cert"),
        version(&before, "ix-dev-wildcard-cert")
    );
    assert_eq!(version(&partial, "ix-tls"), version(&before, "ix-tls"));

    let refresh = ["cluster", "refresh-cert", "--if-needed"];
    run(&mut host.ix(&refresh))?;
    let wildcards = ["*.first.test", "*.second.test", "*.third.test"];
    assert_eq!(host.issued("default", "ix-dev-wildcard-tls")?, wildcards);
    assert_eq!(host.issued("ingress-nginx", "ix-tls")?, wildcards);
    let settled = host.certificates()?;
    let repeated = run(&mut host.ix(&refresh))?;
    assert!(repeated.contains("already cover"), "{repeated}");
    assert_eq!(host.certificates()?, settled);
    assert_eq!(host.foundation()?, foundation);
    Ok(())
}

/// A proxy that counts the connections of a program and answers none.
struct Network {
    address: String,
    calls: Arc<AtomicUsize>,
}

impl Network {
    fn start() -> Test<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = format!("http://{}", listener.local_addr()?);
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        thread::spawn(move || {
            for connection in listener.incoming() {
                counted.fetch_add(1, Ordering::SeqCst);
                drop(connection);
            }
        });
        Ok(Self { address, calls })
    }

    /// Send every remote call of the command here. Calls to this host stay direct.
    fn only_way<'a>(&self, command: &'a mut Command) -> &'a mut Command {
        for variable in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            command.env(variable, &self.address);
        }
        command
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("no_proxy", "127.0.0.1,localhost")
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[test]
#[ignore = "needs Docker, kind, kubectl, Helm and network; creates two disposable clusters"]
#[trace("FR-055-AC-6", "FR-067-AC-1", "FR-067-AC-5", "IT-003-SC-09")]
fn an_init_that_cannot_finish_creates_no_cluster_and_skip_auth_seeds_nobody() -> Test {
    let _turn = host_turn()?;
    let host = Host::create()?;
    let lab = &host.0;
    let clusters = Host::clusters()?;
    let is_absent = || -> Test {
        let now = Host::clusters()?;
        assert!(!now.lines().any(|name| name == lab.target), "{now}");
        Ok(())
    };
    assert!(clusters.contains(&lab.sentinel), "{clusters}");

    let shared = || {
        let mut command = host.ix(&["init", "--reconfigure-credentials"]);
        command.env_remove("IX_AGE_STORE");
        command
    };
    let refused = shared().stdin(Stdio::null()).output()?;
    assert_eq!(refused.status.code(), Some(2), "{}", text(&refused));
    assert!(text(&refused).contains("shared age"), "{}", text(&refused));
    let (status, shown) = Terminal::start(shared())?.finish()?;
    assert_eq!(status.code(), Some(2), "{shown}");
    is_absent()?;

    let init = || {
        let mut command = host.ix(&["init", "--skip-auth"]);
        command.env("IX_GHCR_TOKEN", TOKEN).stdin(Stdio::null());
        command
    };
    let network = Network::start()?;
    let present = lab.path("cert-manager.yaml");
    fs::write(&present, "")?;
    let missing = network
        .only_way(&mut init())
        .args(["--offline", "--cert-manager-manifest"])
        .arg(&present)
        .arg("--ingress-manifest")
        .arg(lab.path("ingress-nginx.yaml"))
        .output()?;
    assert_eq!(missing.status.code(), Some(1), "{}", text(&missing));
    let reason = "A required pinned Kubernetes manifest is unavailable locally.";
    assert!(text(&missing).contains(reason), "{}", text(&missing));
    assert_eq!(network.calls(), 0);
    is_absent()?;

    // Without the flag, the same host asks the registry for the chart that it lacks.
    let charts = lab.path("cache/ix/deployments/charts");
    fs::rename(&charts, lab.path("away"))?;
    let unreachable = network.only_way(&mut init()).output()?;
    assert!(!unreachable.status.success(), "{}", text(&unreachable));
    assert_ne!(network.calls(), 0, "{}", text(&unreachable));
    is_absent()?;
    if charts.exists() {
        fs::remove_dir_all(&charts)?;
    }
    fs::rename(lab.path("away"), &charts)?;

    let created = init().output()?;
    assert!(created.status.success(), "{}", text(&created));
    assert!(
        text(&created).contains("auth/auth: converged"),
        "{}",
        text(&created)
    );
    assert_eq!(host.seeds()?, 0);
    let secrets = host.kubectl(&["get", "secrets", "-n", "system", "-o", "name"])?;
    assert!(!secrets.contains("admin-bootstrap"), "{secrets}");
    Ok(())
}
