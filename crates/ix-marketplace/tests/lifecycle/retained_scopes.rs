// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::fs;
use std::path::{Path, PathBuf};

use ix_marketplace::InstallScope;
use ix_marketplace::lifecycle::{
    ArtifactAccess, ArtifactLimits, CanonicalAdmission, Installer, LifecycleCode, ReceiptAction,
    ReceiptId, Uninterrupted, rollback_guard,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};

use super::super::fixture::{Fixture, files, receipt_action};
use super::{MANIFEST, TOOL, admission, installer};

#[test]
#[trace("FR-060-AC-8", "FR-062-AC-6", "FR-063-AC-6")]
fn retained_dependencies_keep_shared_content_until_both_scopes_release_it() {
    let site = Fixture::new();
    let adapter = admission(&[]);
    let catalog = site.project("project");
    let project = Installer::new(
        catalog.scope.clone(),
        &catalog,
        &site.trust,
        Some(&adapter),
        &site.reservations,
        ArtifactLimits::default(),
    )
    .unwrap();
    let dependency = site.link_dir("dependency");
    fs::write(dependency.join(MANIFEST), TOOL).unwrap();
    let member = install_link(&project, &adapter, &catalog.scope, &dependency, false);
    let shared_payload = site.installed_manifest().with_file_name("payload.txt");
    let payload = fs::read(&shared_payload).unwrap();

    let dependant = site.link_dir("dependant");
    let manifest = TOOL
        .replace("fixture/tool", "fixture/dependant")
        .replace("root = \"tool\"", "root = \"dependant\"");
    fs::write(dependant.join(MANIFEST), manifest).unwrap();
    let parent = install_link(&project, &adapter, &catalog.scope, &dependant, false);
    let generation = current_generation(&site.scope_directory());
    let mut record: Value = serde_json::from_slice(&fs::read(&generation).unwrap()).unwrap();
    // Compose an original-v1 retained closure from the two real linked receipts.
    let receipts = record["receipts"].as_array_mut().unwrap();
    let child = &receipts
        .iter()
        .find(|receipt| receipt["id"] == json!(member))
        .unwrap();
    let child_node = child["lock"]["artifacts"][0].clone();
    let owner = receipts
        .iter_mut()
        .find(|receipt| receipt["id"] == json!(parent))
        .unwrap();
    owner["dependencies"] = json!([["fixture/tool", member]]);
    let nodes = owner["lock"]["artifacts"].as_array_mut().unwrap();
    nodes[0]["dependencies"] = json!(["fixture/tool"]);
    nodes.push(child_node);
    let valid = serde_json::to_vec(&record).unwrap();
    fs::write(&generation, &valid).unwrap();

    let user = installer(&site, &adapter);
    let user_member = install_link(&user, &adapter, &site.catalog.scope, &dependency, true);
    assert_ne!(user_member, member);
    drop(rollback_guard(&site.root).unwrap());
    let before = files(&site.root);
    assert_eq!(
        receipt_action(&project, ReceiptAction::Uninstall, &[member])
            .unwrap_err()
            .code(),
        LifecycleCode::DependencyInUse
    );
    assert_eq!(files(&site.root), before);

    let user_removal = user
        .receipt_plan(ReceiptAction::Uninstall, &[user_member])
        .unwrap();
    let approval = user_removal.authorize(|_| true).unwrap();
    let owner = record["receipts"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|receipt| receipt["id"] == json!(parent))
        .unwrap();
    owner["dependencies"] = json!([["fixture/tool", user_member]]);
    fs::write(&generation, serde_json::to_vec(&record).unwrap()).unwrap();
    let damaged = files(&site.root);
    assert_eq!(
        user.uninstall(&user_removal, &approval, &Uninterrupted)
            .unwrap_err()
            .code(),
        LifecycleCode::StateInvalid
    );
    assert_eq!(
        user.reclaim().unwrap_err().code(),
        LifecycleCode::StateInvalid
    );
    assert_eq!(files(&site.root), damaged);

    fs::write(&generation, valid).unwrap();
    let project_before = project.scope_plan().unwrap().generation();
    user.uninstall(&user_removal, &approval, &Uninterrupted)
        .unwrap();
    user.reclaim().unwrap();
    assert!(user.list().unwrap().is_empty());
    assert_eq!(project.scope_plan().unwrap().generation(), project_before);
    assert_eq!(fs::read(&shared_payload).unwrap(), payload);

    receipt_action(&project, ReceiptAction::Uninstall, &[parent, member]).unwrap();
    user.reclaim().unwrap();
    assert!(project.list().unwrap().is_empty());
    assert!(!shared_payload.exists());
}

fn current_generation(scope: &Path) -> PathBuf {
    let current: Value =
        serde_json::from_slice(&fs::read(scope.join("current.json")).unwrap()).unwrap();
    scope
        .join("generations")
        .join(format!("{}.json", current["id"]))
}

fn install_link(
    installer: &Installer<'_, CanonicalAdmission>,
    adapter: &CanonicalAdmission,
    scope: &InstallScope,
    directory: &Path,
    activate: bool,
) -> ReceiptId {
    let candidate = installer.capture_link(directory, &Uninterrupted).unwrap();
    let lock = adapter.link_lock(scope, &candidate, None).unwrap();
    let plan = installer.plan(lock, activate, Some(&candidate)).unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    let publication = installer
        .install(
            &plan,
            &approval,
            Some(candidate),
            ArtifactAccess::Offline,
            &Uninterrupted,
        )
        .unwrap();
    *publication.receipts.first().unwrap()
}
