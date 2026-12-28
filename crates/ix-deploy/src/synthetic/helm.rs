// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Client that sends the request sequence of Helm to the API in its kubeconfig.
//!
//! The ignored tests of the live provider run the same scenarios with real Helm.

use std::fmt::Write as _;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::effects::{CLUSTER_KINDS, KINDS};

type Failure = Box<dyn std::error::Error>;

/// Requests of one client process to one API endpoint.
pub struct Client {
    address: String,
    base: String,
}

impl Client {
    pub fn open(kubeconfig: &Path) -> Result<Self, Failure> {
        let config: Value = serde_json::from_slice(&fs::read(kubeconfig)?)?;
        let server = config
            .pointer("/clusters/0/cluster/server")
            .and_then(Value::as_str)
            .and_then(|server| server.strip_prefix("http://"))
            .ok_or("no server")?;
        let (address, base) = server.split_once('/').unwrap_or((server, ""));
        Ok(Self {
            address: address.to_owned(),
            base: format!("/{base}"),
        })
    }

    pub fn send(&self, method: &str, path: &str, body: &Value) -> Result<(u16, Value), Failure> {
        let format = if method == "PATCH" {
            "application/strategic-merge-patch+json"
        } else {
            "application/json"
        };
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        self.raw(&format!(
            "{method} {}{path} HTTP/1.1\r\nHost: fixture\r\nContent-Type: {format}\r\nContent-Length: {}\r\n\r\n{body}",
            self.base,
            body.len()
        ))
    }

    /// Send exact bytes and read the status and the JSON body.
    pub fn raw(&self, request: &str) -> Result<(u16, Value), Failure> {
        let mut stream = TcpStream::connect(&self.address)?;
        stream.write_all(request.as_bytes())?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply)?;
        let (head, body) = reply.split_once("\r\n\r\n").ok_or("no reply head")?;
        let status = head.split(' ').nth(1).ok_or("no status")?.parse()?;
        Ok((status, serde_json::from_str(body).unwrap_or(Value::Null)))
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    /// Read one path as plain text.
    pub fn text(&self, path: &str) -> Result<String, Failure> {
        let mut stream = TcpStream::connect(&self.address)?;
        stream.write_all(format!("GET {}{path} HTTP/1.1\r\n\r\n", self.base).as_bytes())?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply)?;
        Ok(reply)
    }

    fn confirmed(&self, method: &str, path: &str, body: &Value) -> Result<Value, Failure> {
        let (status, reply) = self.send(method, path, body)?;
        if (200..300).contains(&status) {
            Ok(reply)
        } else {
            Err(format!("{method} {path}: {status}").into())
        }
    }
}

#[derive(Clone)]
struct Document {
    path: String,
    text: String,
    body: Value,
}

impl Document {
    fn phases(&self) -> Option<&str> {
        self.body
            .pointer("/metadata/annotations/helm.sh~1hook")?
            .as_str()
    }

    fn policy(&self) -> &str {
        self.body
            .pointer("/metadata/annotations/helm.sh~1hook-delete-policy")
            .and_then(Value::as_str)
            .unwrap_or("before-hook-creation")
    }

    fn name(&self) -> &str {
        self.body
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    fn collection(&self, release_namespace: &str) -> String {
        let field = |name: &str| self.body.get(name).and_then(Value::as_str);
        let (version, kind) = (field("apiVersion"), field("kind"));
        let namespace = self
            .body
            .pointer("/metadata/namespace")
            .and_then(Value::as_str)
            .unwrap_or(release_namespace);
        let cluster = CLUSTER_KINDS
            .iter()
            .find(|(served, known, _)| Some(*served) == version && Some(*known) == kind);
        if let Some((version, _, plural)) = cluster {
            let root = if *version == "v1" { "api" } else { "apis" };
            return format!("/{root}/{version}/{plural}");
        }
        KINDS
            .iter()
            .find(|(served, known, _)| Some(*served) == version && Some(*known) == kind)
            .map(|(version, _, plural)| {
                let root = if *version == "v1" { "api" } else { "apis" };
                format!("/{root}/{version}/namespaces/{namespace}/{plural}")
            })
            .unwrap_or_default()
    }

    fn object(&self, release_namespace: &str) -> String {
        format!("{}/{}", self.collection(release_namespace), self.name())
    }
}

/// Chart directory of a source checkout, or an unpacked chart archive.
struct Opened {
    root: PathBuf,
    _unpacked: Option<TempDir>,
}

impl Opened {
    fn chart(path: &Path) -> Result<Self, Failure> {
        if path.is_dir() {
            return Ok(Self {
                root: path.to_owned(),
                _unpacked: None,
            });
        }
        let unpacked = TempDir::new()?;
        tar::Archive::new(GzDecoder::new(fs::File::open(path)?)).unpack(unpacked.path())?;
        let root = fs::read_dir(unpacked.path())?
            .next()
            .ok_or("empty archive")??;
        Ok(Self {
            root: root.path(),
            _unpacked: Some(unpacked),
        })
    }

    fn name(&self) -> Result<String, Failure> {
        let metadata: Value = yaml_serde::from_slice(&fs::read(self.root.join("Chart.yaml"))?)?;
        Ok(metadata
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned())
    }

    /// Render the plain templates of the chart and of its bundled children.
    fn render(&self) -> Result<Vec<Document>, Failure> {
        let name = self.name()?;
        let mut documents = render(&self.root, &name)?;
        if let Ok(children) = fs::read_dir(self.root.join("charts")) {
            let mut children = children
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<Result<Vec<_>, _>>()?;
            children.sort();
            for child in children {
                let file = child.file_name().unwrap_or_default().to_string_lossy();
                documents.extend(render(&child, &format!("{name}/charts/{file}"))?);
            }
        }
        Ok(documents)
    }
}

/// Unquoted scalars with the value that Helm sends for them. The fixture does not compute it.
///
/// The last one is wrong, for a payload that differs from the render.
const HELM_VALUES: [(&str, &str); 6] = [
    ("defaultMode: 0755", "defaultMode: 493"),
    ("defaultMode: 0644", "defaultMode: 420"),
    ("cpu: 1.0", "cpu: 1"),
    ("cpu: 2.0", "cpu: 2"),
    ("immutable: yes", "immutable: true"),
    ("defaultMode: 0700", "defaultMode: 511"),
];

/// The object that Helm reads from one rendered document.
fn sent(text: &str) -> Result<Value, Failure> {
    let text = HELM_VALUES
        .iter()
        .fold(text.to_owned(), |text, (scalar, value)| {
            text.replace(scalar, value)
        });
    Ok(yaml_serde::from_str(&text)?)
}

/// Render one template directory. A random value differs between two renders.
fn render(chart: &Path, prefix: &str) -> Result<Vec<Document>, Failure> {
    static RENDERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let render = RENDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let Ok(templates) = fs::read_dir(chart.join("templates")) else {
        return Ok(Vec::new());
    };
    let mut files = templates
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?;
    files.sort();
    files
        .iter()
        .map(|file| {
            let text = fs::read_to_string(file)?
                .replace("{{ randAlphaNum 8 | quote }}", &format!("\"r{render}\""));
            let file = file.file_name().unwrap_or_default().to_string_lossy();
            Ok(Document {
                path: format!("{prefix}/templates/{file}"),
                body: sent(&text)?,
                text,
            })
        })
        .collect()
}

pub(super) fn template(chart: &Path) -> Result<String, Failure> {
    Ok(Opened::chart(chart)?
        .render()?
        .iter()
        .fold(String::new(), |mut text, document| {
            let _ = write!(
                text,
                "---\n# Source: {}\n{}\n",
                document.path, document.text
            );
            text
        }))
}

fn storage(namespace: &str) -> String {
    format!("/api/v1/namespaces/{namespace}/secrets")
}

fn history(client: &Client, release: &str, namespace: &str) -> Result<Vec<Value>, Failure> {
    let path = format!(
        "{}?labelSelector=name%3D{release}%2Cowner%3Dhelm",
        storage(namespace)
    );
    let mut list = client.confirmed("GET", &path, &Value::Null)?;
    let mut items = list
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
        .unwrap_or_default();
    items.sort_by_key(number);
    Ok(items)
}

fn number(secret: &Value) -> u64 {
    secret
        .pointer("/metadata/labels/version")
        .and_then(Value::as_str)
        .and_then(|version| version.parse().ok())
        .unwrap_or_default()
}

/// Set the state of a recorded revision in its labels and in its payload.
pub fn with_state(secret: &Value, state: &str) -> Result<Value, Failure> {
    let mut secret = with_record(secret, |record| {
        if let Some(record) = record.as_object_mut() {
            record.insert("info".to_owned(), json!({ "status": state }));
        }
    })?;
    if let Some(labels) = secret
        .pointer_mut("/metadata/labels")
        .and_then(Value::as_object_mut)
    {
        labels.insert("status".to_owned(), state.into());
    }
    Ok(secret)
}

/// Change the payload of a recorded revision.
pub fn with_record(secret: &Value, change: impl FnOnce(&mut Value)) -> Result<Value, Failure> {
    let mut secret = secret.clone();
    let packed = secret
        .pointer("/data/release")
        .and_then(Value::as_str)
        .ok_or("no release payload")?;
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(STANDARD.decode(STANDARD.decode(packed)?)?.as_slice())
        .read_to_end(&mut bytes)?;
    let mut record: Value = serde_json::from_slice(&bytes)?;
    change(&mut record);
    if let Some(data) = secret.get_mut("data").and_then(Value::as_object_mut) {
        data.insert("release".to_owned(), pack(&record)?.into());
    }
    Ok(secret)
}

fn pack(record: &Value) -> Result<String, Failure> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(record.to_string().as_bytes())?;
    Ok(STANDARD.encode(STANDARD.encode(encoder.finish()?)))
}

/// Revision Secret of one rendered chart, as Helm stores it.
fn revision(
    chart: &str,
    release: &str,
    namespace: &str,
    number: u64,
    labels: &str,
    documents: &[Document],
) -> Result<Value, Failure> {
    let manifest = documents
        .iter()
        .filter(|document| document.phases().is_none())
        .fold(String::new(), |mut text, document| {
            let _ = write!(
                text,
                "---\n# Source: {}\n{}\n",
                document.path, document.text
            );
            text
        });
    let hooks = documents
        .iter()
        .filter(|document| document.phases().is_some())
        .map(|document| json!({"path": document.path, "manifest": document.text}))
        .collect::<Vec<_>>();
    let record = json!({
        "name": release, "namespace": namespace, "version": number,
        "chart": {"metadata": {"name": chart}}, "manifest": manifest, "hooks": hooks,
        "info": {"status": "pending-install"},
    });
    let mut secret = json!({
        "apiVersion": "v1", "kind": "Secret", "type": "helm.sh/release.v1",
        "metadata": {
            "name": format!("sh.helm.release.v1.{release}.v{number}"),
            "labels": {
                "owner": "helm", "name": release, "status": "pending-install",
                "version": number.to_string(),
            },
        },
        "data": {"release": pack(&record)?},
    });
    if let Some(entries) = secret
        .pointer_mut("/metadata/labels")
        .and_then(Value::as_object_mut)
    {
        for (key, value) in labels.split(',').filter_map(|label| label.split_once('=')) {
            entries.insert(key.to_owned(), value.into());
        }
    }
    Ok(secret)
}

fn option<'a>(args: &[&'a str], name: &str) -> &'a str {
    args.iter()
        .skip_while(|arg| **arg != name)
        .nth(1)
        .copied()
        .unwrap_or_default()
}

fn hooks(
    client: &Client,
    documents: &[Document],
    phase: &str,
    namespace: &str,
) -> Result<(), Failure> {
    for hook in documents.iter().filter(|document| {
        document
            .phases()
            .is_some_and(|phases| phases.split(',').any(|named| named == phase))
    }) {
        let path = hook.object(namespace);
        let delete = || -> Result<(), Failure> {
            match client.send("DELETE", &path, &Value::Null)?.0 {
                200 | 404 => Ok(()),
                status => Err(format!("hook cleanup: {status}").into()),
            }
        };
        if hook.policy().contains("before-hook-creation") {
            delete()?;
        }
        let mut body = hook.body.clone();
        if let Some(metadata) = body.get_mut("metadata").and_then(Value::as_object_mut) {
            metadata.insert("namespace".to_owned(), namespace.into());
        }
        client.confirmed("POST", &hook.collection(namespace), &body)?;
        let state = client.confirmed("GET", &path, &Value::Null)?;
        let failed = state
            .pointer("/status/conditions/0/type")
            .is_some_and(|state| state == "Failed");
        let policy = if failed {
            "hook-failed"
        } else {
            "hook-succeeded"
        };
        if hook.policy().contains(policy) {
            delete()?;
        }
        if failed {
            return Err("hook failed".into());
        }
    }
    Ok(())
}

pub(super) fn upgrade(args: &[&str], kubeconfig: &Path) -> Result<(), Failure> {
    let ["upgrade", "--install", release, chart, ..] = args else {
        return Err("unsupported command".into());
    };
    let client = Client::open(kubeconfig)?;
    let namespace = option(args, "--namespace");
    let chart = Opened::chart(Path::new(chart))?;
    let documents = chart.render()?;
    let name = chart.name()?;
    let history = history(&client, release, namespace)?;
    let secret = revision(
        &name,
        release,
        namespace,
        history.last().map_or(0, number) + 1,
        option(args, "--labels"),
        &documents,
    )?;
    client.confirmed("POST", &storage(namespace), &secret)?;
    let path = format!(
        "{}/{}",
        storage(namespace),
        secret
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .unwrap_or_default()
    );
    // Helm compares with the deployed revision, also after a failed upgrade.
    let previous = history
        .iter()
        .rfind(|secret| {
            secret
                .pointer("/metadata/labels/status")
                .is_some_and(|state| state == "deployed")
        })
        .or(history.last());
    let result = install(&client, release, namespace, &documents, previous);
    let state = if result.is_ok() { "deployed" } else { "failed" };
    if result.is_ok()
        && let Some(last) = previous
    {
        let path = format!(
            "{}/sh.helm.release.v1.{release}.v{}",
            storage(namespace),
            number(last)
        );
        client.confirmed("PUT", &path, &with_state(last, "superseded")?)?;
    }
    client.confirmed("PUT", &path, &with_state(&secret, state)?)?;
    result
}

fn install(
    client: &Client,
    release: &str,
    namespace: &str,
    documents: &[Document],
    previous: Option<&Value>,
) -> Result<(), Failure> {
    let operation = if previous.is_some() {
        "upgrade"
    } else {
        "install"
    };
    hooks(client, documents, &format!("pre-{operation}"), namespace)?;
    let regular = documents
        .iter()
        .filter(|document| document.phases().is_none())
        .collect::<Vec<_>>();
    for document in &regular {
        let mut body = document.body.clone();
        for (group, key, value) in [
            ("labels", "app.kubernetes.io/managed-by", "Helm"),
            ("annotations", "meta.helm.sh/release-name", release),
            ("annotations", "meta.helm.sh/release-namespace", namespace),
        ] {
            if let Some(metadata) = body.get_mut("metadata").and_then(Value::as_object_mut)
                && let Some(entries) = metadata
                    .entry(group)
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
            {
                entries.insert(key.to_owned(), value.into());
            }
        }
        if let Some(metadata) = body.get_mut("metadata").and_then(Value::as_object_mut) {
            if document.collection(namespace).contains("/namespaces/") {
                metadata
                    .entry("namespace")
                    .or_insert_with(|| namespace.into());
            }
        }
        let path = document.object(namespace);
        if client.send("GET", &path, &Value::Null)?.0 == 404 {
            client.confirmed("POST", &document.collection(namespace), &body)?;
        } else {
            client.confirmed("PATCH", &path, &body)?;
        }
    }
    if let Some(previous) = previous {
        for document in recorded(previous)? {
            let path = document.object(namespace);
            if document.phases().is_none()
                && !regular.iter().any(|kept| kept.object(namespace) == path)
                && client.send("GET", &path, &Value::Null)?.0 == 200
            {
                client.confirmed("DELETE", &path, &Value::Null)?;
            }
        }
    }
    hooks(client, documents, &format!("post-{operation}"), namespace)
}

/// Objects and hooks that a revision recorded.
fn recorded(secret: &Value) -> Result<Vec<Document>, Failure> {
    let packed = secret
        .pointer("/data/release")
        .and_then(Value::as_str)
        .ok_or("no release payload")?;
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(STANDARD.decode(STANDARD.decode(packed)?)?.as_slice())
        .read_to_end(&mut bytes)?;
    let record: Value = serde_json::from_slice(&bytes)?;
    let mut texts = record
        .get("manifest")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .split("---\n")
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    texts.extend(
        record
            .get("hooks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|hook| hook.get("manifest")?.as_str())
            .map(str::to_owned),
    );
    texts
        .into_iter()
        .map(|text| {
            Ok(Document {
                path: String::new(),
                body: sent(&text)?,
                text,
            })
        })
        .collect()
}

pub(super) fn uninstall(args: &[&str], kubeconfig: &Path) -> Result<(), Failure> {
    let ["uninstall", release, ..] = args else {
        return Err("unsupported command".into());
    };
    let client = Client::open(kubeconfig)?;
    let namespace = option(args, "--namespace");
    let history = history(&client, release, namespace)?;
    let last = history.last().ok_or("release: not found")?;
    let secret = |entry: &Value| {
        format!(
            "{}/sh.helm.release.v1.{release}.v{}",
            storage(namespace),
            number(entry)
        )
    };
    client.confirmed("PUT", &secret(last), &with_state(last, "uninstalling")?)?;
    let documents = recorded(last)?;
    hooks(&client, &documents, "pre-delete", namespace)?;
    for document in documents.iter().filter(|entry| entry.phases().is_none()) {
        match client
            .send("DELETE", &document.object(namespace), &Value::Null)?
            .0
        {
            200 | 404 => {}
            status => return Err(format!("uninstall: {status}").into()),
        }
    }
    hooks(&client, &documents, "post-delete", namespace)?;
    client.confirmed("PUT", &secret(last), &with_state(last, "uninstalled")?)?;
    for entry in &history {
        client.confirmed("DELETE", &secret(entry), &Value::Null)?;
    }
    Ok(())
}
