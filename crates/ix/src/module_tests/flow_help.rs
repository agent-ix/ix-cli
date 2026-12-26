// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use super::*;

#[test]
#[trace("FR-173-AC-1", "FR-173-AC-3")]
fn flow_forwards_a_native_first_argument_starting_with_short_help() -> Result {
    let manifest = include_str!("../../../ix-flow-adapter/module/ix-module.toml")
        .replace("bin/ix-flow-adapter", "bin/run");
    let host = Host::new(&manifest, "agent-ix/flow")?;
    for arg in ["-h", "--help"] {
        let result = host.run(&["flow", arg]);
        assert_eq!(result.exit, ExitCode::SUCCESS, "{result:?}");
        assert!(
            result
                .stdout
                .contains("Run Agent IX workflows with the installed ix-flow")
        );
        assert_eq!(host.authority.launches.get(), 0);
    }
    let record = host.scratch("native-record");
    let args = [
        "flow".into(),
        "-hello".into(),
        record.clone().into_os_string(),
        "canary".into(),
    ];
    let result = host.run_native(&args, |_| {});
    assert_eq!(result.exit, ExitCode::SUCCESS, "{result:?}");
    assert!(result.stdout.is_empty(), "{result:?}");
    assert!(fs::read(record)?.starts_with(b"canary\0\n"));
    assert_eq!(host.authority.launches.get(), 1);
    Ok(())
}
