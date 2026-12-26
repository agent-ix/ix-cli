// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use super::*;

#[test]
#[trace("FR-173-AC-1", "FR-173-AC-3")]
fn flow_forwards_a_native_first_argument_starting_with_short_help() {
    let site = Site::installed();
    symlink(example("module-fixture"), site.program("ix-flow")).unwrap();
    for arg in ["-h", "--help"] {
        let output = site.run(&["flow", arg]);
        success(&output);
        assert!(text(&output.stdout).contains("Run Agent IX workflows with the installed ix-flow"));
    }
    let output = site.run(&["flow", "-hello", "native-record"]);
    success(&output);
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(site.path("work/native-record").is_file());
}
