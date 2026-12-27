// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Connector start, removal, status and credential custody.

#![cfg(unix)]

mod support;
#[path = "support/world.rs"]
mod world;

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ix_cluster::Program;
use ix_secrets::SecretValue;
use ix_trace_rs::trace;
use ix_tunnel::{
    ChartOrigin, ConnectorOutcome, Credentials, DeferredCleanup, ErrorCode, ExposureState,
    ExposureUnknownReason, StatusSummary, Workload,
};
use serde_json::{Value, json};
use support::{
    APP_SENTINEL, ChartRender, Fence, HelmFault, REGISTRY_SENTINEL, ReadFault, Release,
    RolloutState, Secret, TOKEN_SENTINEL, TestResult, connector_deployment, foreign_ingress, hosts,
    seal,
};
use world::{World, credentials, selector};

const SECRET: &str = "ix-cloudflared-token";

/// One change of the fixture between a start and its removal.
type Prepare<'a> = &'a dyn Fn(&World);

fn code<T>(result: &Result<T, ix_tunnel::Error>) -> Option<ErrorCode> {
    result.as_ref().err().map(ix_tunnel::Error::code)
}

fn foreign_secret() -> Secret {
    Secret {
        uid: "uid-foreign".to_owned(),
        version: 7,
        metadata: json!({
            "name": SECRET, "uid": "uid-foreign", "resourceVersion": "7",
            "labels": { "app.kubernetes.io/managed-by": "Helm" },
        }),
        token: String::new(),
    }
}

fn start_with(world: &World, token: &str) -> Result<ConnectorOutcome, Box<dyn std::error::Error>> {
    let credentials = Credentials {
        token: SecretValue::new(token),
        registry: None,
    };
    Ok(world.run(|tunnel, _| tunnel.up(&credentials))??.connector)
}

#[test]
#[trace("FR-123-AC-2")]
fn a_compatible_chart_receives_only_the_secret_reference() -> TestResult {
    let world = World::new()?;
    assert_eq!(world.up()??.connector, ConnectorOutcome::Reconciled);
    let lines = world.cluster.write_lines();
    let [namespace, secret, helm] = &lines[..] else {
        return Err(format!("unexpected writes: {lines:?}").into());
    };
    assert_eq!(namespace, "create namespace platform");
    assert_eq!(secret, "create --filename -");
    assert!(
        helm.starts_with("upgrade --install cloudflared /"),
        "{helm}"
    );
    let release = world.cluster.release("platform", "cloudflared");
    assert_eq!(
        release.map(|release| release.values),
        Some(json!({
            "tunnelTokenSecret": { "name": SECRET, "key": "token" },
            "routing": { "hosts": ["docs.example.dev"] },
        }))
    );
    let stored = world.cluster.secrets.borrow().get(SECRET).cloned();
    let stored = stored.ok_or("the credential Secret is missing")?;
    assert_eq!(stored.token, STANDARD.encode(TOKEN_SENTINEL));

    world.cluster.reset_calls();
    assert_eq!(world.up()??.connector, ConnectorOutcome::Retained);
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-123-AC-1", "FR-123-AC-5")]
fn incompatible_charts_and_foreign_objects_cause_no_write() -> TestResult {
    for render in [
        ChartRender::LiteralSecret,
        ChartRender::LiteralVariable,
        ChartRender::Refused,
    ] {
        let world = World::new()?;
        world.cluster.render.set(render);
        assert_eq!(
            code(&world.up()?),
            Some(ErrorCode::Unadmitted),
            "{render:?}"
        );
        assert_eq!(world.cluster.write_lines(), [] as [String; 0], "{render:?}");
    }
    let refused = |prepare: &dyn Fn(&World)| -> Result<_, Box<dyn std::error::Error>> {
        let world = World::new()?;
        prepare(&world);
        let result = code(&world.up()?);
        assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
        assert_eq!(world.state()?, Value::Null);
        Ok(result)
    };
    let literal = || {
        let mut deployment = connector_deployment(None);
        if let Some(env) = deployment.pointer_mut("/spec/template/spec/containers/0/env") {
            *env = json!([{ "name": "TUNNEL_TOKEN", "value": "x" }]);
        }
        deployment
    };
    let conflict = Some(ErrorCode::Conflict);
    assert_eq!(
        refused(&|world| {
            let missing = ix_tunnel::Error::new(ErrorCode::Unadmitted, "No chart.");
            *world.profile.connector.borrow_mut() = Err(missing);
        })?,
        Some(ErrorCode::Unadmitted)
    );
    assert_eq!(
        refused(&|world| {
            let mut secrets = world.cluster.secrets.borrow_mut();
            secrets.insert(SECRET.to_owned(), foreign_secret());
        })?,
        conflict
    );
    assert_eq!(
        refused(&|world| *world.cluster.connector.borrow_mut() = Some(literal()))?,
        conflict
    );
    // An earlier installation holds the token in its values.
    assert_eq!(
        refused(&|world| {
            let mut release = Release::service();
            release.chart = "cloudflared-0.11.0".to_owned();
            world.cluster.install("platform", "cloudflared", release);
            *world.cluster.connector.borrow_mut() = Some(literal());
        })?,
        conflict
    );
    assert_eq!(
        refused(&|world| world
            .cluster
            .install("platform", "cloudflared", Release::service()))?,
        conflict
    );
    Ok(())
}

#[test]
#[trace("FR-123-AC-7")]
fn a_chart_that_forwards_anything_else_is_refused_before_the_secret() -> TestResult {
    for render in [
        ChartRender::Unconfigured,
        ChartRender::CatchAll,
        ChartRender::ExtraHost,
        ChartRender::MissingHost,
        ChartRender::HostRewrite,
        ChartRender::PathRule,
    ] {
        let world = World::new()?;
        world.cluster.render.set(render);
        assert_eq!(
            code(&world.up()?),
            Some(ErrorCode::Unadmitted),
            "{render:?}"
        );
        assert_eq!(world.cluster.write_lines(), [] as [String; 0], "{render:?}");
        assert_eq!(world.state()?, Value::Null, "{render:?}");
    }
    Ok(())
}

#[test]
#[trace("FR-123-AC-7")]
fn a_changed_host_list_upgrades_the_connector_once() -> TestResult {
    let world = World::new()?;
    world.up()??;
    for names in [
        &["blog.example.dev", "docs.example.dev"][..],
        &["blog.example.dev"],
    ] {
        *world.profile.hosts.borrow_mut() = hosts(names);
        world.cluster.reset_calls();
        assert_eq!(world.up()??.connector, ConnectorOutcome::Reconciled);
        let lines = world.cluster.write_lines();
        assert!(
            matches!(&lines[..], [only] if only.starts_with("upgrade --install cloudflared")),
            "{lines:?}"
        );
        let release = world.cluster.release("platform", "cloudflared");
        let values = release.map(|release| release.values).unwrap_or_default();
        assert_eq!(values.pointer("/routing/hosts"), Some(&json!(names)));
        world.cluster.reset_calls();
        assert_eq!(world.up()??.connector, ConnectorOutcome::Retained);
        assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    }
    Ok(())
}

#[test]
#[trace("FR-123-AC-3")]
fn an_unfinished_rollout_reports_its_stage_and_resumes() -> TestResult {
    for (rollout, expected) in [
        (RolloutState::Stuck, ErrorCode::Unresolved),
        (RolloutState::Stale, ErrorCode::Unresolved),
        (RolloutState::Failed, ErrorCode::Failed),
    ] {
        let world = World::new()?;
        world.cluster.rollout.set(rollout);
        let failed = world.up()?;
        assert_eq!(code(&failed), Some(expected), "{rollout:?}");
        let message = failed
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(message.contains("the Helm release is applied"), "{message}");
        let waited = world.cluster.paused();
        let limit = Duration::from_mins(10);
        if expected == ErrorCode::Unresolved {
            assert!(waited >= limit && waited < limit + Duration::from_secs(5));
        }
        world.cluster.rollout.set(RolloutState::Ready);
        world.cluster.reset_calls();
        assert_eq!(world.up()??.connector, ConnectorOutcome::Retained);
        assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    }

    // The Secret is published and Helm never ran.
    let world = World::new()?;
    world.up()??;
    world.cluster.uninstall("platform", "cloudflared");
    *world.cluster.connector.borrow_mut() = None;
    world.cluster.reset_calls();
    assert_eq!(world.up()??.connector, ConnectorOutcome::Reconciled);
    let lines = world.cluster.write_lines();
    assert!(
        matches!(&lines[..], [only] if only.starts_with("upgrade --install cloudflared")),
        "{lines:?}"
    );
    Ok(())
}

#[test]
#[trace("FR-123-AC-6")]
fn a_changed_token_replaces_the_secret_and_restarts_once() -> TestResult {
    let world = World::new()?;
    start_with(&world, "first-token")?;
    let version = world
        .cluster
        .secrets
        .borrow()
        .get(SECRET)
        .map(|secret| secret.version);
    world.cluster.reset_calls();
    assert_eq!(
        start_with(&world, "second-token")?,
        ConnectorOutcome::Reconciled
    );
    let lines = world.cluster.write_lines();
    let [replace, patch] = &lines[..] else {
        return Err(format!("unexpected writes: {lines:?}").into());
    };
    assert_eq!(replace, "replace --filename -");
    assert!(
        patch.starts_with("patch deployments.apps cloudflared"),
        "{patch}"
    );
    assert!(
        patch.contains(&version.unwrap_or_default().to_string()),
        "{patch}"
    );
    world.cluster.reset_calls();
    assert_eq!(
        start_with(&world, "second-token")?,
        ConnectorOutcome::Retained
    );
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-123-AC-6")]
fn a_recreated_secret_restarts_the_running_connector_once() -> TestResult {
    let world = World::new()?;
    start_with(&world, "first-token")?;
    for token in ["second-token", "third-token"] {
        world.cluster.secrets.borrow_mut().remove(SECRET);
        world.cluster.reset_calls();
        assert_eq!(start_with(&world, token)?, ConnectorOutcome::Reconciled);
        let lines = world.cluster.write_lines();
        let [create, patch] = &lines[..] else {
            return Err(format!("unexpected writes: {lines:?}").into());
        };
        assert_eq!(create, "create --filename -");
        assert!(
            patch.starts_with("patch deployments.apps cloudflared"),
            "{patch}"
        );
        world.cluster.reset_calls();
        assert_eq!(start_with(&world, token)?, ConnectorOutcome::Retained);
        assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    }
    Ok(())
}

#[test]
#[trace("FR-122-AC-1")]
fn a_registry_chart_is_fetched_with_the_registry_credential() -> TestResult {
    let world = World::new()?;
    if let Ok(chart) = world.profile.connector.borrow_mut().as_mut() {
        chart.origin = ChartOrigin::Registry;
    }
    assert_eq!(code(&world.up()?), Some(ErrorCode::Credential));
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    let credentials = Credentials {
        token: SecretValue::new(TOKEN_SENTINEL),
        registry: Some(SecretValue::new(REGISTRY_SENTINEL)),
    };
    world.run(|tunnel, _| tunnel.up(&credentials))??;
    assert_eq!(world.profile.fetched.get(), 1);
    Ok(())
}

#[test]
#[trace("FR-124-AC-1", "FR-124-AC-3")]
fn down_does_not_guess_from_an_absent_or_unreadable_release() -> TestResult {
    let world = World::new()?;
    let stray = Secret {
        metadata: json!({
            "name": SECRET, "uid": "uid-foreign", "resourceVersion": "7",
            "labels": { "app.kubernetes.io/managed-by": "ix" },
            "annotations": { "org.agent-ix.tunnel.release": "platform/cloudflared" },
        }),
        ..foreign_secret()
    };
    world
        .cluster
        .secrets
        .borrow_mut()
        .insert(SECRET.to_owned(), stray);
    let removal = world.down()??;
    assert!(!removal.removed);
    assert_eq!(removal.deferred, None);
    for fault in [ReadFault::Denied, ReadFault::Malformed] {
        world.cluster.fail_read("helm", fault);
        assert!(world.down()?.is_err(), "{fault:?}");
    }
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    assert_eq!(world.state()?, Value::Null);
    Ok(())
}

#[test]
#[trace("FR-124-AC-2")]
fn down_removes_only_the_connector_and_its_credential() -> TestResult {
    let world = World::new()?;
    let other = support::Fixture::new("other");
    world.cluster.install("apps", "docs", Release::service());
    world.expose(&selector("docs"), None)??;
    world.up()??;
    world.run_on(&other, |tunnel, _| tunnel.up(&credentials()))??;
    let app_secret = "application-secret".to_owned();
    world
        .cluster
        .secrets
        .borrow_mut()
        .insert(app_secret.clone(), foreign_secret());
    let (exposure, served) = (
        world.exposure()?,
        world.cluster.hosts("apps", "docs", "docs"),
    );

    let state = world.user_root().join("tunnel");
    world.cluster.reset_calls();
    seal(&state, true);
    let failed = world.down()?;
    seal(&state, false);
    assert_eq!(code(&failed), Some(ErrorCode::State));
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);

    let removal = world.down()??;
    assert!(removal.removed);
    assert_eq!(removal.deferred, None);
    let lines = world.cluster.write_lines();
    let [helm, secret] = &lines[..] else {
        return Err(format!("unexpected writes: {lines:?}").into());
    };
    assert!(
        helm.starts_with("uninstall cloudflared --namespace platform"),
        "{helm}"
    );
    assert!(
        secret.starts_with("delete --raw /api/v1/namespaces/platform/secrets/ix-cloudflared-token"),
        "{secret}"
    );
    assert_eq!(world.exposure()?, exposure);
    assert_eq!(world.cluster.hosts("apps", "docs", "docs"), served);
    assert!(world.cluster.secrets.borrow().keys().eq([&app_secret]));
    assert!(other.release("platform", "cloudflared").is_some());
    assert!(other.secrets.borrow().contains_key(SECRET));
    assert_eq!(world.state()?.get("cleanups"), Some(&json!([])));
    Ok(())
}

#[test]
#[trace("FR-160-AC-4")]
fn guarded_down_holds_cleanup_until_the_typed_release_remover_returns() -> TestResult {
    let world = World::new()?;
    world.up()??;
    let mut observed = None;
    let result = world.run(|tunnel, _| {
        tunnel.down_with(
            |release| {
                let cleanup_written = world
                    .state()
                    .ok()
                    .and_then(|state| state.get("cleanups").and_then(Value::as_array).cloned())
                    .is_some_and(|cleanups| !cleanups.is_empty());
                if cleanup_written {
                    return Err(ix_tunnel::Error::new(
                        ErrorCode::State,
                        "synthetic cleanup marker preceded guarded observation",
                    ));
                }
                observed = Some((
                    release.name.as_str().to_owned(),
                    release.namespace.as_str().to_owned(),
                    release.revision,
                    release.chart.clone(),
                ));
                Ok(release.revision)
            },
            |release, revision| {
                let cleanup_written = world
                    .state()
                    .ok()
                    .and_then(|state| state.get("cleanups").and_then(Value::as_array).cloned())
                    .is_some_and(|cleanups| !cleanups.is_empty());
                assert!(
                    cleanup_written,
                    "the cleanup marker must follow observation"
                );
                assert_eq!(
                    revision, release.revision,
                    "the observed revision must be reused"
                );
                Err(ix_tunnel::Error::new(
                    ErrorCode::Provider,
                    "synthetic guarded refusal",
                ))
            },
        )
    })?;
    assert_eq!(code(&result), Some(ErrorCode::Provider));
    assert_eq!(
        observed,
        Some((
            "cloudflared".to_owned(),
            "platform".to_owned(),
            1,
            "cloudflared-0.12.0".to_owned(),
        ))
    );
    assert!(world.cluster.release("platform", "cloudflared").is_some());
    assert!(world.cluster.secrets.borrow().contains_key(SECRET));
    assert!(
        world
            .state()?
            .get("cleanups")
            .and_then(Value::as_array)
            .is_some_and(|cleanups| !cleanups.is_empty())
    );
    Ok(())
}

#[test]
#[trace("FR-124-AC-3")]
fn a_fresh_down_resumes_after_an_interrupted_uninstall() -> TestResult {
    let world = World::new()?;
    world.up()??;
    world.cluster.helm_fault.set(HelmFault::Interrupted);
    assert_eq!(code(&world.down()?), Some(ErrorCode::Interrupted));
    assert!(world.cluster.secrets.borrow().contains_key(SECRET));
    world.cluster.reset_calls();
    assert!(world.status()??.deferred_credential);
    let removal = world.down()??;
    assert!(!removal.removed);
    assert_eq!(removal.deferred, None);
    let lines = world.cluster.write_lines();
    assert!(
        matches!(&lines[..], [only] if only.starts_with("delete --raw")),
        "{lines:?}"
    );
    assert!(world.cluster.secrets.borrow().is_empty());
    Ok(())
}

#[test]
#[trace("FR-124-AC-4")]
fn an_unsafe_credential_cleanup_is_deferred() -> TestResult {
    let consumer = json!({
        "kind": "Pod",
        "metadata": { "name": "late" },
        "spec": { "volumes": [{ "secret": { "secretName": SECRET } }] },
    });
    let cases: [(Prepare<'_>, DeferredCleanup); 4] = [
        (
            &|world| world.profile.fence.set(Fence::Unsupported),
            DeferredCleanup::Unfenced,
        ),
        (
            &|world| world.cluster.workloads.borrow_mut().push(consumer.clone()),
            DeferredCleanup::InUse,
        ),
        (
            &|world| world.cluster.replace_secret_on_delete.set(true),
            DeferredCleanup::Changed,
        ),
        (
            &|world| {
                let sealed = world.down();
                assert!(sealed.is_ok());
                world.cluster.replace_secret(SECRET);
                world.profile.fence.set(Fence::Enforced);
            },
            DeferredCleanup::Changed,
        ),
    ];
    for (index, (prepare, expected)) in cases.into_iter().enumerate() {
        let world = World::new()?;
        world.up()??;
        if index == 3 {
            world.profile.fence.set(Fence::Unsupported);
        }
        prepare(&world);
        assert_eq!(world.down()??.deferred, Some(expected), "case {index}");
        assert!(
            world.cluster.secrets.borrow().contains_key(SECRET),
            "case {index}"
        );
        assert!(world.status()??.deferred_credential, "case {index}");
        // A new start takes the retained credential into use again.
        world.cluster.workloads.borrow_mut().clear();
        world.up()??;
        assert!(!world.status()??.deferred_credential, "case {index}");
    }
    Ok(())
}

#[test]
#[trace("FR-125-AC-1")]
fn status_separates_installation_from_readiness() -> TestResult {
    let world = World::new()?;
    let status = world.status()??;
    assert!(!status.installed);
    assert_eq!(status.workload, Workload::Absent);
    world.up()??;
    for (rollout, expected) in [
        (RolloutState::Ready, Workload::Ready),
        (RolloutState::Stuck, Workload::Progressing),
        (RolloutState::Stale, Workload::Progressing),
        (RolloutState::Failed, Workload::Failed),
    ] {
        world.cluster.rollout.set(rollout);
        let status = world.status()??;
        assert!(status.installed);
        assert_eq!(status.workload, expected);
    }
    Ok(())
}

#[test]
#[trace("FR-125-AC-2")]
fn status_lists_only_hosts_with_a_known_origin() -> TestResult {
    let world = World::new()?;
    for name in ["docs", "blog", "old"] {
        world.cluster.install("apps", name, Release::service());
    }
    world.expose(&selector("docs"), Some("manual.example.dev"))??;
    world.expose(&selector("blog"), None)??;
    world.set_legacy("old", Some("old.example.net"))?;
    let applied =
        Release::service().set("/ix-service/ingress/extraHosts", json!(["old.example.net"]));
    world.cluster.install("apps", "old", applied);
    let foreign = foreign_ingress("neighbor", Some("neighbor.example.dev"));
    world.cluster.foreign_ingresses.borrow_mut().push(foreign);
    let status = world.status()??;
    let hosts: Vec<_> = status
        .hosts
        .iter()
        .map(|host| (host.host.as_str(), host.release.as_str(), host.managed))
        .collect();
    assert_eq!(
        hosts,
        [
            ("blog.example.dev", "apps/blog", true),
            ("manual.example.dev", "apps/docs", true),
            ("old.example.net", "apps/old", false),
        ]
    );
    assert_eq!(status.unresolved_legacy, ["old"]);
    Ok(())
}

#[test]
#[trace("FR-125-AC-3")]
fn failed_observations_are_not_absence() -> TestResult {
    let world = World::new()?;
    world.up()??;
    world.cluster.install("apps", "docs", Release::service());
    world.expose(&selector("docs"), None)??;
    world.cluster.reset_calls();
    world.status()??;
    let asked = world
        .cluster
        .calls
        .borrow()
        .iter()
        .any(|call| call.line().contains("secret"));
    assert!(!asked, "status asked for a Secret");
    for resource in ["helm", "deployments.apps", "ingresses"] {
        for fault in [ReadFault::Denied, ReadFault::Malformed] {
            world.cluster.fail_read(resource, fault);
            let expected = match fault {
                ReadFault::Denied => ErrorCode::Provider,
                ReadFault::Malformed => ErrorCode::Protocol,
            };
            let status = world.status()?;
            if resource == "ingresses" {
                let status = status?;
                assert_eq!(
                    status.summary,
                    StatusSummary::Error {
                        code: "tunnel_exposure_unknown".to_owned(),
                    },
                    "{resource} {fault:?}"
                );
                assert!(status.exposures.iter().any(|exposure| matches!(
                    &exposure.exposure,
                    ExposureState::Unknown {
                        reason: ExposureUnknownReason::Ingress
                    }
                )));
            } else {
                assert_eq!(code(&status), Some(expected), "{resource} {fault:?}");
            }
            world.cluster.clear_faults();
        }
    }
    assert_eq!(world.cluster.write_lines(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-129-AC-3")]
fn credentials_stay_on_protected_channels() -> TestResult {
    let world = World::new()?;
    if let Ok(chart) = world.profile.connector.borrow_mut().as_mut() {
        chart.origin = ChartOrigin::Registry;
    }
    world.cluster.install("apps", "docs", Release::service());
    world.expose(&selector("docs"), None)??;
    let credentials = Credentials {
        token: SecretValue::new(TOKEN_SENTINEL),
        registry: Some(SecretValue::new(REGISTRY_SENTINEL)),
    };
    let report = world.run(|tunnel, _| tunnel.up(&credentials))??;
    world.cluster.rollout.set(RolloutState::Failed);
    let failure = world.run(|tunnel, _| tunnel.up(&credentials))?;
    let mut seen = format!("{report:?} {failure:?} {:?}", world.status()??);
    world.down()??;
    let encoded = STANDARD.encode(TOKEN_SENTINEL);
    let mut on_stdin = 0;
    for call in world.cluster.calls.borrow().iter() {
        seen.push_str(&call.line());
        if let Some(values) = &call.values {
            seen.push_str(&values.to_string());
        }
        if call.input.contains(&encoded) {
            assert_eq!(call.program, Program::Kubectl);
            assert_eq!(call.line(), "create --filename -");
            on_stdin += 1;
        } else {
            seen.push_str(&call.input);
        }
    }
    assert_eq!(on_stdin, 1);
    seen.push_str(&std::fs::read_to_string(world.state_file())?);
    seen.push_str(&std::fs::read_to_string(world.config_file())?);
    for sentinel in [TOKEN_SENTINEL, &encoded, REGISTRY_SENTINEL, APP_SENTINEL] {
        assert!(!seen.contains(sentinel), "{sentinel} left its channel");
    }
    Ok(())
}
