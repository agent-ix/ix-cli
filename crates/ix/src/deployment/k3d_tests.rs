// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use ix_trace_rs::trace;

use super::{ContributionKey, ContributionKind, OsStr, Selected, admit_k3d_selection, k3d_target};

#[test]
#[trace("FR-19490-AC-3")]
fn k3d_routes_require_explicit_exclusive_selection() -> Result<(), Box<dyn std::error::Error>> {
    let k3d = Some(OsStr::new("test-lab"));
    let kind = Some(OsStr::new("platform"));
    assert!(k3d_target(&["up"], None, kind)?.is_none());
    let mut selected_target = None;
    for route in [&["up"][..], &["release", "remove"]] {
        let target = k3d_target(route, k3d, None)?.ok_or("missing target")?;
        assert_eq!(target.name(), "test-lab");
        assert!(target.is_k3d());
        if let Some(previous) = &selected_target {
            assert_eq!(
                previous, &target,
                "up and exact removal must bind identically"
            );
        } else {
            selected_target = Some(target.clone());
        }
        assert!(k3d_target(route, k3d, kind).is_err());
        assert!(k3d_target(route, Some(OsStr::new("")), None).is_err());
    }
    for route in [
        &["halt"][..],
        &["init"],
        &["cluster", "down"],
        &["cluster", "start"],
    ] {
        assert!(k3d_target(route, k3d, None).is_err());
    }
    Ok(())
}

#[test]
#[trace("FR-19490-AC-3")]
fn k3d_requires_an_installed_module_selection_without_exposure() {
    let mut selected = Selected::releases(Vec::new());
    assert!(admit_k3d_selection(&selected).is_err());
    selected.module =
        ContributionKey::qualified(ContributionKind::Profile, "agent-ix/aidlc:review");
    assert!(admit_k3d_selection(&selected).is_ok());
    selected.expose = true;
    assert!(admit_k3d_selection(&selected).is_err());
    selected.expose = false;
    selected.from_source = true;
    assert!(admit_k3d_selection(&selected).is_err());
}
