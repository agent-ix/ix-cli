// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Windows deployment safety behavior.

use std::cell::Cell;

use ix_trace_rs::trace;

use crate::gate::{self, Admission, Operation};
use crate::render::Binding;
use crate::synthetic::Api;
use crate::*;

#[test]
#[trace("FR-160-AC-10")]
fn guarded_helm_refuses_before_writing_private_configuration()
-> Result<(), Box<dyn std::error::Error>> {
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
    scope.collect(b"---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: settings\n")?;
    let api = Api::new();
    let invoked = Cell::new(false);

    let error = gate::run(
        &api,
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
        |_| invoked.set(true),
    )
    .expect_err("Windows cannot guarantee owner-only temporary kubeconfig access");

    assert_eq!(error.code(), DeployErrorCode::Unavailable);
    assert!(!invoked.get(), "the Helm command must not start");
    assert!(api.take_requests().is_empty());
    Ok(())
}
