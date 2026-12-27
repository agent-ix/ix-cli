// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::fs;
use std::path::{Path, PathBuf};

use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, AuthorityStore, CanonicalAdmission, Installer, Publication,
    ReceiptId, Uninterrupted,
};
use serde_json::{Value, json};

use super::super::{canonical, fixture::Fixture};

pub(super) fn installer<'a>(
    fixture: &'a Fixture,
    adapter: &'a CanonicalAdmission,
    authority: &'a AuthorityStore,
) -> Installer<'a, CanonicalAdmission> {
    Installer::new(
        fixture.catalog.scope.clone(),
        &fixture.catalog,
        authority,
        Some(adapter),
        &fixture.reservations,
        ArtifactLimits::default(),
    )
    .unwrap()
}

pub(super) fn directory(fixture: &Fixture, name: &str, module: &str, version: &str) -> PathBuf {
    let directory = fixture.link_dir(name);
    let manifest = canonical::TOOL
        .replace("fixture/tool", &format!("fixture/{module}"))
        .replace("root = \"tool\"", &format!("root = \"{module}\""))
        .replace("version = \"1.0.0\"", &format!("version = \"{version}\""));
    fs::write(directory.join("ix-module.toml"), manifest).unwrap();
    directory
}

pub(super) fn install(
    fixture: &Fixture,
    adapter: &CanonicalAdmission,
    authority: &AuthorityStore,
    directory: &Path,
    activate: bool,
) -> Publication {
    let writer = installer(fixture, adapter, authority);
    let candidate = writer.capture_link(directory, &Uninterrupted).unwrap();
    let lock = adapter
        .link_lock(&fixture.catalog.scope, &candidate, None)
        .unwrap();
    let plan = writer.plan(lock, activate, Some(&candidate)).unwrap();
    authority
        .trust(&plan.requests().collect::<Vec<_>>())
        .unwrap();
    writer
        .install(
            &plan,
            &plan.authorize(|_| true).unwrap(),
            Some(candidate),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap()
}

/// Compose a reader fixture from genuine original-v1 linked receipts. Attach
/// edges in dependency order so a parent's retained lock includes its closure.
pub(crate) fn pin_dependencies(fixture: &Fixture, edges: &[(ReceiptId, ReceiptId)]) {
    let (owner, _) = edges.first().unwrap();
    let owner_id = owner.to_string();
    let (scope_key, _) = owner_id.split_once('-').unwrap();
    let scope = fixture
        .root
        .join("module-lifecycle/v1/scopes")
        .join(scope_key);
    let current: Value =
        serde_json::from_slice(&fs::read(scope.join("current.json")).unwrap()).unwrap();
    let file = scope
        .join("generations")
        .join(format!("{}.json", current["id"]));
    let mut snapshot: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    for (owner, member) in edges {
        let receipts = snapshot["receipts"].as_array_mut().unwrap();
        let dependency = receipts
            .iter()
            .find(|entry| entry["id"] == json!(member))
            .unwrap();
        let module = dependency["artifact"]["module"].clone();
        let trust = dependency["verification"].clone();
        let descendants = dependency["lock"]["artifacts"].as_array().unwrap().clone();
        let dependant = receipts
            .iter_mut()
            .find(|entry| entry["id"] == json!(owner))
            .unwrap();
        let artifact = dependant["artifact"].clone();
        let nodes = dependant["lock"]["artifacts"].as_array_mut().unwrap();
        let node = nodes.first_mut().unwrap();
        assert_eq!(node["artifact"], artifact);
        node["dependencies"] = json!([module]);
        nodes.extend(descendants);
        dependant["dependencies"] = json!([[module, member]]);
        for activation in snapshot["active"].as_array_mut().unwrap() {
            if activation["receipt"] == json!(owner) {
                // The member predates the owner and has no dependencies.
                let entries = activation["trust"].as_array_mut().unwrap();
                assert_eq!(entries.len(), 1);
                entries.insert(0, json!([member, trust]));
            }
        }
    }
    fs::write(file, serde_json::to_vec(&snapshot).unwrap()).unwrap();
}
