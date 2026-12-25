// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Images, credentials, rollouts and partial failures of the live provider.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use super::*;

const MAKEFILE: &str = "build:\n\ttrue\nkind-load:\n\tkind load docker-image demo:dev --name $(IX_KIND_CLUSTER_NAME)\n";
const RESTARTED: &str = "/spec/template/metadata/annotations/ix.agent-ix.org~1restarted";
const TOKEN: &str = "synthetic-registry-token";

fn decoded(object: Option<&Value>, key: &str) -> Option<String> {
    let value = STANDARD
        .decode(object?.pointer("/data")?.get(key)?.as_str()?)
        .ok()?;
    String::from_utf8(value).ok()
}

#[test]
#[trace("FR-110-AC-1", "FR-110-AC-4", "FR-110-AC-5", "FR-106-AC-3")]
fn another_image_restarts_its_workload_without_a_helm_revision() -> Test {
    for manifest_store in [false, true] {
        let mut fixture = Fixture::new(None)?;
        fixture
            .host
            .images
            .get_mut()
            .map_err(|_| "poisoned")?
            .manifest_store = manifest_store;
        fixture.chart("demo", &[("workload", &workload("demo", "demo:dev"))])?;
        write(&fixture.root.path().join("dev/demo/Makefile"), MAKEFILE)?;

        let reports = fixture.apply(&["demo"])?;
        assert_eq!(outcomes(&reports), [Outcome::Converged]);
        assert_eq!(fixture.calls("Kind load").len(), 1);
        assert!(
            fixture
                .calls("Kind load")
                .iter()
                .all(|call| call.ends_with("--name example --nodes example-control-plane"))
        );
        // The pods of the first install already run the loaded image.
        assert_eq!(text(fixture.api.state().get(DEPLOYMENT), RESTARTED), None);
        fixture.api.take_writes();
        assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Unchanged]);
        assert_eq!(fixture.api.take_writes(), [] as [String; 0]);

        *fixture.host.build.get_mut().map_err(|_| "poisoned")? = '2';
        let reports = fixture.apply(&["demo"])?;
        assert_eq!(outcomes(&reports), [Outcome::Converged]);
        assert_eq!(reports.first().and_then(|report| report.revision), Some(1));
        assert_eq!(fixture.api.take_writes(), [format!("PATCH {DEPLOYMENT}")]);
        assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Unchanged]);
        assert_eq!(fixture.api.take_writes(), [] as [String; 0]);

        // A new revision requires its own restart of the reused image tag.
        fixture.chart(
            "demo",
            &[
                ("config", CONFIG),
                ("workload", &workload("demo", "demo:dev")),
            ],
        )?;
        let reports = fixture.apply(&["demo"])?;
        assert_eq!(outcomes(&reports), [Outcome::Converged]);
        assert_eq!(reports.first().and_then(|report| report.revision), Some(2));
        let state = fixture.api.state();
        assert!(
            text(state.get(DEPLOYMENT), RESTARTED).is_some_and(|value| value.starts_with("2.i"))
        );
        assert_eq!(state.unguarded, [] as [String; 0]);
    }
    Ok(())
}

#[test]
#[trace("FR-106-AC-3")]
fn a_makefile_that_changed_after_its_capture_starts_no_build() -> Test {
    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("workload", &workload("demo", "demo:dev"))])?;
    let makefile = fixture.root.path().join("dev/demo/Makefile");
    write(&makefile, MAKEFILE)?;
    let (root, api) = (fixture.root.path().to_owned(), fixture.api.clone());
    let reports = fixture.session(|session, host, cluster| {
        let plan = planned_for(cluster, &root, &["demo"], |_| {})?;
        let plan = Helm::new(host).prepare_apply(&api, plan)?;
        write(&makefile, format!("{MAKEFILE}\n# later\n"))
            .map_err(|_| DeployError::new(DeployErrorCode::Unavailable, "fixture"))?;
        plan.apply(session, false)
    })?;
    assert!(!reports.iter().any(|report| report.outcome.succeeded()));
    assert_eq!(fixture.calls("Make"), [] as [String; 0]);
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

const CONTRACT: &str = "secrets:\n  - name: demo\n    keys:\n      - secretKey: password\n        env: DEMO_PASSWORD\n      - secretKey: id\n        generate: uuidV4\n      - secretKey: key\n        generate: randomHex32\n";
const SECRET: &str = "/api/v1/namespaces/apps/secrets/demo";

#[test]
#[trace("FR-113-AC-1", "FR-113-AC-3", "FR-113-AC-5", "FR-110-AC-3")]
fn credentials_reach_only_their_admitted_secret_keys() -> Test {
    let mut fixture = Fixture::new(None)?;
    fixture.chart("demo", &[("config", CONFIG)])?;
    write(
        &fixture.root.path().join("dev/demo/ix-local.secrets.yaml"),
        CONTRACT,
    )?;
    // Without a value, a terminal answer or an existing key nothing is written.
    assert!(fixture.apply(&["demo"]).is_err());
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    let supply = |fixture: &mut Fixture, value: &str| {
        fixture
            .sources
            .environment
            .insert("DEMO_PASSWORD".to_owned(), value.to_owned());
    };
    supply(&mut fixture, "first-sentinel");
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Converged]);
    let (id, key) = {
        let state = fixture.api.state();
        let secret = state.get(SECRET);
        assert_eq!(
            decoded(secret, "password").as_deref(),
            Some("first-sentinel")
        );
        (decoded(secret, "id"), decoded(secret, "key"))
    };
    let id = id.ok_or("no generated id")?;
    assert_eq!(
        id.split('-').map(str::len).collect::<Vec<_>>(),
        [8, 4, 4, 4, 12]
    );
    assert!(
        id.split('-')
            .nth(2)
            .is_some_and(|part| part.starts_with('4'))
    );
    assert_eq!(key.as_ref().map(String::len), Some(64));

    // Another writer adds a key. A changed source value updates only its own key, also
    // when the chart did not change.
    fixture.api.state().update(SECRET, |secret| {
        secret["data"]["foreign"] = "a2VwdA==".into();
    });
    supply(&mut fixture, "second-sentinel");
    fixture.api.take_writes();
    let reports = fixture.apply(&["demo"])?;
    assert_eq!(outcomes(&reports), [Outcome::Converged]);
    assert_eq!(reports.first().and_then(|report| report.revision), Some(1));
    assert_eq!(fixture.api.take_writes(), [format!("PATCH {SECRET}")]);
    {
        let state = fixture.api.state();
        let secret = state.get(SECRET);
        assert_eq!(
            decoded(secret, "password").as_deref(),
            Some("second-sentinel")
        );
        assert_eq!(decoded(secret, "foreign").as_deref(), Some("kept"));
        assert_eq!(decoded(secret, "id"), Some(id));
        assert_eq!(decoded(secret, "key"), key);
        assert_eq!(state.unguarded, [] as [String; 0]);
    }
    assert!(!fixture.calls("").concat().contains("sentinel"));
    assert!(!format!("{reports:?}").contains("sentinel"));

    // A replacement after the observation keeps its values.
    supply(&mut fixture, "third-sentinel");
    fixture.api.state().interference = Some(Box::new(|line, state| {
        if line == format!("PATCH {SECRET}")
            && let Some(secret) = state.remove(SECRET)
        {
            state.insert(SECRET, secret);
        }
    }));
    assert!(
        !fixture
            .apply(&["demo"])?
            .iter()
            .any(|report| report.outcome.succeeded())
    );
    fixture.api.state().interference = None;
    assert_eq!(
        decoded(fixture.api.state().get(SECRET), "password").as_deref(),
        Some("second-sentinel")
    );

    // A Secret without the recorded owner refuses the plan and names the admission.
    fixture.api.state().update(SECRET, |secret| {
        secret["metadata"]["annotations"] = json!({});
    });
    fixture.api.take_writes();
    let refused = fixture.apply(&["demo"]).err().ok_or("not refused")?;
    assert!(
        refused
            .to_string()
            .contains("ix.agent-ix.org/owner to release/apps/demo"),
        "{refused}"
    );
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-113-AC-6")]
fn a_module_chart_reads_no_operator_credential() -> Test {
    let key = |source: &str| {
        format!("secrets:\n  - name: demo\n    keys:\n      - secretKey: password\n{source}")
    };
    let reference =
        "        valueFrom:\n          secretKeyRef: {namespace: apps, name: other, key: token}\n";
    let registry = "secrets:\n  - name: demo\n    type: dockerconfigjson\n    registries:\n      - host: ghcr.io\n        passwordEnv: DEMO_PASSWORD\n        required: false\n";
    let pull = "secrets:\n  - name: ghcr-creds\n    keys:\n      - secretKey: .dockerconfigjson\n";
    let own = "secrets:\n  - name: demo\n    keys:\n      - secretKey: id\n        generate: uuidV4\n      - secretKey: password\n        prompt: Password\n";
    for (contract, pulls, refused) in [
        (
            key("        env: DEMO_PASSWORD\n"),
            false,
            Some("apps/demo"),
        ),
        (
            key("        env: [DEMO_PASSWORD]\n        required: false\n"),
            false,
            Some("apps/demo"),
        ),
        (key(reference), false, Some("apps/demo")),
        (registry.to_owned(), false, Some("apps/demo")),
        (pull.to_owned(), false, Some("apps/ghcr-creds")),
        (own.to_owned(), true, Some("apps/ghcr-creds")),
        (own.to_owned(), false, None),
    ] {
        let mut fixture = Fixture::new(None)?;
        for service in ["first", "demo"] {
            fixture.chart(service, &[("config", &CONFIG.replace("settings", service))])?;
        }
        write(
            &fixture.root.path().join("dev/demo/ix-local.secrets.yaml"),
            &contract,
        )?;
        fixture.sources.token = Some(TOKEN.to_owned());
        fixture
            .sources
            .environment
            .insert("DEMO_PASSWORD".to_owned(), "sentinel".to_owned());
        let (root, api) = (fixture.root.path().to_owned(), fixture.api.clone());
        let error = fixture
            .session(|session, host, cluster| {
                let mut plan = planned_for(cluster, &root, &["first", "demo"], |_| {})?;
                for release in &mut plan.releases {
                    if release.key.name().as_str() == "demo" {
                        release.authority = Some(Box::new(()));
                        release.pull_secret = pulls;
                    }
                }
                Helm::new(host)
                    .prepare_apply(&api, plan)?
                    .apply(session, true)
            })
            .err()
            .ok_or("the module release was applied")?
            .to_string();
        match refused {
            Some(secret) => assert!(
                error.contains(secret) && error.contains("without a grant"),
                "{error}"
            ),
            // The receipt is the next check, and it is outside this rule.
            None => assert!(error.contains("receipt"), "{error}"),
        }
        assert_eq!(fixture.sources.lookups, [] as [String; 0]);
        assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    }
    Ok(())
}

#[test]
#[trace("FR-113-AC-3", "FR-162-AC-7")]
fn the_pull_secret_holds_the_registry_token_and_nothing_else_does() -> Test {
    let mut fixture = Fixture::new(None)?;
    let pulled = workload("demo", "ghcr.io/agent-ix/demo:1").replace(
        "      containers:\n",
        "      imagePullSecrets:\n        - name: ghcr-creds\n      containers:\n",
    );
    fixture.chart("demo", &[("workload", &pulled)])?;
    fixture.sources.token = Some(TOKEN.to_owned());
    let (root, api) = (fixture.root.path().to_owned(), fixture.api.clone());
    let reports = fixture.session(|session, host, cluster| {
        let mut plan = planned_for(cluster, &root, &["demo"], |_| {})?;
        for release in &mut plan.releases {
            release.pull_secret = true;
        }
        let plan = Helm::new(host).prepare_apply(&api, plan)?;
        plan.apply(session, false)
    })?;
    assert_eq!(outcomes(&reports), [Outcome::Converged]);
    let state = fixture.api.state();
    let secret = state.get("/api/v1/namespaces/apps/secrets/ghcr-creds");
    assert_eq!(
        text(secret, "/type"),
        Some("kubernetes.io/dockerconfigjson")
    );
    let config: Value =
        serde_json::from_str(&decoded(secret, ".dockerconfigjson").ok_or("no login")?)?;
    assert_eq!(
        config,
        json!({"auths": {"ghcr.io": {
            "username": "_token", "password": TOKEN, "email": "ix@ix.local",
            "auth": STANDARD.encode(format!("_token:{TOKEN}")),
        }}})
    );
    drop(state);
    assert!(!fixture.calls("").concat().contains(TOKEN));
    assert!(!format!("{:?}{reports:?}", fixture.events.0).contains(TOKEN));
    Ok(())
}

#[test]
#[trace("FR-110-AC-1", "FR-162-AC-1", "FR-111-AC-2")]
fn a_stalled_workload_keeps_its_sibling_row_and_resumes_without_helm() -> Test {
    let mut fixture = Fixture::new(None)?;
    fixture.chart(
        "demo",
        &[
            ("quick", &workload("quick", "demo:1")),
            ("slow", &workload("slow", "demo:1")),
        ],
    )?;
    fixture.api.state().stalled.insert("slow".to_owned());
    let reports = fixture.apply(&["demo"])?;
    assert_eq!(reports.len(), 1);
    assert!(!reports.iter().any(|report| report.outcome.succeeded()));
    assert_eq!(reports.first().and_then(|report| report.revision), Some(1));
    let rows = fixture
        .events
        .0
        .iter()
        .filter_map(|event| match event {
            DeployEvent::Workload {
                workload, rollout, ..
            } => Some((workload.name(), rollout.detail)),
            _ => None,
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        rows,
        BTreeMap::from([
            ("quick", RolloutDetail::Ready),
            ("slow", RolloutDetail::Scheduling)
        ])
    );
    let phases = fixture
        .events
        .0
        .iter()
        .filter_map(|event| match event {
            DeployEvent::Phase(_, phase) => Some(*phase),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        phases,
        [
            DeployPhase::Secrets,
            DeployPhase::Install,
            DeployPhase::Readiness
        ]
    );
    assert!(matches!(
        fixture.events.0.last(),
        Some(DeployEvent::Finished(_, outcome)) if !outcome.succeeded()
    ));

    let mut state = fixture.api.state();
    state.stalled.clear();
    state.update("/apis/apps/v1/namespaces/apps/deployments/slow", |slow| {
        slow["status"] = json!({"observedGeneration": 1, "replicas": 1, "readyReplicas": 1,
            "availableReplicas": 1, "updatedReplicas": 1});
    });
    drop(state);
    fixture.api.take_writes();
    assert_eq!(outcomes(&fixture.apply(&["demo"])?), [Outcome::Unchanged]);
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}

fn two_namespaces(fixture: &Fixture) -> Test {
    fixture.chart("demo", &[("config", CONFIG)])?;
    let other = fixture.root.path().join("dev/other/helm");
    write(&other.join("Chart.yaml"), CHART.replace("apps", "other"))?;
    write(&other.join("values.yaml"), "value: default\n")?;
    write(&other.join("templates/config.yaml"), CONFIG)?;
    Ok(())
}

#[test]
#[trace("FR-161-AC-4", "FR-161-AC-3")]
fn one_failed_halt_keeps_its_claims_and_not_those_of_its_sibling() -> Test {
    let mut fixture = Fixture::new(None)?;
    two_namespaces(&fixture)?;
    assert_eq!(
        outcomes(&fixture.apply(&["demo", "other"])?),
        [Outcome::Converged; 2]
    );
    let claim =
        |namespace: &str| format!("/api/v1/namespaces/{namespace}/persistentvolumeclaims/data");
    {
        let mut state = fixture.api.state();
        for namespace in ["apps", "other"] {
            state.insert(
                &claim(namespace),
                json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
                       "metadata": {"name": "data"}}),
            );
        }
        // Another writer replaces an owned object just before its deletion.
        let target = format!("{APPS}/configmaps/settings");
        state.interference = Some(Box::new(move |line, state| {
            if line == format!("DELETE {target}")
                && let Some(object) = state.remove(&target)
            {
                state.insert(&target, object);
            }
        }));
    }
    let report = fixture.halt(&[("demo", "apps"), ("other", "other")], true)?;
    assert!(!report.succeeded());
    assert_eq!(
        report
            .releases
            .iter()
            .map(|row| (row.key.name().as_str(), row.outcome))
            .collect::<Vec<_>>(),
        [
            ("demo", HaltOutcome::Failed),
            ("other", HaltOutcome::Removed)
        ]
    );
    {
        let state = fixture.api.state();
        assert!(state.get(&format!("{APPS}/configmaps/settings")).is_some());
        assert!(state.get(&claim("apps")).is_some());
        assert!(state.get(&claim("other")).is_none());
    }
    // The failed release can be halted again.
    fixture.api.state().interference = None;
    let report = fixture.halt(&[("demo", "apps")], true)?;
    assert!(report.succeeded(), "{report:?}");
    assert!(fixture.api.state().get(&claim("apps")).is_none());
    Ok(())
}

#[test]
#[trace("FR-111-AC-2", "FR-110-AC-1")]
fn a_failed_release_keeps_its_converged_sibling_and_converges_later() -> Test {
    let mut fixture = Fixture::new(None)?;
    two_namespaces(&fixture)?;
    let target = "/api/v1/namespaces/apps/configmaps/settings";
    fixture.api.state().interference = Some(Box::new(move |line, state| {
        if line == "POST /api/v1/namespaces/apps/configmaps" && state.get(target).is_none() {
            state.insert(
                target,
                json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "settings"}}),
            );
        }
    }));
    let reports = fixture.apply(&["demo", "other"])?;
    assert_eq!(outcomes(&reports), [Outcome::Failed, Outcome::Converged]);
    let mut state = fixture.api.state();
    state.interference = None;
    state.remove(target);
    drop(state);
    let reports = fixture.apply(&["demo", "other"])?;
    assert_eq!(outcomes(&reports), [Outcome::Converged, Outcome::Unchanged]);
    Ok(())
}

#[test]
#[trace("FR-160-AC-7", "FR-111-AC-2")]
fn an_interruption_starts_no_further_release() -> Test {
    let mut fixture = Fixture::new(None)?;
    two_namespaces(&fixture)?;
    fixture.apply(&["demo", "other"])?;
    fixture.api.take_writes();
    let releases = [("demo", "apps"), ("other", "other")]
        .into_iter()
        .map(|(name, namespace)| {
            Ok(ReleaseKey::new(
                ReleaseName::try_new(name)?,
                ix_discovery::Namespace::try_new(namespace)?,
            ))
        })
        .collect::<Result<Vec<_>, Box<dyn std::error::Error>>>()?;
    let result = fixture.session(|session, host, _| {
        host.cancelled.store(true, Ordering::Relaxed);
        session.halt(&releases, true)
    });
    assert!(result.is_err());
    assert_eq!(fixture.api.take_writes(), [] as [String; 0]);
    Ok(())
}
