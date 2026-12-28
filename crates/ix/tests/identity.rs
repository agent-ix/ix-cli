// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Assembled identity routes against a loopback Kubernetes API and stub cluster programs.

#![cfg(target_os = "linux")]
#![allow(clippy::expect_used)]

#[path = "identity/operator.rs"]
mod operator;

use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::OsString;
use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::mem::MaybeUninit;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ix_secrets::{AgeStores, BackendMode, Declaration, LegacyId, SecretValue, Session};
use ix_secrets::{SystemKeyring, admitted_root};
use ix_trace_rs::trace;
use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde_json::{Value, json};

const CA: &[u8] = include_bytes!("../../ix-marketplace/tests/fixtures/loopback-ca.der");
const CERT: &[u8] = include_bytes!("../../ix-marketplace/tests/fixtures/loopback-server.der");
const KEY: &[u8] = include_bytes!("../../ix-marketplace/tests/fixtures/loopback-test-key.der");
const TENANT: &str = "72c658aa-34a4-4d76-925a-dbe31d72c0ad";
const OPERATOR: &str = "system:serviceaccount:system:ix-cli-admin";
const PRINCIPAL: &str = "selected-principal";
/// Bearer of the operator `ServiceAccount`. Kubernetes denies it every `kubectl` step.
const ISSUED: &str = "issued-operator-bearer";
const SESSION: &str = "sentinel-service-session";
const INVITE: &[&str] = &["invite", "person@example.test"];
const RECOVER: &[&str] = &["reset-admin"];

type Test<T = ()> = Result<T, Box<dyn Error>>;

/// Path and `Authorization` value of each API request.
type Requests = Arc<Mutex<Vec<(String, String)>>>;

/// One API request with the headers that carry a credential.
struct Request {
    method: String,
    path: String,
    authorization: String,
    operator: String,
    body: Vec<u8>,
}

/// Status and body of the reply to one request.
type Handler = dyn Fn(&Request) -> (u16, Value) + Send + Sync;

struct Site {
    root: tempfile::TempDir,
    server: String,
    requests: Requests,
    /// The user that the API reports for the selected principal.
    subject: Arc<Mutex<&'static str>>,
    bus: UnixListener,
}

/// A client configuration whose current context is `name`.
fn kubeconfig(name: &str, server: &str, ca: &str, token: &str) -> String {
    json!({
        "apiVersion":"v1", "kind":"Config", "current-context":name,
        "clusters":[{"name":"cluster","cluster":{
            "server":server, "certificate-authority-data":ca}}],
        "contexts":[{"name":name,"context":{"cluster":"cluster","user":"user"}}],
        "users":[{"name":"user","user":{"token":token}}],
    })
    .to_string()
}

fn trust() -> String {
    STANDARD.encode(format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        STANDARD.encode(CA),
    ))
}

impl Site {
    fn new() -> Test<Self> {
        let subject = Arc::new(Mutex::new(OPERATOR));
        let reported = Arc::clone(&subject);
        Self::serving(
            subject,
            Arc::new(move |request| {
                let subject = *reported.lock().unwrap_or_else(PoisonError::into_inner);
                (200, reply(&request.path, subject))
            }),
        )
    }

    /// Serve the API of `handler`, which decides alone which subject a credential has.
    fn serving(subject: Arc<Mutex<&'static str>>, handler: Arc<Handler>) -> Test<Self> {
        let root = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let server = format!("https://{}", listener.local_addr()?);
        let bus = UnixListener::bind(root.path().join("bus"))?;
        bus.set_nonblocking(true)?;
        let site = Self {
            root,
            server,
            requests: Requests::default(),
            subject,
            bus,
        };
        let mut directory = DirBuilder::new();
        directory.recursive(true).mode(0o700);
        directory.create(site.user())?;
        directory.create(site.path("tools"))?;
        site.programs()?;
        fs::write(
            site.path("kind"),
            kubeconfig("kind-fixture", &site.server, &trust(), "kind-administrator"),
        )?;
        let requests = Arc::clone(&site.requests);
        thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                // A client that gives up leaves its own failure to report.
                let _ = answer(socket, &requests, &*handler);
            }
        });
        Ok(site)
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    /// The user configuration of the private home.
    fn user(&self) -> PathBuf {
        self.path("home/.config/ix")
    }

    /// Stubs that log each step. `kubectl` selects another cluster after its first answer.
    fn programs(&self) -> Test {
        let deployment = json!({
            "metadata":{"name":"identity","namespace":"auth"},
            "spec":{"template":{"spec":{"containers":[{
                "name":"fastapi",
                "env":[{"name":"IDENTITY_PUBLIC_BASE_URL","value":"https://identity.example.test"}],
                "envFrom":[
                    {"configMapRef":{"name":"identity-config"}},
                    {"secretRef":{"name":"identity-secrets"}}]
            }]}}}
        });
        let credential = json!({
            "user_id":"d55b9574-9bd5-4d8a-98fb-25706ded5d1c", "username":"admin",
            "email":"admin@example.test", "password":"fixture-temporary",
            "expires_at":"2099-01-01T12:00:00Z",
            "login_url":"https://identity.example.test/login"
        });
        let token = json!({
            "apiVersion":"v1", "kind":"Secret", "type":"kubernetes.io/service-account-token",
            "metadata":{"name":"ix-cli-admin-token", "namespace":"system",
                "annotations":{"kubernetes.io/service-account.name":"ix-cli-admin"}},
            "data":{"token":STANDARD.encode(ISSUED)},
        });
        let namespaces = ["apps", "auth", "system"].map(|name| json!({"metadata":{"name":name}}));
        let namespaces = json!({ "items": namespaces });
        let site = self.root.path().display();
        let kubectl = format!(
            r#"echo "$*" >> '{site}/steps'
if [ "$1 $2" = "config view" ]; then
  cat '{site}/ambient'; cp '{site}/other' '{site}/ambient'; exit
fi
cat "$KUBECONFIG" >> '{site}/configs'; echo >> '{site}/configs'
if grep -q '{ISSUED}' "$KUBECONFIG"; then echo "$*" >> '{site}/forbidden'; exit 1; fi
shift 2
case "$*" in
"auth can-i "*) echo yes ;;
"get secret/admin-bootstrap "*) ;;
"get secret/ix-cli-admin-token "*) echo '{token}' ;;
"get namespaces "*) echo '{namespaces}' ;;
"get deployment/identity "*) echo '{deployment}' ;;
"exec "*) echo '{credential}' ;;
"apply "*) cat > /dev/null ;;
*) exit 1 ;;
esac"#
        );
        for (name, body) in [
            ("docker", "echo fixture-daemon".to_owned()),
            ("kind", format!("cat '{site}/kind'")),
            ("kubectl", kubectl),
        ] {
            let source = self.path("script");
            fs::write(&source, format!("#!/bin/sh\n{body}\n"))?;
            // Another process writes the executable. A write handle in this one could leak
            // into a concurrent child and make the new file busy.
            let installed = Command::new("/usr/bin/install")
                .args(["-m", "700"])
                .args([source, self.path("tools").join(name)])
                .status()?;
            assert!(installed.success());
        }
        Ok(())
    }

    /// Run `ix local auth` with `ambient` as the caller's client configuration.
    fn run(&self, subject: &'static str, ambient: &str, route: &[&str]) -> Test<Output> {
        *self.subject.lock().unwrap_or_else(PoisonError::into_inner) = subject;
        fs::write(self.path("ambient"), ambient)?;
        fs::write(
            self.path("other"),
            kubeconfig("work", "https://127.0.0.1:1", "b3RoZXI=", "other-principal"),
        )?;
        fs::write(self.path("steps"), "")?;
        fs::write(self.path("configs"), "")?;
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        Ok(Command::new(env!("CARGO_BIN_EXE_ix"))
            .args(["local", "auth"])
            .args(route)
            .env_clear()
            .env("HOME", self.path("home"))
            .env(
                "PATH",
                std::env::join_paths([
                    self.path("tools"),
                    PathBuf::from("/usr/bin"),
                    PathBuf::from("/bin"),
                ])?,
            )
            .env("DOCKER_HOST", "unix:///fixture/docker.sock")
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", self.path("bus").display()),
            )
            .env("IX_TELEMETRY", "false")
            .env("IX_AGE_STORE", "isolated")
            .env("IX_KIND_CLUSTER_NAME", "fixture")
            .current_dir(self.root.path())
            .output()?)
    }

    /// Run a scoped route and the recovery route through an alias of the selected cluster.
    fn run_both(&self) -> Test<Vec<Output>> {
        let ambient = kubeconfig("work", &self.server, &trust(), PRINCIPAL);
        [(OPERATOR, INVITE), ("kubernetes-admin", RECOVER)]
            .into_iter()
            .map(|(subject, route)| {
                let output = self.run(subject, &ambient, route)?;
                assert!(output.status.success(), "{route:?}: {output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stdout).contains("Cluster  fixture"),
                    "{output:?}"
                );
                self.check_captured(route)?;
                Ok(output)
            })
            .collect()
    }

    /// Every step used the context, server, trust and principal of the first read.
    fn check_captured(&self, route: &[&str]) -> Test {
        let steps = fs::read_to_string(self.path("steps"))?;
        let mut steps = steps.lines();
        assert!(
            steps
                .next()
                .is_some_and(|step| step.starts_with("config view "))
        );
        assert!(steps.all(|step| step.starts_with("--context work ")));
        let configs = fs::read_to_string(self.path("configs"))?;
        let captured: Value =
            serde_json::from_str(&kubeconfig("work", &self.server, &trust(), PRINCIPAL))?;
        for config in configs.lines() {
            assert_eq!(serde_json::from_str::<Value>(config)?, captured);
        }
        let requests = self.requests();
        assert_ne!(requests.len(), 0);
        for (path, authorization) in &requests {
            assert_eq!(authorization, &format!("Bearer {PRINCIPAL}"), "{path}");
        }
        if route == RECOVER {
            assert!(configs.lines().count() > 5, "{configs}");
        } else {
            assert!(
                requests
                    .last()
                    .is_some_and(|(path, _)| path.ends_with("/internal/users/invite"))
            );
        }
        Ok(())
    }

    fn requests(&self) -> Vec<(String, String)> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

fn answer(mut socket: TcpStream, requests: &Requests, handler: &Handler) -> io::Result<()> {
    let limit = Some(Duration::from_secs(5));
    socket.set_read_timeout(limit)?;
    socket.set_write_timeout(limit)?;
    let config = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(io::Error::other)?
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from(CERT)],
        PrivatePkcs8KeyDer::from(KEY).into(),
    )
    .map_err(io::Error::other)?;
    let mut connection = ServerConnection::new(Arc::new(config)).map_err(io::Error::other)?;
    connection.complete_io(&mut socket)?;
    let mut stream = BufReader::new(StreamOwned::new(connection, socket));

    let mut line = String::new();
    stream.read_line(&mut line)?;
    let mut parts = line.split(' ').map(str::to_owned);
    let (method, path) = (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
    );
    let (mut authorization, mut operator, mut length) = (String::new(), String::new(), 0);
    loop {
        line.clear();
        stream.read_line(&mut line)?;
        let Some((name, value)) = line.trim_end().split_once(": ") else {
            break;
        };
        match name.to_ascii_lowercase().as_str() {
            "authorization" => value.clone_into(&mut authorization),
            "x-ix-operator-authorization" => value.clone_into(&mut operator),
            "content-length" => length = value.parse().map_err(io::Error::other)?,
            _ => {}
        }
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body)?;
    requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((path.clone(), authorization.clone()));

    let (status, reply) = handler(&Request {
        method,
        path,
        authorization,
        operator,
        body,
    });
    let reply = reply.to_string();
    write!(
        stream.get_mut(),
        "HTTP/1.1 {status} Fixture\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",
        reply.len()
    )?;
    stream.get_mut().flush()
}

fn reply(path: &str, subject: &str) -> Value {
    const SCOPE: &str = "identity:internal:user_invite";
    match path.rsplit('/').next().unwrap_or_default() {
        "selfsubjectreviews" => json!({
            "apiVersion":"authentication.k8s.io/v1", "kind":"SelfSubjectReview",
            "status":{"userInfo":{"username":subject}},
        }),
        "token" => json!({"status":{"token":"subject-token"}}),
        "operator" => json!({
            "access_token":"scoped-token",
            "issued_token_type":"urn:ietf:params:oauth:token-type:access_token",
            "token_type":"Bearer", "expires_in":300, "scope":SCOPE,
            "tenant_id":TENANT, "contract":"ix-operator/1",
        }),
        "grant" => json!({
            "contract":"ix-operator/1", "subject":OPERATOR, "tenant_id":TENANT,
            "tenant_status":"active", "scopes":[SCOPE],
            "registration_mode":"invite_only", "password_reset_mode":"email",
            "reset_expiry_hours":{"minimum":1,"maximum":12},
        }),
        "invite" => json!({
            "invite_url":"https://identity.example.test/invite?token=fixture",
            "expires_at":"2099-01-01T00:00:00Z", "email_sent":false,
        }),
        _ => json!({}),
    }
}

#[test]
#[trace("FR-095-AC-1")]
fn another_cluster_with_the_same_context_name_receives_nothing() -> Test {
    let site = Site::new()?;
    for (server, ca) in [
        ("https://127.0.0.1:1", trust()),
        (site.server.as_str(), "b3RoZXI=".to_owned()),
    ] {
        let ambient = kubeconfig("kind-platform", server, &ca, PRINCIPAL);
        for (subject, route) in [(OPERATOR, INVITE), ("kubernetes-admin", RECOVER)] {
            let output = site.run(subject, &ambient, route)?;
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert_eq!(output.stdout, b"");
            let steps = fs::read_to_string(site.path("steps"))?;
            assert!(
                steps.lines().all(|step| step.starts_with("config view ")),
                "{steps}"
            );
            assert_eq!(site.requests(), []);
        }
    }
    Ok(())
}

#[test]
#[trace("FR-095-AC-1", "FR-065-AC-5")]
fn an_alias_keeps_its_captured_cluster_when_the_caller_selects_another() -> Test {
    let site = Site::new()?;
    site.run_both()?;
    Ok(())
}

/// Store login tokens and their record as the login service does.
fn store_session(site: &Site) -> Test {
    let session = Session::new(
        BackendMode::AgeFile,
        SystemKeyring,
        AgeStores::new(admitted_root(&site.user()), Some("isolated".into())),
        (|_| None) as fn(&str) -> Option<OsString>,
    );
    for kind in ["access", "refresh"] {
        let id = LegacyId::try_new(&format!("core.auth-{kind}-token-filament-dev-ix-0cnutlt"))?;
        session.set(
            &Declaration::legacy(id, None)?,
            &SecretValue::new(SESSION.to_owned()),
            &|| false,
        )?;
    }
    fs::write(
        site.user().join("config.yaml"),
        format!(
            "secretsBackend: age-file\nauth:\n  hosts:\n    filament-dev-ix-0cnutlt:\n      expiresAt: 4070908800000\n      audience: {SESSION}\n      scope: openid\n      host: filament.dev.ix\n"
        ),
    )?;
    Ok(())
}

/// Every file below `directory` with its content.
fn files(directory: &Path) -> io::Result<Vec<(PathBuf, Vec<u8>)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            found.extend(files(&path)?);
        } else {
            let content = fs::read(&path)?;
            found.push((path, content));
        }
    }
    found.sort();
    Ok(found)
}

/// Report each later open or change of an entry in `directory` and below.
fn watch(queue: &OwnedFd, directory: &Path) -> io::Result<()> {
    inotify::add_watch(
        queue,
        directory,
        WatchFlags::OPEN
            | WatchFlags::CREATE
            | WatchFlags::MODIFY
            | WatchFlags::DELETE
            | WatchFlags::MOVE,
    )?;
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            watch(queue, &path)?;
        }
    }
    Ok(())
}

/// Names of the entries that were opened or changed since the last call.
fn touched(queue: &OwnedFd) -> io::Result<BTreeSet<String>> {
    let mut buffer = [MaybeUninit::uninit(); 4096];
    let mut reader = inotify::Reader::new(queue, &mut buffer);
    let mut names = BTreeSet::new();
    loop {
        match reader.next() {
            Ok(event) => names.extend(
                event
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned()),
            ),
            Err(rustix::io::Errno::AGAIN) => return Ok(names),
            Err(error) => return Err(error.into()),
        }
    }
}

#[test]
#[trace("FR-095-AC-4", "FR-075-AC-8")]
fn scoped_and_recovery_routes_never_touch_a_login_session() -> Test {
    let site = Site::new()?;
    site.run_both()?;
    assert!(!site.user().join("auth").exists());

    store_session(&site)?;
    let before = files(&site.user())?;
    assert!(before.len() > 2, "{before:?}");
    let queue = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC)?;
    watch(&queue, &site.user())?;
    assert_eq!(files(&site.user())?, before);
    let session = touched(&queue)?;
    assert!(session.contains("config.yaml"), "{session:?}");

    for output in site.run_both()? {
        for stream in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains(SESSION));
        }
    }
    let used = touched(&queue)?;
    assert!(used.is_disjoint(&session), "{used:?}");
    assert_eq!(files(&site.user())?, before);
    // The other place for the tokens is the desktop keyring.
    let refused = site.bus.accept().expect_err("no keyring client");
    assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
    Ok(())
}
