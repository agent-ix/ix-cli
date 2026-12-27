// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! FR-045 on a real API server and its token controller.
//!
//! The cluster holds the operator objects of the auth chart and no identity service,
//! because a rotation makes no identity request.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ix_trace_rs::trace;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{Test, deleted, host_turn, run, text};

const OPERATOR: &str = "system:serviceaccount:system:ix-cli-admin";

/// One disposable cluster and the isolated state of its administrator.
struct Lab {
    root: TempDir,
    name: String,
}

impl Drop for Lab {
    fn drop(&mut self) {
        if !deleted(|| {
            Command::new("kind")
                .args(["delete", "cluster", "--name", &self.name, "--kubeconfig"])
                .arg(self.path("kubeconfig"))
                .status()
        }) {
            eprintln!("cluster {} was not deleted", self.name);
        }
    }
}

impl Lab {
    fn create() -> Test<Self> {
        let lab = Self {
            root: TempDir::new()?,
            name: format!("ix-it-{}-rotation", std::process::id()),
        };
        run(Command::new("kind")
            .args(["create", "cluster", "--wait", "180s", "--name", &lab.name])
            .arg("--kubeconfig")
            .arg(lab.path("kubeconfig")))?;
        for namespace in ["system", "auth"] {
            lab.kubectl(&["create", "namespace", namespace])?;
        }
        fs::create_dir_all(lab.path("chart/templates"))?;
        fs::write(
            lab.path("chart/Chart.yaml"),
            "apiVersion: v2\nname: auth\nversion: 1.0.0\n",
        )?;
        let documents: Vec<String> = objects().iter().map(Value::to_string).collect();
        fs::write(
            lab.path("chart/templates/operator.yaml"),
            documents.join("\n---\n"),
        )?;
        lab.helm(&["install"], &[])?;
        Ok(lab)
    }

    /// Run one Helm command on the release `auth`.
    fn helm(&self, command: &[&str], flags: &[&str]) -> Test<String> {
        run(Command::new("helm")
            .args(command)
            .arg("auth")
            .arg(self.path("chart"))
            .args(["-n", "auth", "--kubeconfig"])
            .arg(self.path("kubeconfig"))
            .args(flags)
            .env("HOME", self.path("home")))
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    fn kubectl(&self, args: &[&str]) -> Test<String> {
        run(Command::new("kubectl")
            .arg("--kubeconfig")
            .arg(self.path("kubeconfig"))
            .args(args))
    }

    fn object(&self, resource: &str) -> Test<Value> {
        let text = self.kubectl(&["get", resource, "-n", "system", "-o", "json"])?;
        Ok(serde_json::from_str(&text)?)
    }

    /// The token Secret after the token controller filled it.
    fn token_secret(&self) -> Test<Value> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let secret = self.object("secret/ix-cli-admin-token")?;
            if secret.pointer("/data/token").is_some() {
                return Ok(secret);
            }
            if Instant::now() >= deadline {
                return Err("the token Secret was not filled".into());
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    fn ix(&self, kubeconfig: &Path, args: &[&str]) -> Test<Output> {
        Ok(Command::new(env!("CARGO_BIN_EXE_ix"))
            .args(["local", "auth", "kubeconfig"])
            .args(args)
            .current_dir(self.root.path())
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_DATA_HOME", self.path("share"))
            .env("KUBECONFIG", kubeconfig)
            .env("IX_KIND_CLUSTER_NAME", &self.name)
            .env("NO_COLOR", "1")
            .env_remove("DOCKER_CONTEXT")
            .env_remove("IX_CONFIG_ROOT")
            .output()?)
    }
}

/// The user that the API server authenticates for one client configuration.
fn user(kubeconfig: &Path) -> Test<Result<String, String>> {
    let output = Command::new("kubectl")
        .arg("--kubeconfig")
        .arg(kubeconfig)
        .args([
            "auth",
            "whoami",
            "-o",
            "jsonpath={.status.userInfo.username}",
        ])
        .output()?;
    Ok(if output.status.success() {
        Ok(String::from_utf8(output.stdout)?)
    } else {
        Err(String::from_utf8(output.stderr)?)
    })
}

/// Wait until the API server refuses a credential that it may have cached as valid.
fn refused(kubeconfig: &Path) -> Test<Duration> {
    let start = Instant::now();
    loop {
        match user(kubeconfig)? {
            Err(cause) if cause.contains("Unauthorized") || cause.contains("logged in") => {
                return Ok(start.elapsed());
            }
            reply if start.elapsed() > Duration::from_secs(60) => {
                return Err(format!("the credential still works: {reply:?}").into());
            }
            _ => thread::sleep(Duration::from_secs(1)),
        }
    }
}

fn field<'v>(object: &'v Value, pointer: &str) -> Test<&'v str> {
    Ok(object
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("no {pointer}"))?)
}

fn token(secret: &Value) -> Test<String> {
    Ok(String::from_utf8(
        STANDARD.decode(field(secret, "/data/token")?)?,
    )?)
}

/// The operator objects of the auth chart that a rotation and an issuance need.
fn objects() -> [Value; 6] {
    let rbac = "rbac.authorization.k8s.io/v1";
    let named = |name: &str, namespace: &str| json!({"name": name, "namespace": namespace});
    let binding = |name: &str, namespace: &str| {
        json!({
            "apiVersion": rbac, "kind": "RoleBinding", "metadata": named(name, namespace),
            "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": name},
            "subjects": [{"kind": "ServiceAccount", "name": "ix-cli-admin", "namespace": "system"}],
        })
    };
    let rule = |resource: &str, name: &str, verbs: &[&str]| {
        json!({
            "apiGroups": [""], "resources": [resource], "resourceNames": [name], "verbs": verbs,
        })
    };
    [
        json!({
            "apiVersion": "v1", "kind": "ServiceAccount",
            "metadata": {
                "name": "ix-cli-admin", "namespace": "system",
                "labels": {"app.kubernetes.io/name": "identity"},
                "annotations": {"agent-ix.org/purpose": "operator"},
            },
        }),
        json!({
            "apiVersion": "v1", "kind": "Secret", "type": "kubernetes.io/service-account-token",
            "metadata": {
                "name": "ix-cli-admin-token", "namespace": "system",
                "labels": {"app.kubernetes.io/name": "identity"},
                "annotations": {"kubernetes.io/service-account.name": "ix-cli-admin"},
            },
        }),
        json!({
            "apiVersion": rbac, "kind": "Role",
            "metadata": named("ix-cli-operator-token", "system"),
            "rules": [rule("serviceaccounts/token", "ix-cli-admin", &["create"])],
        }),
        binding("ix-cli-operator-token", "system"),
        json!({
            "apiVersion": rbac, "kind": "Role",
            "metadata": named("ix-cli-operator-proxy", "auth"),
            "rules": [
                rule("services/proxy", "http:auth-service:80", &["create"]),
                rule("services/proxy", "http:identity:80", &["get", "create", "patch", "delete"]),
            ],
        }),
        binding("ix-cli-operator-proxy", "auth"),
    ]
}

#[test]
#[ignore = "needs Docker, kind, kubectl and Helm; creates one disposable cluster"]
#[trace(
    "FR-045-AC-2",
    "FR-045-AC-3",
    "FR-045-AC-4",
    "FR-045-AC-6",
    "FR-045-AC-8",
    "FR-045-AC-9",
    "FR-045-AC-10",
    "FR-045-AC-14",
    "FR-045-AC-18",
    "FR-045-AC-19"
)]
fn a_rotation_revokes_every_earlier_operator_credential() -> Test {
    let _turn = host_turn()?;
    let lab = Lab::create()?;
    let administrator = lab.path("kubeconfig");
    let before = lab.token_secret()?;
    let account = lab.object("serviceaccount/ix-cli-admin")?;
    let uid = field(&account, "/metadata/uid")?;

    let issued = lab.path("issued");
    let output = issued.to_str().ok_or("no path")?;
    let reply = lab.ix(&administrator, &["issue", "--output", output])?;
    assert!(reply.status.success(), "{}", text(&reply));
    let earlier = lab.path("earlier");
    fs::copy(&issued, &earlier)?;
    // The operator profile lets a holder mint tokens that outlive the Secret.
    let minted = run(Command::new("kubectl")
        .arg("--kubeconfig")
        .arg(&earlier)
        .args(["create", "token", "ix-cli-admin", "-n", "system"]))?;
    let mut config: Value = serde_json::from_slice(&fs::read(&earlier)?)?;
    *config
        .pointer_mut("/users/0/user/token")
        .ok_or("no token")? = json!(minted.trim());
    let bound = lab.path("bound");
    fs::write(&bound, config.to_string())?;
    for credential in [&earlier, &bound] {
        assert_eq!(user(credential)?.as_deref(), Ok(OPERATOR));
    }

    // Neither a run that cannot ask nor the operator itself replaces the account.
    for (kubeconfig, args, code) in [
        (&administrator, ["rotate"].as_slice(), 2),
        (&issued, &["rotate", "--force"], 1),
    ] {
        let reply = lab.ix(kubeconfig, args)?;
        assert_eq!(reply.status.code(), Some(code), "{}", text(&reply));
        let live = lab.object("serviceaccount/ix-cli-admin")?;
        assert_eq!(field(&live, "/metadata/uid")?, uid);
    }

    let rotate = ["rotate", "--force", "--reissue", "--output", output];
    let reply = lab.ix(&administrator, &rotate)?;
    assert!(reply.status.success(), "{}", text(&reply));
    let after = lab.token_secret()?;
    let replaced = lab.object("serviceaccount/ix-cli-admin")?;
    let new_uid = field(&replaced, "/metadata/uid")?;
    assert_ne!(new_uid, uid);
    for pointer in ["/metadata/labels", "/metadata/annotations"] {
        assert_eq!(replaced.pointer(pointer), account.pointer(pointer));
    }
    let (old, new) = (token(&before)?, token(&after)?);
    assert_ne!(old, new);
    let shown = text(&reply);
    assert!(!shown.contains(&old) && !shown.contains(&new));

    assert_eq!(user(&issued)?.as_deref(), Ok(OPERATOR));
    assert_eq!(issued.metadata()?.permissions().mode() & 0o777, 0o600);
    for credential in [&earlier, &bound] {
        eprintln!("refused after {:?}", refused(credential)?);
    }

    // The token controller deletes a Secret that names an account it does not know.
    thread::sleep(Duration::from_secs(60));
    let kept = lab.object("secret/ix-cli-admin-token")?;
    for pointer in ["/metadata/uid", "/data/token"] {
        assert_eq!(field(&kept, pointer)?, field(&after, pointer)?);
    }
    let bound_uid = "/metadata/annotations/kubernetes.io~1service-account.uid";
    assert_eq!(field(&kept, bound_uid)?, new_uid);

    // The state after a rotation that stopped between the deletion and the creation.
    lab.kubectl(&["delete", "serviceaccount", "ix-cli-admin", "-n", "system"])?;
    let reply = lab.ix(&administrator, &rotate)?;
    assert_eq!(reply.status.code(), Some(1), "{}", text(&reply));
    assert!(
        text(&reply).contains("helm upgrade auth"),
        "{}",
        text(&reply)
    );
    lab.helm(&["upgrade"], &["--reuse-values"])?;
    let reply = lab.ix(&administrator, &rotate)?;
    assert!(reply.status.success(), "{}", text(&reply));
    assert_eq!(user(&issued)?.as_deref(), Ok(OPERATOR));
    Ok(())
}
