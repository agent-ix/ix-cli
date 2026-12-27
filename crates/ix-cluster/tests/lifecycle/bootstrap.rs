// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bootstrap ordering, deadlines, interruption and provider stage recovery.

use serde::Deserialize as _;

use super::*;

const PHASES: [Phase; 13] = [
    Phase::Preflight,
    Phase::Kind,
    Phase::CertManager,
    Phase::Issuers,
    Phase::Ingress,
    Phase::Wildcard,
    Phase::IngressTls,
    Phase::WaitCertificates,
    Phase::Access,
    Phase::Dns,
    Phase::Releases,
    Phase::Identity,
    Phase::Administrator,
];

struct Run {
    result: Result<ix_cluster::InitReport, Error>,
    events: Vec<(Phase, PhaseResult)>,
}

impl Run {
    /// Assert that one stage ended with a result, every earlier stage completed and every later
    /// stage was skipped.
    fn assert_stopped_at(&self, phase: Phase, result: PhaseResult) {
        let terminal: Vec<_> = self
            .events
            .iter()
            .copied()
            .filter(|(_, result)| *result != PhaseResult::Running)
            .collect();
        let mut expected = PhaseResult::Completed;
        let stages: Vec<_> = PHASES
            .into_iter()
            .map(|stage| {
                if stage == phase {
                    expected = PhaseResult::Skipped;
                    (stage, result)
                } else {
                    (stage, expected)
                }
            })
            .collect();
        assert_eq!(terminal, stages);
    }
}

fn init(
    fixture: &Fixture,
    root: &Path,
    request: &BootstrapRequest,
    broker: &mut Broker,
    services: &mut Services,
) -> Result<Run, Error> {
    let mut events = Vec::new();
    let result = fixture.cluster(root)?.init(
        request,
        &bootstrap_config(root)?,
        BootstrapCapabilities {
            credentials: broker,
            services,
        },
        |event| events.push((event.phase, event.result)),
    );
    Ok(Run { result, events })
}

fn fresh() -> Fixture {
    let fixture = Fixture::new();
    fixture.state.borrow_mut().present = false;
    fixture
}

#[test]
#[trace("FR-053-AC-1", "FR-066-AC-1", "FR-067-AC-3")]
fn fresh_init_orders_infrastructure_before_releases_identity_and_seed()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = fresh();
    let mut services = Services::default();
    let run = init(
        &fixture,
        tmp.path(),
        &BootstrapRequest::default(),
        &mut Broker::available(),
        &mut services,
    )?;
    let completed: Vec<_> = PHASES
        .into_iter()
        .flat_map(|phase| {
            [
                (phase, PhaseResult::Running),
                (phase, PhaseResult::Completed),
            ]
        })
        .collect();
    assert_eq!(run.events, completed);
    assert!(run.result?.scoped_handoff);
    assert_eq!(
        fixture.state.borrow().mount.as_deref(),
        tmp.path().join("mounted").to_str()
    );
    let writes = fixture.writes();
    let order = [
        "kind create example",
        "kind export example",
        "cert-manager.yaml",
        "apply issuers",
        "ingress-nginx/controller-",
        "apply ix-dev-wildcard-cert",
        "apply ix-tls",
        "--default-ssl-certificate=ingress-nginx/ix-tls",
        "apply access",
    ];
    assert_eq!(writes.len(), order.len(), "{writes:?}");
    for (write, expected) in writes.iter().zip(order) {
        assert!(write.contains(expected), "{expected} missing from {write}");
    }
    assert_eq!(services.calls, ["preflight", "deploy", "identity", "seed"]);
    let instance = fixture
        .cluster(tmp.path())?
        .deployment_context()?
        .identity()
        .to_string();
    assert_eq!(services.guarded, [instance.clone(), instance]);
    Ok(())
}

/// Deployment provider that competes for the cluster and then replaces its node.
struct Replacing<'a> {
    fixture: &'a Fixture,
    lock_root: &'a Path,
    contention: Option<ErrorCode>,
    identity: bool,
}

impl BootstrapServices<Broker> for Replacing<'_> {
    type Plan = ();

    fn preflight(
        &mut self,
        _: &Target,
        _: &BootstrapRequest,
        _: Option<Reference>,
    ) -> Result<(), Error> {
        Ok(())
    }

    fn deploy_defaults(&mut self, (): &(), guard: &DeploymentGuard<'_>) -> Result<(), Error> {
        self.contention = self
            .fixture
            .cluster(self.lock_root)?
            .guard_deployment(guard.deployment())
            .err()
            .map(|error| error.code());
        let mut state = self.fixture.state.borrow_mut();
        state.ids.insert(CONTROL, "c".repeat(64));
        Ok(())
    }

    fn deploy_identity(&mut self, (): &(), _: &DeploymentGuard<'_>) -> Result<(), Error> {
        self.identity = true;
        Ok(())
    }

    fn seed_admin(&mut self, (): &(), _: &Context) -> Result<(), Error> {
        Ok(())
    }
}

#[test]
#[trace("FR-109-AC-1", "FR-109-AC-2")]
fn init_lends_its_lease_and_refuses_a_cluster_replaced_between_deployments()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = fresh();
    let mut services = Replacing {
        fixture: &fixture,
        lock_root: tmp.path(),
        contention: None,
        identity: false,
    };
    let mut events = Vec::new();
    let result = fixture.cluster(tmp.path())?.init(
        &BootstrapRequest::default(),
        &bootstrap_config(tmp.path())?,
        BootstrapCapabilities {
            credentials: &mut Broker::available(),
            services: &mut services,
        },
        |event| events.push((event.phase, event.result)),
    );
    assert_eq!(services.contention, Some(ErrorCode::Busy));
    assert_eq!(
        result.err().map(|error| error.code()),
        Some(ErrorCode::Target)
    );
    assert!(!services.identity);
    assert!(events.contains(&(Phase::Releases, PhaseResult::Completed)));
    assert!(events.contains(&(Phase::Identity, PhaseResult::Failed)));
    Ok(())
}

#[test]
#[trace("FR-066-AC-3")]
fn stopped_cluster_resumes_in_place_and_reports_a_mount_difference()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    for stopped in [&[CONTROL, WORKER][..], &[WORKER]] {
        let fixture = Fixture::new();
        {
            let mut state = fixture.state.borrow_mut();
            for name in stopped {
                state.powers.insert(name, false);
            }
        }
        let members = fixture.state.borrow().ids.clone();
        let request = BootstrapRequest::default();
        let mismatch = init(
            &fixture,
            tmp.path(),
            &request,
            &mut Broker::available(),
            &mut Services::default(),
        )?;
        mismatch.assert_stopped_at(Phase::Kind, PhaseResult::Failed);
        let error = mismatch
            .result
            .err()
            .ok_or_else(|| unavailable("a missing mount must refuse"))?;
        assert_eq!(error.code(), ErrorCode::Target);
        let mount = tmp.path().join("mounted").display().to_string();
        assert!(error.to_string().contains(&mount), "{error}");
        assert_eq!(fixture.writes(), [] as [String; 0]);

        fixture.state.borrow_mut().mount = Some(mount);
        init(
            &fixture,
            tmp.path(),
            &request,
            &mut Broker::available(),
            &mut Services::default(),
        )?
        .result?;
        let writes = fixture.writes();
        let starts: Vec<_> = stopped.iter().map(|name| format!("start {name}")).collect();
        assert_eq!(writes.get(..stopped.len()), Some(starts.as_slice()));
        assert!(!writes.iter().any(|write| write.starts_with("kind create")));
        assert_eq!(fixture.state.borrow().ids, members);
    }
    Ok(())
}

#[test]
#[trace("FR-066-AC-4")]
fn each_readiness_deadline_names_its_stage_and_skips_later_work()
-> Result<(), Box<dyn std::error::Error>> {
    for (inject, phase, diagnostic) in [
        (
            (|state| state.ready_reply = ReadyReply::NeverReady) as fn(&mut State),
            Phase::Kind,
            "Kubernetes API did not become ready",
        ),
        (
            |state| state.webhook_down = Some("kind: ClusterIssuer"),
            Phase::CertManager,
            "cert-manager webhook did not become ready",
        ),
        (
            |state| state.webhook_down = Some("kind: Ingress"),
            Phase::IngressTls,
            "ingress admission webhook did not become ready",
        ),
        (
            |state| state.withhold_issuance = true,
            Phase::WaitCertificates,
            "ix-dev-wildcard-cert, ix-tls",
        ),
    ] {
        let tmp = TempDir::new()?;
        let fixture = fresh();
        inject(&mut fixture.state.borrow_mut());
        let mut services = Services::default();
        let run = init(
            &fixture,
            tmp.path(),
            &BootstrapRequest::default(),
            &mut Broker::available(),
            &mut services,
        )?;
        run.assert_stopped_at(phase, PhaseResult::Failed);
        let error = run
            .result
            .err()
            .ok_or_else(|| unavailable("a deadline must fail init"))?;
        assert_eq!(error.code(), ErrorCode::Timeout);
        assert!(error.to_string().contains(diagnostic), "{error}");
        assert!(!fixture.writes().contains(&"apply access".to_owned()));
        assert_eq!(services.calls, ["preflight"]);
    }
    Ok(())
}

#[test]
#[trace("FR-066-AC-2", "FR-066-AC-4")]
fn interrupted_write_is_reported_and_its_outcome_is_read_on_retry()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = fresh();
    fixture.state.borrow_mut().cancel_after_leaf = true;
    let mut services = Services::default();
    let request = BootstrapRequest::default();
    let run = init(
        &fixture,
        tmp.path(),
        &request,
        &mut Broker::available(),
        &mut services,
    )?;
    run.assert_stopped_at(Phase::Wildcard, PhaseResult::Interrupted);
    assert_eq!(
        run.result.err().map(|error| error.code()),
        Some(ErrorCode::Interrupted)
    );
    assert_eq!(services.calls, ["preflight"]);
    assert!(fixture.state.borrow().leaves.contains_key(WILDCARD));
    let retained = fixture.state.borrow().ids.clone();
    {
        let mut state = fixture.state.borrow_mut();
        state.cancelled = false;
        state.cancel_after_leaf = false;
        state.calls.clear();
    }
    init(
        &fixture,
        tmp.path(),
        &request,
        &mut Broker::available(),
        &mut services,
    )?
    .result?;
    let state = fixture.state.borrow();
    let position = |text: &str| state.calls.iter().position(|call| call.contains(text));
    let observed = position("get certificate ix-dev-wildcard-cert");
    assert!(observed.is_some());
    assert!(observed > position("get clusters"));
    assert_eq!(state.ids, retained);
    assert_eq!(
        state
            .writes
            .iter()
            .filter(|write| *write == "kind create example")
            .count(),
        1
    );
    Ok(())
}

#[test]
#[trace("FR-066-AC-5")]
fn init_applies_narrow_access_and_only_reports_dns_guidance()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = fresh();
    let report = init(
        &fixture,
        tmp.path(),
        &BootstrapRequest::default(),
        &mut Broker::available(),
        &mut Services::default(),
    )?
    .result?;
    assert_eq!(
        report.node_ip.map(|ip| ip.to_string()).as_deref(),
        Some("172.20.0.2")
    );
    let state = fixture.state.borrow();
    let resources = yaml_serde::Deserializer::from_slice(&state.access)
        .map(Value::deserialize)
        .collect::<Result<Vec<_>, _>>()?;
    let only = |kind: &str| {
        let mut found = resources
            .iter()
            .filter(|resource| resource.get("kind").and_then(Value::as_str) == Some(kind));
        found.next().filter(|_| found.next().is_none())
    };
    let role = only("Role").ok_or("expected one Role")?;
    assert_eq!(role.pointer("/metadata/namespace"), Some(&json!("system")));
    assert_eq!(
        role.get("rules"),
        Some(&json!([{
            "apiGroups": [""], "resources": ["secrets"],
            "resourceNames": ["admin-bootstrap"], "verbs": ["delete"],
        }]))
    );
    let binding = only("RoleBinding").ok_or("expected one RoleBinding")?;
    assert_eq!(
        binding.pointer("/metadata/namespace"),
        Some(&json!("system"))
    );
    assert_eq!(
        binding.get("subjects"),
        Some(&json!([{"kind": "ServiceAccount", "name": "identity", "namespace": "auth"}]))
    );
    assert_eq!(
        binding.pointer("/roleRef/name"),
        role.pointer("/metadata/name")
    );
    let policy = only("NetworkPolicy").ok_or("expected one NetworkPolicy")?;
    assert_eq!(
        policy.pointer("/metadata/namespace"),
        Some(&json!("system"))
    );
    assert_eq!(
        policy.get("spec"),
        Some(&json!({"podSelector": {}, "policyTypes": ["Ingress"], "ingress": []}))
    );
    assert!(!resources.iter().any(|resource| {
        resource
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind.starts_with("ClusterRole"))
    }));

    // The only host entries are the admitted mount, the cluster's own data directory and the
    // invocation lock. The fixture refuses any provider command outside kind, Docker and
    // Kubernetes reads and applies.
    let mut entries = fs::read_dir(tmp.path())?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort();
    assert_eq!(entries, ["fixture-daemon.example.lock", "mounted", "own"]);
    assert_eq!(fs::read_dir(tmp.path().join("mounted"))?.count(), 0);
    Ok(())
}

#[test]
#[trace("FR-053-AC-1", "FR-053-AC-2", "FR-067-AC-3", "FR-067-AC-4")]
fn failed_provider_stages_stop_init_and_retry_in_order() -> Result<(), Box<dyn std::error::Error>> {
    let request = BootstrapRequest::default();
    for (stage, phase, attempted) in [
        ("deploy", Phase::Releases, &["preflight", "deploy"][..]),
        (
            "identity",
            Phase::Identity,
            &["preflight", "deploy", "identity"],
        ),
        (
            "seed",
            Phase::Administrator,
            &["preflight", "deploy", "identity", "seed"],
        ),
    ] {
        let tmp = TempDir::new()?;
        let fixture = fresh();
        let mut services = Services::refusing(stage);
        let run = init(
            &fixture,
            tmp.path(),
            &request,
            &mut Broker::available(),
            &mut services,
        )?;
        run.assert_stopped_at(phase, PhaseResult::Failed);
        let error = run
            .result
            .err()
            .ok_or_else(|| unavailable("a refused stage must fail init"))?;
        assert_eq!(
            error.to_string(),
            format!("fixture {stage} needs explicit recovery")
        );
        assert_eq!(services.calls, attempted);

        let mut retry = Services::default();
        init(
            &fixture,
            tmp.path(),
            &request,
            &mut Broker::available(),
            &mut retry,
        )?
        .result?;
        assert_eq!(retry.calls, ["preflight", "deploy", "identity", "seed"]);
        assert_eq!(
            fixture
                .writes()
                .iter()
                .filter(|write| *write == "kind create example")
                .count(),
            1
        );
    }
    Ok(())
}

#[test]
#[trace("FR-053-AC-2", "FR-067-AC-2")]
fn forced_credential_is_requested_once_and_bound_to_deployment()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = fresh();
    let mut broker = Broker::available();
    let mut services = Services::default();
    let request = BootstrapRequest {
        reconfigure_credentials: true,
        ..BootstrapRequest::default()
    };
    for invocation in 1..=2 {
        init(&fixture, tmp.path(), &request, &mut broker, &mut services)?.result?;
        assert_eq!(broker.forced, vec![true; invocation]);
        assert_eq!(
            services.credentials.last(),
            Some(&Some(Reference(invocation)))
        );
    }
    Ok(())
}

#[test]
#[trace("FR-067-AC-1", "FR-067-AC-2")]
fn refused_credentials_or_deployment_preflight_make_no_changes()
-> Result<(), Box<dyn std::error::Error>> {
    for (refusal, attempted) in [
        (Some(ErrorCode::Interrupted), &[][..]),
        (Some(ErrorCode::Unavailable), &[]),
        (None, &["preflight"]),
    ] {
        let tmp = TempDir::new()?;
        let fixture = fresh();
        let mut broker = refusal.map_or_else(Broker::available, Broker::refusing);
        let mut services = Services::refusing("preflight");
        let run = init(
            &fixture,
            tmp.path(),
            &BootstrapRequest {
                reconfigure_credentials: true,
                ..BootstrapRequest::default()
            },
            &mut broker,
            &mut services,
        )?;
        run.assert_stopped_at(
            Phase::Preflight,
            if refusal == Some(ErrorCode::Interrupted) {
                PhaseResult::Interrupted
            } else {
                PhaseResult::Failed
            },
        );
        assert_eq!(
            run.result.err().map(|error| error.code()),
            Some(refusal.unwrap_or(ErrorCode::Failed))
        );
        assert_eq!(services.calls, attempted);
        assert_eq!(broker.forced, [true]);
        assert_eq!(fixture.writes(), [] as [String; 0]);
        assert!(!tmp.path().join("mounted").exists());
    }
    Ok(())
}

/// Run init with an apply that fails with `text`, and return the diagnostic.
fn refused_apply(source: Option<&str>, text: &str) -> Result<String, Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let fixture = fresh();
    fixture.state.borrow_mut().apply_error = Some(text.to_owned());
    let mut config = bootstrap_config(tmp.path())?;
    if let Some(manifest) = source {
        let path = tmp.path().join("cert-manager.yaml");
        fs::write(&path, manifest)?;
        config.cert_manager = ManifestSource::admitted_local(path);
    }
    let error = fixture
        .cluster(tmp.path())?
        .init(
            &BootstrapRequest::default(),
            &config,
            BootstrapCapabilities {
                credentials: &mut Broker::available(),
                services: &mut Services::default(),
            },
            |_| {},
        )
        .err()
        .ok_or("a refused apply must fail init")?;
    assert_eq!(error.code(), ErrorCode::Provider);
    Ok(error.to_string())
}

#[test]
#[trace("FR-065-AC-6")]
fn a_failed_apply_reports_the_redacted_text_of_kubectl() -> Result<(), Box<dyn std::error::Error>> {
    let download = "error: unable to read URL \"https://github.com/cert-manager/cert-manager/releases/download/v1.14.5/cert-manager.yaml\", server reported 504 Gateway Timeout, status code=504";
    assert_eq!(
        refused_apply(None, &format!("{download}\n"))?,
        format!("Kubernetes request failed (status 1): {download}")
    );

    // "aHVudGVyMjI=" is the base64 form of "hunter22", and "cGxhaW4vdmFsdWU=" of "plain/value".
    let manifest = "kind: ConfigMap\ndata: {mode: visible-setting}\n---\nkind: List\nitems:\n- kind: Secret\n  data: {k: aHVudGVyMjI=}\n  stringData: {p: plain/value}\n";
    let refusal = refused_apply(
        Some(manifest),
        "Warning: visible-setting \u{1b}[31mis old\n\
         rejected hunter22 aHVudGVyMjI= plain/value plain\\/value plain%2Fvalue cGxhaW4vdmFsdWU=\n\
         principal test-admin is known\n\
         {\"data\":{\"other\":\"live-object\"}}\n\
         Object: &{map[data:map[tls.key:live-object]]}\n\
         Authorization: Bearer unknown-token\n\
         Get \"https://robot:unknown-pass@charts.example.test/a?sig=unknown-sig\": EOF\n",
    )?;
    assert_eq!(
        refusal,
        "Kubernetes request failed (status 1): Warning: visible-setting [31mis old \
         rejected [redacted] [redacted] [redacted] [redacted] [redacted] [redacted] \
         principal [redacted] is known [redacted] [redacted] Authorization:[redacted] \
         Get \"https://[redacted]@charts.example.test/a?[redacted]\": EOF"
    );

    let long = refused_apply(None, &format!("{} the cause", "é".repeat(3000)))?;
    let text = long
        .strip_prefix("Kubernetes request failed (status 1): ...")
        .ok_or("a shortened text")?;
    assert!(text.ends_with("é the cause"));
    assert_eq!(text.chars().count(), 2048);

    // The values of this manifest are unknown, so the text could hold one.
    assert_eq!(
        refused_apply(Some("kind: Secret\nstringData: {p: unknown"), "bad unknown")?,
        "Kubernetes request failed (status 1)."
    );
    Ok(())
}
