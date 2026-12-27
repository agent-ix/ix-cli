// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use crate::modules::{ModuleInvocation, ModuleSelection, select};

use super::*;

const MANIFEST: &str = r#"
manifest_version = 1
id = "agent-ix/flow"
version = "0.1.0"
[compatibility]
host = ">=0.1.0"
[[commands]]
root = "fixture-flow"
[[commands.routes]]
path = []
help = "Run Agent IX workflows"
executable = { entrypoint = "bin/ix-flow", mode = "passthrough" }
"#;

#[test]
#[trace("FR-173-AC-1", "FR-173-AC-3")]
fn flow_forwards_a_native_first_argument_starting_with_short_help() -> Result {
    let root = tempfile::tempdir_in(workspace()?)?;
    fs::write(root.path().join(MANIFEST_FILE), MANIFEST)?;
    fs::create_dir(root.path().join("bin"))?;
    // Selection cannot launch the entrypoint. This file only satisfies artifact admission.
    fs::hard_link(std::env::current_exe()?, root.path().join("bin/ix-flow"))?;
    let host = Host::with_artifact(Artifact { root }, "agent-ix/flow")?;
    let registry = host.modules();
    let command = registry
        .command("fixture-flow")?
        .ok_or_else(|| io::Error::other("Flow route absent"))?;
    for argument in ["-h", "--help"] {
        let result = select(command, &[std::ffi::OsStr::new(argument)])?;
        assert!(matches!(result, ModuleSelection::Help(_)));
    }
    for native in ["-hello", "--help=workflow", "--", ""] {
        let args = [native, "--help"].map(std::ffi::OsStr::new);
        let result = select(command, &args)?;
        assert!(matches!(
            result,
            ModuleSelection::Run(ModuleInvocation::Passthrough { args: native, .. })
                if native == args
        ));
    }
    Ok(())
}
