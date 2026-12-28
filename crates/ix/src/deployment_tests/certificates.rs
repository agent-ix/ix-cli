// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Automatic certificate effects follow the held up guard and its complete preflight.

use super::*;

fn certificate_reads(fixture: &Fixture) -> Vec<String> {
    locked(&fixture.host.calls)
        .iter()
        .filter(|call| call.contains("get certificate"))
        .cloned()
        .collect()
}

#[test]
#[trace("FR-109-AC-1", "FR-120-AC-3")]
fn a_guard_refusal_starts_no_automatic_certificate_refresh() -> Test {
    let fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fixture.connect(|_, cluster| {
        let bound = cluster.deployment_context()?;
        let _guard = cluster.guard_deployment(&bound)?;
        let result = fixture.up(&["first"]);
        assert!(matches!(result, Ok((Err(_), _, _))));
        Ok(())
    })?;
    assert_eq!(certificate_reads(&fixture), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-113-AC-1", "FR-120-AC-3")]
fn missing_required_credentials_start_no_automatic_certificate_refresh() -> Test {
    let fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    fs::write(
        fixture.root.path().join("dev/first/ix-local.secrets.yaml"),
        "secrets:\n  - name: first\n    keys:\n      - secretKey: password\n        env: FIRST_PASSWORD\n",
    )?;
    let result = fixture.up(&["first"])?;
    assert!(result.0.is_err());
    assert_eq!(certificate_reads(&fixture), [] as [String; 0]);
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-109-AC-1", "FR-120-AC-3")]
fn a_successfully_admitted_up_refreshes_through_the_held_context() -> Test {
    let fixture = Fixture::new()?;
    fixture.checkout("first", &[CONFIG])?;
    let (exit, _, stderr) = fixture.up(&["first"])?;
    assert_eq!(exit?, ExitCode::SUCCESS, "{stderr}");
    let reads = certificate_reads(&fixture);
    assert!(!reads.is_empty(), "the guarded refresh was not reached");
    assert!(
        reads
            .iter()
            .all(|call| call.starts_with("Kubectl --context kind-example get certificate")),
        "unexpected refresh reads: {reads:?}"
    );
    Ok(())
}
