// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Requests that the Helm endpoint admits, narrows or refuses.

use std::fs;
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::Test;
use crate::gate::{self, Admission, Operation, Verdict, decode};
use crate::render::Binding;
use crate::synthetic::{Api, Client};
use crate::*;

const JOBS: &str = "/apis/batch/v1/namespaces/apps/jobs";
const MAPS: &str = "/api/v1/namespaces/apps/configmaps";
const RBAC: &str = "/apis/rbac.authorization.k8s.io/v1";

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

/// Run client requests against an endpoint that uninstalls one map and one hook.
fn endpoint<T>(api: &Api, work: impl FnOnce(&Path) -> Outcome<T>) -> Outcome<(T, Verdict)> {
    let release = ReleaseKey::new(
        ReleaseName::try_new("demo")?,
        ix_discovery::Namespace::try_new("apps")?,
    );
    let binding = Binding {
        release: release.clone(),
        workload: None,
        bundled: false,
        operator: false,
    };
    let mut scope = RenderScope::new(binding, RenderMode::Uninstall);
    scope.collect(
        b"---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: settings\n---\napiVersion: batch/v1\nkind: Job\nmetadata:\n  name: last\n  annotations:\n    helm.sh/hook: pre-delete\n",
    )?;
    let (result, verdict) = gate::run(
        api,
        Admission {
            release: &release,
            scope: &scope,
            previous: None,
            effects: EffectSet::default(),
            contents: std::collections::BTreeMap::new(),
            revisions: Vec::new(),
            operation: Operation::Uninstall,
        },
        "kind-example",
        work,
    )?;
    Ok((result?, verdict))
}

fn map(name: &str) -> Value {
    json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": name, "namespace": "apps"}})
}

#[test]
#[trace("FR-160-AC-1", "FR-160-AC-7")]
fn requests_outside_the_admission_never_reach_the_api() -> Test {
    let api = Api::new();
    let ((address, directory), verdict) = endpoint(&api, |config| {
        let directory: PathBuf = config.parent().ok_or("no directory")?.to_owned();
        assert_eq!(fs::metadata(config)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(&directory)?.permissions().mode() & 0o777,
            0o700
        );
        let parsed: Value = serde_json::from_slice(&fs::read(config)?)?;
        assert_eq!(parsed.pointer("/users/0/user"), Some(&json!({})));
        let client = Client::open(config)?;
        for path in [
            "/api/v1/namespaces/apps/configmaps/other",
            "/api/v1/namespaces/other/configmaps/settings",
            "/api/v1/namespaces/apps/secrets",
            "/api/v1/namespaces/apps/secrets/demo",
            "/api/v1/secrets",
            "/api/v1/namespaces/apps/configmaps/settings/status",
            "/openapi/../api/v1/secrets",
            "/api/v1/namespaces/apps/secrets?labelSelector=owner%3Dhelm",
            "/api/v1/namespaces/apps/configmaps?fieldSelector=metadata.name%3Dother",
        ] {
            assert_eq!(client.send("GET", path, &Value::Null)?.0, 403, "{path}");
        }
        for (plural, kind) in [
            ("clusterroles", "ClusterRole"),
            ("clusterrolebindings", "ClusterRoleBinding"),
        ] {
            let collection = format!("{RBAC}/{plural}");
            let object = format!("{collection}/other");
            let body = json!({
                "apiVersion": "rbac.authorization.k8s.io/v1", "kind": kind,
                "metadata": {"name": "other"},
            });
            for (method, path, body) in [
                ("GET", &collection, &Value::Null),
                ("GET", &object, &Value::Null),
                ("POST", &collection, &body),
                ("DELETE", &object, &Value::Null),
            ] {
                assert_eq!(client.send(method, path, body)?.0, 403, "{method} {path}");
            }
        }
        let settings = format!("{MAPS}/settings");
        let other = format!("{MAPS}/other");
        for (method, path, body) in [
            ("POST", MAPS, map("other")),
            ("PATCH", &settings, map("settings")),
            ("PUT", &settings, map("settings")),
            ("DELETE", &other, Value::Null),
            ("DELETE", MAPS, Value::Null),
            (
                "POST",
                "/api/v1/namespaces",
                json!({"metadata": {"name": "x"}}),
            ),
        ] {
            assert_eq!(client.send(method, path, &body)?.0, 403, "{method} {path}");
        }
        let token = client.base();
        for (request, expected) in [
            ("GET /version HTTP/1.1\r\n\r\n".to_owned(), 401),
            (format!("GET {token}x/version HTTP/1.1\r\n\r\n"), 401),
            (format!("HEAD {token}/version HTTP/1.1\r\n\r\n"), 400),
            (format!("GET {token}/version HTTP/1.0\r\n\r\n"), 400),
            (
                format!("POST {token}/version HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"),
                400,
            ),
        ] {
            assert_eq!(client.raw(&request)?.0, expected, "{request}");
        }
        Ok((client.address().to_owned(), directory))
    })?;
    assert_eq!(api.take_requests(), [] as [String; 0]);
    assert!(verdict.refused && !verdict.wrote);
    // The endpoint and its private directory ended with the command.
    assert!(TcpStream::connect(address).is_err());
    assert!(!directory.exists());
    Ok(())
}

#[test]
#[trace("FR-160-AC-8")]
fn an_unselected_read_returns_only_release_objects() -> Test {
    let api = Api::new();
    for name in ["last", "foreign"] {
        api.state().insert(
            &format!("{JOBS}/{name}"),
            json!({"apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": name}}),
        );
    }
    endpoint(&api, |config| {
        let client = Client::open(config)?;
        let (status, list) = client.send("GET", JOBS, &Value::Null)?;
        assert_eq!(status, 200);
        assert_eq!(list.pointer("/items/0/metadata/name"), Some(&json!("last")));
        assert_eq!(list.pointer("/items/1"), None);
        let events = client.text(&format!(
            "{JOBS}?watch=true&sendInitialEvents=true&allowWatchBookmarks=true"
        ))?;
        assert!(events.contains("\"last\"") && events.contains("BOOKMARK"));
        assert!(!events.contains("foreign"));
        // The release has no object of this kind, or none in this namespace.
        for path in [
            "/apis/apps/v1/namespaces/apps/deployments",
            "/apis/batch/v1/namespaces/other/jobs",
        ] {
            assert_eq!(client.send("GET", path, &Value::Null)?.0, 403, "{path}");
        }
        Ok(())
    })?;
    Ok(())
}

/// Length-delimited protobuf field.
fn field(number: u8, bytes: &[u8]) -> Outcome<Vec<u8>> {
    let length = u16::try_from(bytes.len())?;
    let low = u8::try_from(length & 0x7f)?;
    let mut field = vec![number << 3 | 2];
    if length > 0x7f {
        field.extend([low | 0x80, u8::try_from(length >> 7)?]);
    } else {
        field.push(low);
    }
    field.extend(bytes);
    Ok(field)
}

fn message(kind: &str, content: &[u8]) -> Outcome<Vec<u8>> {
    let kind = [field(1, b"v1")?, field(2, kind.as_bytes())?].concat();
    Ok([b"k8s\0".to_vec(), field(1, &kind)?, field(2, content)?].concat())
}

#[test]
#[trace("FR-160-AC-9")]
fn protobuf_messages_decode_exactly_or_not_at_all() -> Test {
    let label = [field(1, b"owner")?, field(2, b"helm")?].concat();
    let metadata = [field(1, b"sh.helm")?, field(2, b"")?, field(11, &label)?].concat();
    let long = "v".repeat(300);
    let data = [field(1, b"release")?, field(2, long.as_bytes())?].concat();
    let secret = [field(1, &metadata)?, field(2, &data)?, field(3, b"kind")?].concat();
    let whole = message("Secret", &secret)?;
    let decoded = decode(&whole).ok_or("not decoded")?;
    assert_eq!(
        decoded,
        json!({
            "apiVersion": "v1", "kind": "Secret", "type": "kind",
            "metadata": {"name": "sh.helm", "labels": {"owner": "helm"}},
            "data": {"release": STANDARD.encode(long)},
        })
    );
    for end in 0..whole.len() {
        let part = whole.get(..end).unwrap_or_default();
        assert_ne!(decode(part).as_ref(), Some(&decoded), "{end}");
    }
    let unknown = [secret.clone(), field(4, b"x")?].concat();
    let finalizer = field(1, &[metadata, field(14, b"x")?].concat())?;
    for refused in [
        message("Secret", &unknown)?,
        message("Secret", &finalizer)?,
        message("Pod", &secret)?,
        message("DeleteOptions", &field(5, b"All")?)?,
        secret,
    ] {
        assert!(decode(&refused).is_none());
    }
    assert_eq!(
        decode(&message("DeleteOptions", &field(4, b"Foreground")?)?),
        Some(json!({"propagationPolicy": "Foreground"}))
    );
    Ok(())
}

#[test]
#[trace("FR-066-AC-8")]
fn a_render_names_its_images_unless_a_pod_reads_the_registry_on_every_start() -> Test {
    let images = |containers: &str| -> Outcome<_> {
        let release = ReleaseKey::new(
            ReleaseName::try_new("demo")?,
            ix_discovery::Namespace::try_new("apps")?,
        );
        let mut scope = RenderScope::new(
            Binding {
                release,
                workload: None,
                bundled: false,
                operator: false,
            },
            RenderMode::Install,
        );
        let manifest = json!({
            "apiVersion": "batch/v1", "kind": "CronJob", "metadata": {"name": "nightly"},
            "spec": {"jobTemplate": {"spec": {"template": {"spec":
                serde_json::from_str::<Value>(containers)?}}}},
        });
        scope.collect(manifest.to_string().as_bytes())?;
        Ok(scope.cached_images())
    };
    let named = images(
        r#"{"containers": [{"image": "ghcr.io:443/a/api:1"}],
            "initContainers": [{"image": "b:latest", "imagePullPolicy": "IfNotPresent"},
                {"image": "c@sha256:0a"}, {"image": "d:1@sha256:0a"}]}"#,
    )??;
    assert_eq!(
        named.iter().map(String::as_str).collect::<Vec<_>>(),
        [
            "b:latest",
            "c@sha256:0a",
            "d:1@sha256:0a",
            "ghcr.io:443/a/api:1"
        ]
    );
    for pulled in [
        r#"{"image": "api:1", "imagePullPolicy": "Always"}"#,
        r#"{"image": "ghcr.io:443/a/api"}"#,
        r#"{"image": "api:latest"}"#,
        r#"{"image": "ghcr.io:443/a/api:latest@sha256:0a"}"#,
    ] {
        let refused = images(&format!(r#"{{"containers": [{pulled}]}}"#))?
            .err()
            .ok_or("an image that is always pulled was accepted")?;
        assert_eq!(refused.code(), crate::DeployErrorCode::Unavailable);
        assert!(refused.to_string().contains("api"), "{refused}");
    }
    Ok(())
}
