// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Repeated power, readiness deadlines and recovery after an unconfirmed delete.

use super::*;

struct CountingHook(usize);

impl TunnelHook for CountingHook {
    fn reconcile(&mut self, _identity: &ClusterIdentity, _context: &Context) -> Result<(), Error> {
        self.0 += 1;
        Ok(())
    }
}

#[test]
#[trace("FR-068-AC-1")]
fn repeated_power_reports_every_member_and_leaves_neighbors_alone()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    fixture.add_worker();
    let members = fixture.state.borrow().ids.clone();
    let cluster = fixture.cluster(tmp.path())?;
    for (desired, outcome) in [
        (Power::Stop, MemberOutcome::Stopped),
        (Power::Stop, MemberOutcome::Stopped),
        (Power::Start, MemberOutcome::Running),
        (Power::Start, MemberOutcome::Running),
    ] {
        let report = cluster.power(desired, None)?;
        assert_eq!(
            report
                .nodes
                .iter()
                .map(|node| (node.node.as_str(), node.outcome))
                .collect::<Vec<_>>(),
            [
                (CONTROL, outcome),
                (WORKER, outcome),
                (LAST_WORKER, outcome)
            ]
        );
    }
    assert_eq!(
        fixture.writes(),
        [
            format!("stop {CONTROL}"),
            format!("stop {WORKER}"),
            format!("stop {LAST_WORKER}"),
            format!("start {CONTROL}"),
            format!("start {WORKER}"),
            format!("start {LAST_WORKER}"),
        ]
    );
    let state = fixture.state.borrow();
    assert_eq!(state.ids, members);
    assert!(!state.calls.iter().any(|call| call.contains("neighbor")));
    Ok(())
}

#[test]
#[trace("FR-068-AC-2")]
fn absent_or_undiscovered_targets_fail_distinctly_without_power_changes()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    for (present, expected) in [(false, ErrorCode::Absent), (true, ErrorCode::Provider)] {
        let fixture = Fixture::new();
        fixture.state.borrow_mut().present = present;
        fixture.state.borrow_mut().fail_list = present;
        let cluster = fixture.cluster(tmp.path())?;
        for desired in [Power::Stop, Power::Start] {
            let failure = cluster
                .power(desired, None)
                .err()
                .ok_or_else(|| unavailable("an unobserved target must refuse power"))?;
            assert_eq!(failure.code(), expected);
        }
        assert_eq!(fixture.writes(), [] as [String; 0]);
    }
    Ok(())
}

#[test]
#[trace("FR-068-AC-4", "FR-068-AC-5")]
fn readiness_deadline_follows_the_target_and_never_calls_the_tunnel()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    for (endpoint_down, slow_connect, requests) in
        [(true, false, 0), (false, false, 30), (false, true, 29)]
    {
        let fixture = Fixture::new();
        {
            let mut state = fixture.state.borrow_mut();
            state.endpoint_down = endpoint_down;
            state.slow_connect = slow_connect;
            state.ready_reply = ReadyReply::NeverReady;
            state.powers.insert(WORKER, false);
        }
        // The fixture kubeconfig selects the reachable neighbor as its current context. Its
        // probes assert the verified endpoint and context of the target.
        let cluster = fixture.cluster(tmp.path())?;
        let mut hook = CountingHook(0);
        let report = cluster.power(Power::Start, Some(&mut hook))?;
        assert_eq!(report.api_ready, Some(false));
        assert_eq!(report.tunnel_warning, None);
        assert_eq!(outcomes(&report), [MemberOutcome::Running; 2]);
        assert_eq!(hook.0, 0);
        assert_eq!(fixture.paused.get(), Duration::from_secs(60));
        assert_eq!(fixture.writes(), [format!("start {WORKER}")]);
        let calls = &fixture.state.borrow().calls;
        let count = |text: &str| calls.iter().filter(|call| call.contains(text)).count();
        assert_eq!(count("Probe verified endpoint"), 30);
        assert_eq!(count("/readyz"), requests);
    }
    Ok(())
}

#[test]
#[trace("FR-068-AC-5")]
fn ready_start_invokes_the_bound_tunnel_hook_once() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    let cluster = fixture.cluster(tmp.path())?;
    let mut hook = CountingHook(0);
    let report = cluster.power(Power::Start, Some(&mut hook))?;
    assert_eq!(report.api_ready, Some(true));
    assert_eq!(report.tunnel_warning, None);
    assert_eq!(hook.0, 1);
    Ok(())
}

#[test]
#[trace("FR-053-AC-3")]
fn power_status_and_certificate_refresh_share_one_target_under_an_unrelated_context()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    let members = fixture.state.borrow().ids.clone();
    let cluster = fixture.cluster(tmp.path())?;
    cluster.power(Power::Stop, None)?;
    let started = cluster.power(Power::Start, Some(&mut WarningHook))?;
    assert_eq!(started.api_ready, Some(true));
    assert!(started.tunnel_warning.is_some());
    assert!(!cluster.status()?.nodes.failed());
    cluster.refresh(RefreshMode::Apply, &["dev.ix".into()], TIMEOUT)?;
    assert_eq!(
        fixture.writes(),
        [
            format!("stop {CONTROL}"),
            format!("stop {WORKER}"),
            format!("start {CONTROL}"),
            format!("start {WORKER}"),
            format!("apply {WILDCARD}"),
            format!("apply {INGRESS}"),
        ]
    );
    let state = fixture.state.borrow();
    assert_eq!(state.ids, members);
    assert_eq!(
        state.users.first().map(String::as_str),
        Some("fixture-admin")
    );
    assert!(state.users.iter().all(|user| user == "fixture-admin"));
    Ok(())
}

#[test]
#[trace("FR-069-AC-4")]
fn unconfirmed_delete_never_reports_success_and_retry_needs_fresh_approval()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    for (fault, expected) in [
        (DeleteFault::Refused, ErrorCode::Provider),
        (DeleteFault::TimedOut, ErrorCode::Timeout),
        (DeleteFault::Unconfirmed, ErrorCode::Failed),
        (DeleteFault::Interrupted, ErrorCode::Interrupted),
    ] {
        let fixture = Fixture::new();
        fixture.state.borrow_mut().delete_fault = Some(fault);
        let cluster = fixture.cluster(tmp.path())?;
        let first = cluster.down(true, |_| Err(unavailable("bypass must not prompt")));
        assert_eq!(first.err().map(|error| error.code()), Some(expected));
        assert_eq!(fixture.writes(), ["kind delete example"]);
        fixture.state.borrow_mut().cancelled = false;

        // The earlier approval does not carry over to a later invocation.
        assert_eq!(
            cluster.down(false, |_| Ok(PromptReply::Cancelled))?,
            DownReport::Cancelled
        );
        assert_eq!(fixture.writes(), ["kind delete example"]);
        let mut questions = 0;
        let retry = cluster.down(false, |question| {
            questions += 1;
            Ok(match question {
                Question::Delete(_) => PromptReply::Confirmed,
                Question::Name(name) => PromptReply::Text(name.to_owned()),
            })
        })?;
        assert_eq!(retry, DownReport::Deleted);
        assert_eq!(questions, 2);
        assert_eq!(fixture.writes(), ["kind delete example"; 2]);
    }
    Ok(())
}

#[test]
#[trace("FR-069-AC-4")]
fn delete_interrupted_after_its_effect_is_observed_as_absent_on_retry()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    fixture.state.borrow_mut().delete_fault = Some(DeleteFault::InterruptedAfterEffect);
    let cluster = fixture.cluster(tmp.path())?;
    let bypass = |_: Question<'_>| Err(unavailable("bypass must not prompt"));
    assert_eq!(
        cluster.down(true, bypass).err().map(|error| error.code()),
        Some(ErrorCode::Interrupted)
    );
    fixture.state.borrow_mut().cancelled = false;
    assert_eq!(cluster.down(true, bypass)?, DownReport::Absent);
    assert_eq!(fixture.writes(), ["kind delete example"]);
    Ok(())
}

/// The npm `ix` creates one control-plane node from a kind configuration that binds host paths.
/// It stores nothing about the cluster, so the kind and Docker state is all that carries over.
#[test]
#[trace("FR-204-AC-3")]
fn a_cluster_from_the_npm_ix_reports_stops_starts_and_is_deleted()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(Target::try_new(None)?.name(), "platform");
    let tmp = TempDir::new()?;
    let fixture = Fixture::new();
    {
        let mut state = fixture.state.borrow_mut();
        state.ids.remove(WORKER);
        state.powers.remove(WORKER);
        state.mount = Some("/unused-npm-host-path".into());
        state.lists = BTreeMap::from([
            (
                "nodes",
                json!({"items": [{
                    "metadata": {"name": CONTROL, "creationTimestamp": "2026-01-01T00:00:00Z"},
                    "status": {"conditions": [{"type": "Ready", "status": "True"}]},
                }]}),
            ),
            ("pods", json!({"items": []})),
        ]);
    }
    let members = fixture.state.borrow().ids.clone();
    let cluster = fixture.cluster(tmp.path())?;
    assert_eq!(cluster.status()?.state, ClusterState::Ready);
    let stopped = cluster.power(Power::Stop, None)?;
    assert_eq!(outcomes(&stopped), [MemberOutcome::Stopped]);
    assert_eq!(cluster.status()?.state, ClusterState::Halted);
    let started = cluster.power(Power::Start, None)?;
    assert_eq!(outcomes(&started), [MemberOutcome::Running]);
    assert_eq!(started.api_ready, Some(true));
    assert_eq!(cluster.status()?.state, ClusterState::Ready);
    assert_eq!(fixture.state.borrow().ids, members);

    let report = cluster.down(false, |question| {
        Ok(match question {
            Question::Delete(_) => PromptReply::Confirmed,
            Question::Name(name) => PromptReply::Text(name.to_owned()),
        })
    })?;
    assert_eq!(report, DownReport::Deleted);
    assert_eq!(cluster.status()?.state, ClusterState::Absent);
    assert_eq!(
        fixture.writes(),
        [
            format!("stop {CONTROL}"),
            format!("start {CONTROL}"),
            "kind delete example".into(),
        ]
    );
    Ok(())
}
