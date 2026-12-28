// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The default data and build releases deploy their listed shared objects and no others.

use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::operator::{checkout, refusal};
use super::*;

type Objects = Vec<(&'static str, Value)>;

fn copy(namespace: &str) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": {"name": "postgres-secret", "namespace": namespace},
        "stringData": {
            "POSTGRES_USER": "postgres", "POSTGRES_PASSWORD": "synthetic", "POSTGRES_DB": "postgres",
        },
    })
}

fn volume(proxy: &str) -> Value {
    json!({
        "apiVersion": "v1", "kind": "PersistentVolume",
        "metadata": {"name": format!("{proxy}-storage-pv")},
        "spec": {
            "capacity": {"storage": "10Gi"}, "accessModes": ["ReadWriteOnce"],
            "persistentVolumeReclaimPolicy": "Retain", "storageClassName": "",
            "hostPath": {"path": format!("/mnt/{proxy}-storage"), "type": "DirectoryOrCreate"},
        },
    })
}

fn data() -> Objects {
    vec![("auth", copy("auth")), ("apps", copy("apps"))]
}

fn build() -> Objects {
    vec![("npm", volume("npm")), ("pypi", volume("pypi"))]
}

pub(super) fn installs_and_halts_the_shared_objects(helm: Option<&Path>) -> Test {
    let cases = [
        (
            "data",
            data(),
            [
                "/api/v1/namespaces/auth/secrets/postgres-secret",
                "/api/v1/namespaces/apps/secrets/postgres-secret",
            ],
        ),
        (
            "build",
            build(),
            [
                "/api/v1/persistentvolumes/npm-storage-pv",
                "/api/v1/persistentvolumes/pypi-storage-pv",
            ],
        ),
    ];
    for (service, objects, paths) in cases {
        let mut fixture = Fixture::new(helm)?;
        checkout(&fixture, service, "platform", &objects)?;
        let reports = fixture.apply(&[service])?;
        assert_eq!(outcomes(&reports), [Outcome::Converged], "{reports:?}");
        for path in paths {
            assert!(fixture.api.state().get(path).is_some(), "{path}");
        }
        assert_eq!(fixture.api.state().unguarded, [] as [String; 0]);
        fixture.api.take_writes();
        assert_eq!(outcomes(&fixture.apply(&[service])?), [Outcome::Unchanged]);
        assert_eq!(fixture.api.take_writes(), [] as [String; 0]);

        let report = fixture.halt(&[(service, "platform")], false)?;
        assert!(report.succeeded(), "{report:?}");
        let state = fixture.api.state();
        for path in paths {
            assert!(state.get(path).is_none(), "{path}");
        }
        assert_eq!(state.unguarded, [] as [String; 0]);
    }
    Ok(())
}

#[test]
#[trace("FR-217-AC-1")]
fn the_default_releases_install_and_halt_their_shared_objects() -> Test {
    installs_and_halts_the_shared_objects(None)
}

#[test]
#[trace("FR-217-AC-2")]
fn a_changed_shared_object_refuses_the_plan() -> Test {
    let hook = json!({"helm.sh/hook": "pre-install"});
    let changes = [
        (
            "data",
            "/type",
            json!("kubernetes.io/service-account-token"),
        ),
        ("data", "/stringData/OTHER", json!("added")),
        ("data", "/stringData/POSTGRES_USER", json!(1)),
        ("data", "/data", json!({"OTHER": "eA=="})),
        ("data", "/metadata/annotations", hook.clone()),
        ("build", "/metadata/annotations", hook),
        ("build", "/spec/hostPath/path", json!("/")),
        ("build", "/spec/hostPath/type", json!("Directory")),
        (
            "build",
            "/spec/persistentVolumeReclaimPolicy",
            json!("Delete"),
        ),
        ("build", "/spec/accessModes", json!(["ReadWriteMany"])),
        ("build", "/spec/storageClassName", json!("standard")),
        ("build", "/spec/capacity/other", json!("1")),
        ("build", "/spec/nfs", json!({"server": "host", "path": "/"})),
    ];
    for (service, pointer, value) in changes {
        let mut objects = if service == "data" { data() } else { build() };
        let (parent, field) = pointer.rsplit_once('/').ok_or("no field")?;
        let (_, object) = objects.first_mut().ok_or("no object")?;
        object.pointer_mut(parent).ok_or("no parent")?[field] = value;
        let cause = refusal(service, "platform", &objects)?;
        assert!(
            cause.contains("changes an object that it may share"),
            "{service}{pointer}: {cause}"
        );
    }
    Ok(())
}

#[test]
#[trace("FR-217-AC-3", "FR-112-AC-1")]
fn only_the_default_releases_hold_the_shared_objects() -> Test {
    let mut other_volume = build();
    other_volume.push(("extra", volume("other")));
    let mut other_namespace = data();
    other_namespace.push(("extra", copy("system")));
    for (service, namespace, objects) in [
        ("demo", "platform", data()),
        ("demo", "platform", build()),
        ("data", "other", data()),
        ("build", "other", build()),
        ("data", "platform", build()),
        ("build", "platform", data()),
        ("pypi-proxy", "platform", build()),
        ("build", "platform", other_volume),
        ("data", "platform", other_namespace),
    ] {
        let cause = refusal(service, namespace, &objects)?;
        assert!(
            cause.contains("outside the admitted"),
            "{service} in {namespace}: {cause}"
        );
    }

    for (service, objects) in [("data", data()), ("build", build())] {
        let mut fixture = Fixture::new(None)?;
        checkout(&fixture, service, "platform", &objects)?;
        let (root, api) = (fixture.root.path().to_owned(), fixture.api.clone());
        let result = fixture.session(|_, host, cluster| {
            let mut plan = planned_for(cluster, &root, &[service], |_| {})?;
            for release in &mut plan.releases {
                release.authority = Some(Box::new(()));
            }
            Helm::new(host).prepare_apply(&api, plan).map(drop)
        });
        let cause = result.err().ok_or("not refused")?.to_string();
        assert!(cause.contains("outside the admitted"), "{service}: {cause}");
        assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    }
    Ok(())
}
