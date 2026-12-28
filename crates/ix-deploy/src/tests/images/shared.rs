// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Only a registry chart of agent-ix may render objects outside its workload namespace.

use super::*;

/// Cause of the refusal of a render of one registry chart, or `None` when it is admitted.
fn refusal(
    organization: &str,
    anonymous_public: bool,
    (name, namespace): (&str, &str),
    text: &str,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let root = TempDir::new()?;
    let bytes = packaged(name, "1.0.0")?;
    let mut package = Package::new(root.path(), name, DeployableRole::Service, &bytes)?;
    package.chart.pin.organization = GhcrOrganization::try_new(organization)?;
    let mut image = package.image();
    image.anonymous_public = anonymous_public;
    let plan = plan_image(
        "fixture".to_owned(),
        vec![image],
        &ImageOptions {
            namespace: Some(Namespace::try_new(namespace)?),
            image_tag: None,
            settings: &BTreeMap::new(),
            auth_audience: None,
            excluded_children: &BTreeSet::new(),
            advertised_versions: &BTreeMap::new(),
        },
    )?;
    Ok(Helm::new(&Provider::rendering(text))
        .render(first(&plan)?, RenderMode::Install)
        .err()
        .map(|error| error.to_string()))
}

#[test]
#[trace("FR-217-AC-3", "FR-215-AC-4")]
fn only_an_agent_ix_registry_chart_holds_a_capability() -> Test {
    let copy = object(
        "data",
        "v1",
        "Secret",
        "postgres-secret",
        "  namespace: auth\ntype: Opaque\nstringData: {POSTGRES_USER: a, POSTGRES_PASSWORD: b, POSTGRES_DB: c}\n",
    );
    let volume = object(
        "build",
        "v1",
        "PersistentVolume",
        "npm-storage-pv",
        "spec:\n  capacity: {storage: 10Gi}\n  accessModes: [ReadWriteOnce]\n  persistentVolumeReclaimPolicy: Retain\n  storageClassName: \"\"\n  hostPath: {path: /mnt/npm-storage, type: DirectoryOrCreate}\n",
    );
    let account = object(
        "auth",
        "v1",
        "ServiceAccount",
        "ix-cli-admin",
        "  namespace: system\n",
    );
    // One object of the operator profile gets past the scope check and is then a partial profile.
    for (release, text, admitted) in [
        (("data", "platform"), copy, None),
        (("build", "platform"), volume, None),
        (("auth", "auth"), account, Some("only a part")),
    ] {
        let own = refusal("agent-ix", false, release, &text)?;
        match admitted {
            None => assert_eq!(own, None, "{release:?}"),
            Some(cause) => assert!(own.is_some_and(|own| own.contains(cause)), "{release:?}"),
        }
        for (organization, anonymous) in [
            ("other-org", false),
            ("other-org", true),
            ("agent-ix", true),
        ] {
            let cause = refusal(organization, anonymous, release, &text)?.ok_or("not refused")?;
            assert!(
                cause.contains("outside the admitted"),
                "{organization} {anonymous} {release:?}: {cause}"
            );
        }
    }
    Ok(())
}
