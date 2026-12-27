// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! An anonymous public OCI selection cannot authorize deployment credentials.

use super::*;

#[test]
#[trace("FR-113-AC-1")]
fn anonymous_public_chart_contract_is_refused_before_credential_preflight() -> Test {
    let root = TempDir::new()?;
    let bytes = archive(&[
        (
            "demo/Chart.yaml",
            b"apiVersion: v2\nname: demo\nversion: 1.0.0\n",
        ),
        (
            "demo/ix-local.secrets.yaml",
            b"secrets:\n  - name: demo\n    keys:\n      - secretKey: password\n        env: DEMO_PASSWORD\n",
        ),
    ])?;
    let package = Package::new(root.path(), "demo", DeployableRole::Service, &bytes)?;
    let mut image = package.image();
    image.anonymous_public = true;
    let plan = plan_image(
        "fixture".to_owned(),
        vec![image],
        &ImageOptions {
            namespace: None,
            image_tag: None,
            settings: &BTreeMap::new(),
            auth_audience: None,
            excluded_children: &BTreeSet::new(),
            advertised_versions: &BTreeMap::new(),
        },
    )?;
    let release = first(&plan)?;
    let key = release.key().clone();
    let scope = Helm::new(&Provider::rendering(deployment("demo", "demo")))
        .render(release, RenderMode::Install)?;

    let error = plan
        .bind_renders(BTreeMap::from([(key, scope)]))
        .err()
        .ok_or_else(|| io::Error::other("anonymous public credentials were admitted"))?;
    assert_eq!(error.code(), DeployErrorCode::Unavailable);
    Ok(())
}

#[test]
#[trace("FR-113-AC-1")]
fn anonymous_public_chart_cannot_use_a_cross_namespace_secret() -> Test {
    let root = TempDir::new()?;
    let bytes = packaged("demo", "1.0.0")?;
    let package = Package::new(root.path(), "demo", DeployableRole::Service, &bytes)?;
    let mut image = package.image();
    image.anonymous_public = true;
    let plan = plan_image(
        "fixture".to_owned(),
        vec![image],
        &ImageOptions {
            namespace: None,
            image_tag: None,
            settings: &BTreeMap::new(),
            auth_audience: None,
            excluded_children: &BTreeSet::new(),
            advertised_versions: &BTreeMap::new(),
        },
    )?;
    let release = first(&plan)?;
    let key = release.key().clone();
    let rendered = object(
        "demo",
        "apps/v1",
        "Deployment",
        "demo",
        "spec:\n  template:\n    spec:\n      containers:\n        - name: app\n          image: demo:1\n          env: [{name: TOKEN, valueFrom: {secretKeyRef: {namespace: other, name: login, key: token}}}]\n",
    );
    let scope = Helm::new(&Provider::rendering(rendered)).render(release, RenderMode::Install)?;

    let error = plan
        .bind_renders(BTreeMap::from([(key, scope)]))
        .err()
        .ok_or_else(|| io::Error::other("cross-namespace credential was admitted"))?;
    assert_eq!(error.code(), DeployErrorCode::Unavailable);
    Ok(())
}
