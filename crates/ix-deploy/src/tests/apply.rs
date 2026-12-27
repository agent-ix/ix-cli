// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Apply state machine, recovery and guarded-write evidence with synthetic providers.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io;
use std::num::NonZeroUsize;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use ix_cluster::{ReleaseDegraded, ReleaseState, ReleaseUnknown};
use ix_marketplace::ArtifactDigest;
use ix_secrets::SecretValue;
use ix_trace_rs::trace;
use tempfile::TempDir;

use super::images::sha256;
use super::*;

type Log = Arc<Mutex<Vec<String>>>;

fn record(log: &Log, entry: String) {
    log.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(entry);
}

const BOUND_MAKEFILE: &str =
    "build:\nkind-load:\n\tkind load docker-image x --name $(IX_KIND_CLUSTER_NAME)\n";

fn failure(code: DeployErrorCode) -> DeployError {
    DeployError::new(code, format!("provider echoed {SENTINEL}"))
}

/// Two bound kind nodes whose import replies are always lost.
struct Nodes {
    images: BTreeMap<String, NodeImage>,
    unreadable: Option<String>,
    log: Log,
}

impl LocalImageRuntime for Nodes {
    fn nodes(&mut self) -> Result<BTreeSet<String>, DeployError> {
        Ok(self.images.keys().cloned().collect())
    }

    fn observe(&mut self, node: &str) -> Result<NodeImage, DeployError> {
        if self.unreadable.as_deref() == Some(node) {
            return Err(failure(DeployErrorCode::Unavailable));
        }
        self.images
            .get(node)
            .cloned()
            .ok_or_else(|| failure(DeployErrorCode::Invalid))
    }

    fn import(&mut self, node: &str, image: &ArtifactDigest) -> Result<(), DeployError> {
        record(&self.log, format!("load {node}"));
        self.images
            .insert(node.to_owned(), NodeImage::Present(image.clone()));
        Err(failure(DeployErrorCode::Indeterminate))
    }
}

/// Workloads that need a restart and become ready, unless a name is overridden.
struct Workloads {
    states: Mutex<BTreeMap<String, WorkloadObservation>>,
    log: Log,
}

impl Workloads {
    fn set(&self, name: &str, restart: RestartEvidence, readiness: Readiness) {
        self.states
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), WorkloadObservation { restart, readiness });
    }
}

impl WorkloadRuntime for Workloads {
    fn observe(&self, workload: &ObjectKey) -> Result<WorkloadObservation, DeployError> {
        Ok(self
            .states
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(workload.name())
            .copied()
            .unwrap_or(WorkloadObservation {
                restart: RestartEvidence::Missing,
                readiness: Readiness::Ready,
            }))
    }

    fn restart(&self, workload: &ObjectKey) -> Result<(), DeployError> {
        record(&self.log, format!("restart {}", workload.name()));
        self.set(workload.name(), RestartEvidence::Complete, Readiness::Ready);
        Err(failure(DeployErrorCode::Indeterminate))
    }
}

struct LostReply {
    release: &'static str,
    code: DeployErrorCode,
    commits: bool,
    degraded: Option<ReleaseDegraded>,
}

const PENDING: Option<ReleaseDegraded> = Some(ReleaseDegraded::WorkloadPending);

struct Session {
    /// Whether the platform can run a guarded Helm command.
    supported: bool,
    guarded: bool,
    releases: BTreeMap<ReleaseKey, ReleaseObservation>,
    reply: Option<LostReply>,
    nodes: Nodes,
    image: ArtifactDigest,
    change: ImageChange,
    workloads: Workloads,
    watches: usize,
    /// Whether the release cannot be read after a Helm command.
    unreadable: bool,
    /// Secret names that no declared source can supply.
    unresolved: BTreeSet<String>,
    /// Final reports in the order received.
    finished: Vec<(ReleaseKey, Outcome)>,
    log: Log,
}

impl Session {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let log = Log::default();
        Ok(Self {
            supported: true,
            guarded: true,
            releases: BTreeMap::new(),
            reply: None,
            nodes: Nodes {
                images: BTreeMap::from([
                    ("first".to_owned(), NodeImage::Absent),
                    ("second".to_owned(), NodeImage::Absent),
                ]),
                unreadable: None,
                log: log.clone(),
            },
            image: sha256(b"built image")?,
            change: ImageChange::Changed,
            workloads: Workloads {
                states: Mutex::default(),
                log: log.clone(),
            },
            watches: 0,
            unreadable: false,
            unresolved: BTreeSet::new(),
            finished: Vec::new(),
            log,
        })
    }

    fn deployed(&mut self, release: &DesiredRelease, revision: u64, ready: bool) -> Test {
        self.releases.insert(
            release.key().clone(),
            ReleaseObservation::Deployed {
                revision,
                intent: Some(release.intent()?),
                degraded: if ready { None } else { PENDING },
            },
        );
        Ok(())
    }

    fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut self.log.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl ApplySession for Session {
    fn context(&self) -> &'static str {
        "guarded-context"
    }

    fn apply_available(&self) -> Result<(), DeployError> {
        if self.supported {
            Ok(())
        } else {
            Err(failure(DeployErrorCode::Unavailable))
        }
    }

    fn finished(&mut self, report: &ApplyReport) {
        self.finished.push((report.key.clone(), report.outcome));
    }

    fn preflight(
        &mut self,
        plan: &Plan,
    ) -> Result<BTreeMap<ReleaseKey, ReleaseState>, DeployError> {
        if !self.guarded {
            return Err(failure(DeployErrorCode::Unavailable));
        }
        states(self, plan)
    }

    fn credential_available(
        &mut self,
        requirement: &CredentialRequirement,
    ) -> Result<bool, DeployError> {
        let name = requirement.secret.name();
        record(&self.log, format!("lookup {name} {}", requirement.key));
        Ok(!self.unresolved.contains(name))
    }

    fn observe(&mut self, release: &DesiredRelease) -> Result<ReleaseObservation, DeployError> {
        let dispatched = format!("helm {}", release.key().name().as_str());
        if self.unreadable
            && self
                .log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&dispatched)
        {
            return Err(failure(DeployErrorCode::Unavailable));
        }
        Ok(self
            .releases
            .get(release.key())
            .copied()
            .unwrap_or(ReleaseObservation::Absent))
    }

    fn prepare_image(&mut self, release: &DesiredRelease) -> Result<PreparedImage, DeployError> {
        record(
            &self.log,
            format!("build {}", release.key().name().as_str()),
        );
        let members = self.nodes.nodes()?;
        Ok(PreparedImage {
            change: self.change,
            nodes: reconcile_local_image(&mut self.nodes, &members, &self.image)?,
        })
    }

    fn dispatch(
        &mut self,
        release: &DesiredRelease,
        _: Change,
        _: ReleaseObservation,
        command: &HelmUpgrade,
    ) -> Result<(), DeployError> {
        let flags = command
            .args()
            .iter()
            .map(|arg| arg.to_str().unwrap_or_default())
            .collect::<Vec<_>>();
        assert!(accepted(&flags), "{flags:?}");
        let has = |value: &str| command.args().contains(&OsString::from(value));
        assert!(has("upgrade") && has("--install") && has("--skip-crds"));
        assert!(!has("--atomic") && !has("--wait") && !has("--take-ownership"));
        let name = release.key().name().as_str();
        record(&self.log, format!("helm {name}"));
        let lost = self.reply.as_ref().filter(|reply| reply.release == name);
        if lost.is_none_or(|reply| reply.commits) {
            self.releases.insert(
                release.key().clone(),
                ReleaseObservation::Deployed {
                    revision: 1,
                    intent: Some(release.intent()?),
                    degraded: lost.map_or(PENDING, |reply| reply.degraded),
                },
            );
        }
        lost.map_or(Ok(()), |reply| Err(failure(reply.code)))
    }

    fn finish(
        &mut self,
        release: &DesiredRelease,
        revision: u64,
        _: ImageChange,
    ) -> Result<Vec<WorkloadReport>, DeployError> {
        self.watches += 1;
        let scope = release
            .scope()
            .ok_or_else(|| failure(DeployErrorCode::Invalid))?;
        let reports = reconcile_workloads(
            &self.workloads,
            scope,
            release.requires_local_build(),
            NonZeroUsize::MIN,
        );
        self.releases.insert(
            release.key().clone(),
            ReleaseObservation::Deployed {
                revision,
                intent: Some(release.intent()?),
                degraded: reports
                    .iter()
                    .any(|report| report.state != WorkloadState::Ready)
                    .then_some(ReleaseDegraded::WorkloadFailed),
            },
        );
        Ok(reports)
    }
}

/// The state of every planned release, from the same observation that an attempt uses.
fn states(
    session: &mut impl ApplySession,
    plan: &Plan,
) -> Result<BTreeMap<ReleaseKey, ReleaseState>, DeployError> {
    plan.releases()
        .iter()
        .map(|release| {
            let state = session.observe(release)?.state(release.intent()?);
            Ok((release.key().clone(), state))
        })
        .collect()
}

fn outcomes(reports: &[ApplyReport]) -> Vec<Outcome> {
    reports.iter().map(|report| report.outcome).collect()
}

/// Every structured field that decides an outcome also appears in the terminal text.
fn assert_reports_agree(reports: &[ApplyReport]) -> Test {
    for report in reports {
        let terminal = report.to_string();
        let record = serde_json::to_value(report)?;
        assert!(!terminal.contains(SENTINEL) && !record.to_string().contains(SENTINEL));
        for pointer in ["/outcome", "/stage", "/diagnostic", "/key/name"] {
            if let Some(value) = record.pointer(pointer).and_then(serde_json::Value::as_str) {
                assert!(terminal.contains(value), "{pointer}: {terminal}");
            }
        }
        assert!(
            terminal.contains(&format!("release {}", report.state)),
            "{terminal}"
        );
        for (rows, name) in [("nodes", "/node"), ("workloads", "/workload/name")] {
            for row in record
                .get(rows)
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
            {
                let text = |pointer| {
                    row.pointer(pointer)
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("absent field")
                };
                let mut expected = format!("{}: {}", text(name), text("/state"));
                if let Some(child) = row.pointer("/child").and_then(serde_json::Value::as_str) {
                    expected = format!("{expected} in {child}");
                }
                assert!(terminal.contains(&expected), "{expected}: {terminal}");
            }
        }
        assert_eq!(
            terminal.contains("Helm not started"),
            record.get("helm_started") == Some(&false.into())
        );
    }
    Ok(())
}

#[test]
#[trace("FR-109-AC-2", "FR-110-AC-1", "FR-110-AC-2", "FR-111-AC-1")]
fn apply_recovers_a_lost_helm_reply_without_a_duplicate_upgrade() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "one")?;
    project(root.path(), "two")?;
    let plan = source(root.path(), &["one", "two"], None)?;
    let mut session = Session::new()?;
    assert_eq!(
        code(plan.apply(&mut session, false)),
        Some(DeployErrorCode::Unavailable),
        "an unrendered plan has no classified effects"
    );
    let plan = rendered(plan, RenderMode::Install)?;
    session.guarded = false;
    assert_eq!(
        code(plan.apply(&mut session, false)),
        Some(DeployErrorCode::Unavailable)
    );
    assert_eq!(session.take_log(), [] as [String; 0]);

    session.guarded = true;
    session.reply = Some(LostReply {
        release: "one",
        code: DeployErrorCode::Indeterminate,
        commits: true,
        degraded: PENDING,
    });
    let reports = plan.apply(&mut session, true)?;
    assert_eq!(outcomes(&reports), [Outcome::Converged; 2]);
    assert_eq!(reports.first().and_then(|report| report.revision), Some(1));
    let retry = plan.apply(&mut session, true)?;
    assert_eq!(outcomes(&retry), [Outcome::Unchanged; 2]);
    assert_eq!(session.take_log(), ["helm one", "helm two"]);
    Ok(())
}

#[test]
#[trace("FR-111-AC-1", "FR-113-AC-2", "FR-054-AC-3")]
fn a_failed_release_blocks_its_dependent_and_keeps_committed_siblings() -> Test {
    let root = TempDir::new()?;
    for name in ["committed", "producer", "consumer", "independent"] {
        project(root.path(), name)?;
    }
    write(
        &root.path().join("dev/producer/helm/ix-local.secrets.yaml"),
        "secrets:\n  - name: supplied\n    keys:\n      - secretKey: value\n        generate: uuidV4\n",
    )?;
    write(
        &root.path().join("dev/consumer/helm/ix-local.secrets.yaml"),
        "secrets:\n  - name: demanded\n    keys:\n      - secretKey: use\n        valueFrom:\n          secretKeyRef:\n            namespace: apps\n            name: supplied\n            key: value\n",
    )?;
    for (keep_going, last, expected) in [
        (
            false,
            Outcome::Unstarted,
            &["helm committed", "helm producer"][..],
        ),
        (
            true,
            Outcome::Converged,
            &["helm committed", "helm producer", "helm independent"][..],
        ),
    ] {
        let plan = rendered(
            source(
                root.path(),
                &["committed", "producer", "consumer", "independent"],
                None,
            )?,
            RenderMode::Install,
        )?;
        let mut session = Session::new()?;
        session.reply = Some(LostReply {
            release: "producer",
            code: DeployErrorCode::Provider,
            commits: false,
            degraded: PENDING,
        });
        let reports = plan.apply(&mut session, keep_going)?;
        assert_eq!(
            outcomes(&reports),
            [Outcome::Converged, Outcome::Failed, Outcome::Blocked, last]
        );
        assert_eq!(session.take_log(), expected);
        assert_reports_agree(&reports)?;
    }
    Ok(())
}

#[test]
#[trace("FR-109-AC-3", "FR-110-AC-2", "FR-111-AC-3")]
fn an_uncommitted_revision_does_not_resolve_a_lost_or_canceled_dispatch() -> Test {
    let root = TempDir::new()?;
    for name in ["earlier", "uncertain", "later"] {
        project(root.path(), name)?;
    }
    for (lost, before, last) in [
        (
            DeployErrorCode::Interrupted,
            ReleaseObservation::Absent,
            Outcome::Unstarted,
        ),
        (
            DeployErrorCode::Indeterminate,
            ReleaseObservation::Failed,
            Outcome::Converged,
        ),
    ] {
        let plan = source(root.path(), &["earlier", "uncertain", "later"], None)?;
        let mode = if matches!(before, ReleaseObservation::Failed) {
            RenderMode::Upgrade
        } else {
            RenderMode::Install
        };
        let plan = rendered(plan, mode)?;
        let mut session = Session::new()?;
        for release in plan.releases() {
            session.releases.insert(release.key().clone(), before);
        }
        session.reply = Some(LostReply {
            release: "uncertain",
            code: lost,
            commits: false,
            degraded: PENDING,
        });
        let reports = plan.apply(&mut session, true)?;
        assert_eq!(
            outcomes(&reports),
            [Outcome::Converged, Outcome::Indeterminate, last]
        );
        let uncertain = reports
            .get(1)
            .ok_or_else(|| io::Error::other("missing report"))?;
        assert_eq!(uncertain.stage, Stage::Helm);
        assert_eq!(uncertain.diagnostic, Some(lost.as_str()));
        assert!(uncertain.helm_started);
        assert_reports_agree(&reports)?;

        // The retry reads provider state again before it repeats any effect.
        session.take_log();
        session.reply = None;
        let retry = plan.apply(&mut session, true)?;
        assert_eq!(
            retry.first().map(|row| row.outcome),
            Some(Outcome::Unchanged)
        );
        assert!(
            session
                .take_log()
                .starts_with(&["helm uncertain".to_owned()])
        );
    }
    Ok(())
}

#[test]
#[trace("FR-109-AC-3", "FR-110-AC-5")]
fn an_interrupted_commit_converges_only_when_no_restart_is_owed() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    write(&root.path().join("dev/demo/Makefile"), BOUND_MAKEFILE)?;
    for (change, expected) in [
        (ImageChange::Changed, Outcome::Indeterminate),
        (ImageChange::Unchanged, Outcome::Converged),
    ] {
        let plan = rendered(source(root.path(), &["demo"], None)?, RenderMode::Install)?;
        let mut session = Session::new()?;
        session.change = change;
        session.reply = Some(LostReply {
            release: "demo",
            code: DeployErrorCode::Interrupted,
            commits: true,
            degraded: None,
        });
        let reports = plan.apply(&mut session, true)?;
        assert_eq!(outcomes(&reports), [expected]);
        assert_eq!(session.watches, 0, "an interruption starts no more work");
    }
    Ok(())
}

#[test]
#[trace("FR-210-AC-4")]
fn the_state_after_a_lost_reply_is_the_next_observation() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let degraded = |reason| ReleaseState::Degraded { reason };
    let unreadable = ReleaseState::Unknown {
        reason: ReleaseUnknown::Unreadable,
    };
    for (commits, committed, readable, expected) in [
        (false, None, true, ReleaseState::Absent {}),
        (true, None, true, ReleaseState::Ready {}),
        (
            true,
            PENDING,
            true,
            degraded(ReleaseDegraded::WorkloadPending),
        ),
        (true, None, false, unreadable),
    ] {
        let plan = rendered(source(root.path(), &["demo"], None)?, RenderMode::Install)?;
        let mut session = Session::new()?;
        session.unreadable = !readable;
        session.reply = Some(LostReply {
            release: "demo",
            code: DeployErrorCode::Interrupted,
            commits,
            degraded: committed,
        });
        let reports = plan.apply(&mut session, true)?;
        assert_eq!(session.take_log(), ["helm demo"]);
        assert_eq!(
            reports.first().map(|report| report.state),
            Some(expected),
            "{reports:?}"
        );
        assert_reports_agree(&reports)?;
    }
    Ok(())
}

#[test]
#[trace("FR-160-AC-10")]
fn an_unsupported_platform_fails_every_release_before_a_lookup_or_effect() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "one")?;
    project(root.path(), "two")?;
    let plan = rendered(
        source(root.path(), &["one", "two"], None)?,
        RenderMode::Install,
    )?;
    let mut session = Session::new()?;
    session.supported = false;
    let reports = plan.apply(&mut session, true)?;
    assert_eq!(outcomes(&reports), [Outcome::Failed; 2]);
    for report in &reports {
        assert_eq!(report.diagnostic, Some("deploy_unavailable"));
        assert!(!report.helm_started);
    }
    let finished = reports
        .iter()
        .map(|report| (report.key.clone(), report.outcome))
        .collect::<Vec<_>>();
    assert_eq!(session.finished, finished);
    assert_eq!(session.take_log(), [] as [String; 0]);
    Ok(())
}

#[test]
#[trace("FR-109-AC-2")]
fn a_release_that_appeared_after_its_install_render_is_refused() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let plan = rendered(source(root.path(), &["demo"], None)?, RenderMode::Install)?;
    let mut session = Session::new()?;
    session.releases.insert(
        first(&plan)?.key().clone(),
        ReleaseObservation::Deployed {
            revision: 1,
            intent: Some(plan_with_tag(root.path(), "other")?),
            degraded: None,
        },
    );
    let reports = plan.apply(&mut session, false)?;
    assert_eq!(outcomes(&reports), [Outcome::Failed]);
    assert_eq!(
        reports.first().and_then(|report| report.diagnostic),
        Some("deploy_conflict")
    );
    assert_eq!(session.take_log(), [] as [String; 0]);
    Ok(())
}

fn plan_with_tag(root: &Path, tag: &str) -> Result<Intent, Box<dyn std::error::Error>> {
    let plan = planned(root, &["demo"], |_| ())?;
    let mut release = plan
        .releases
        .into_iter()
        .next()
        .ok_or_else(|| io::Error::other("no release"))?;
    release
        .settings
        .insert("global.imageTag".to_owned(), tag.to_owned());
    Ok(release.intent()?)
}

#[test]
#[trace("FR-106-AC-3", "FR-110-AC-4", "FR-110-AC-5", "FR-054-AC-3")]
fn source_apply_orders_build_load_helm_and_restart_on_the_bound_target() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    project(root.path(), "plain")?;
    let makefile = root.path().join("dev/demo/Makefile");
    write(
        &makefile,
        "build:\nkind-load:\n\tkind load docker-image x --name platform\n",
    )?;
    let unbound = rendered(
        source(root.path(), &["plain", "demo"], None)?,
        RenderMode::Install,
    )?;
    let mut session = Session::new()?;
    assert_eq!(
        code(unbound.apply(&mut session, true)),
        Some(DeployErrorCode::Unavailable)
    );
    assert_eq!(session.take_log(), [] as [String; 0]);

    write(&makefile, BOUND_MAKEFILE)?;
    let plan = rendered(
        source(root.path(), &["demo", "plain"], None)?,
        RenderMode::Install,
    )?;
    assert_eq!(
        outcomes(&plan.apply(&mut session, true)?),
        [Outcome::Converged; 2]
    );
    assert_eq!(
        session.take_log(),
        [
            "build demo",
            "load first",
            "load second",
            "helm demo",
            "restart demo",
            "helm plain"
        ]
    );

    // A second image under the same tag and values restarts without a Helm revision.
    session.image = sha256(b"second image")?;
    session.workloads.states = Mutex::default();
    let reports = plan.apply(&mut session, true)?;
    assert_eq!(outcomes(&reports), [Outcome::Converged, Outcome::Unchanged]);
    assert_eq!(
        session.take_log(),
        ["build demo", "load first", "load second", "restart demo"]
    );
    session.change = ImageChange::Unchanged;
    assert_eq!(
        outcomes(&plan.apply(&mut session, true)?),
        [Outcome::Unchanged; 2]
    );
    assert_eq!(session.take_log(), ["build demo"]);
    Ok(())
}

#[test]
#[trace("FR-110-AC-4", "FR-111-AC-4")]
fn a_partial_node_load_reports_each_node_and_leaves_helm_unstarted() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "earlier")?;
    project(root.path(), "demo")?;
    write(&root.path().join("dev/demo/Makefile"), BOUND_MAKEFILE)?;
    let plan = rendered(
        source(root.path(), &["earlier", "demo"], None)?,
        RenderMode::Install,
    )?;
    let mut session = Session::new()?;
    let image = NodeImage::Present(session.image.clone());
    session.nodes.images.insert("first".to_owned(), image);
    session.nodes.unreadable = Some("second".to_owned());
    let reports = plan.apply(&mut session, true)?;
    assert_eq!(
        outcomes(&reports),
        [Outcome::Converged, Outcome::Indeterminate]
    );
    let partial = reports
        .get(1)
        .ok_or_else(|| io::Error::other("missing report"))?;
    assert_eq!(partial.stage, Stage::BuildLoad);
    assert!(!partial.helm_started);
    assert_eq!(
        partial
            .nodes
            .iter()
            .map(|report| (report.node.as_str(), report.state))
            .collect::<Vec<_>>(),
        [
            ("first", NodeLoad::Verified),
            ("second", NodeLoad::Indeterminate)
        ]
    );
    assert_reports_agree(&reports)?;
    assert_eq!(session.take_log(), ["helm earlier", "build demo"]);

    // Once readable, only the node that lacks the exact image is loaded.
    session.nodes.unreadable = None;
    let retry = plan.apply(&mut session, true)?;
    assert_eq!(outcomes(&retry), [Outcome::Unchanged, Outcome::Converged]);
    assert_eq!(
        session.take_log(),
        ["build demo", "load second", "helm demo", "restart demo"]
    );
    Ok(())
}

#[test]
#[trace("FR-110-AC-3")]
fn a_partial_restart_resumes_only_missing_work_and_keeps_generated_keys() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    write(&root.path().join("dev/demo/Makefile"), BOUND_MAKEFILE)?;
    write(
        &root.path().join("dev/demo/ix-local.secrets.yaml"),
        "secrets:\n  - name: demo\n    keys:\n      - secretKey: kept\n        generate: randomHex32\n      - secretKey: added\n        generate: uuidV4\n",
    )?;
    let plan = source(root.path(), &["demo"], None)?;
    let release = first(&plan)?;
    let contract = release
        .secret_contracts()
        .first()
        .ok_or_else(|| io::Error::other("no contract"))?;
    assert_eq!(
        contract
            .keys_to_generate(&BTreeSet::from(["kept".to_owned(), "foreign".to_owned()]))
            .collect::<Vec<_>>(),
        ["added"]
    );
    let render = ["ambiguous", "done", "missing"]
        .map(|name| deployment("demo", name))
        .concat();
    let scope = Helm::new(&Provider::rendering(render)).render(release, RenderMode::Install)?;
    let key = release.key().clone();
    let plan = plan.bind_renders(BTreeMap::from([(key, scope)]))?;
    let mut session = Session::new()?;
    session.deployed(first(&plan)?, 7, false)?;
    for (name, restart) in [
        ("ambiguous", RestartEvidence::Ambiguous),
        ("done", RestartEvidence::Complete),
    ] {
        session.workloads.set(name, restart, Readiness::Ready);
    }
    let reports = plan.apply(&mut session, false)?;
    assert_eq!(outcomes(&reports), [Outcome::Indeterminate]);
    let report = reports
        .first()
        .ok_or_else(|| io::Error::other("missing report"))?;
    assert_eq!(report.revision, Some(7));
    assert_eq!(
        report
            .workloads
            .iter()
            .map(|row| (row.workload.name(), row.state))
            .collect::<Vec<_>>(),
        [
            ("ambiguous", WorkloadState::Indeterminate),
            ("done", WorkloadState::Ready),
            ("missing", WorkloadState::Ready)
        ]
    );
    let log = session.take_log();
    assert_eq!(
        log.iter()
            .filter(|entry| !entry.starts_with("load") && !entry.starts_with("build"))
            .collect::<Vec<_>>(),
        ["restart missing"]
    );
    Ok(())
}

#[test]
#[trace("FR-107-AC-1", "FR-111-AC-2", "FR-054-AC-3")]
fn umbrella_children_report_under_one_committed_release() -> Test {
    let fixture = images::Umbrella::new()?;
    let plan = fixture.prepared()?;
    let mut session = Session::new()?;
    session
        .workloads
        .set("hidden", RestartEvidence::Complete, Readiness::Failed);
    let reports = plan.apply(&mut session, true)?;
    assert_eq!(session.take_log(), ["helm demo"]);
    assert_eq!(outcomes(&reports), [Outcome::Failed]);
    let report = reports
        .first()
        .ok_or_else(|| io::Error::other("missing report"))?;
    assert_eq!((report.stage, report.revision), (Stage::Readiness, Some(1)));
    assert_eq!(
        report
            .workloads
            .iter()
            .map(|row| (row.child.as_ref().map(ReleaseName::as_str), row.state))
            .collect::<Vec<_>>(),
        [
            (Some("hidden"), WorkloadState::Failed),
            (Some("worker"), WorkloadState::Ready)
        ]
    );
    assert_reports_agree(&reports)?;

    let mut session = Session::new()?;
    session.reply = Some(LostReply {
        release: "demo",
        code: DeployErrorCode::Provider,
        commits: false,
        degraded: PENDING,
    });
    let reports = plan.apply(&mut session, true)?;
    assert_eq!(outcomes(&reports), [Outcome::Failed]);
    assert_eq!(session.watches, 0);
    Ok(())
}

#[derive(Default)]
struct Progress {
    active: usize,
    peak: usize,
    slow_started: bool,
    siblings: usize,
}

/// Rollouts in which `slow` becomes ready only after every sibling was read.
#[derive(Default)]
struct Rollouts {
    progress: Mutex<Progress>,
    changed: Condvar,
}

impl WorkloadRuntime for Rollouts {
    fn observe(&self, workload: &ObjectKey) -> Result<WorkloadObservation, DeployError> {
        const SIBLINGS: usize = 4;
        let poisoned = || failure(DeployErrorCode::Provider);
        let slow = workload.name() == "slow";
        let mut progress = self.progress.lock().map_err(|_| poisoned())?;
        progress.active += 1;
        progress.peak = progress.peak.max(progress.active);
        progress.slow_started |= slow;
        self.changed.notify_all();
        let (mut progress, waited) = self
            .changed
            .wait_timeout_while(progress, Duration::from_secs(20), |progress| {
                if slow {
                    progress.siblings < SIBLINGS
                } else {
                    !progress.slow_started
                }
            })
            .map_err(|_| poisoned())?;
        progress.siblings += usize::from(!slow);
        progress.active -= 1;
        self.changed.notify_all();
        Ok(WorkloadObservation {
            restart: RestartEvidence::Complete,
            readiness: if waited.timed_out() {
                Readiness::Pending
            } else {
                Readiness::Ready
            },
        })
    }

    fn restart(&self, _: &ObjectKey) -> Result<(), DeployError> {
        Err(failure(DeployErrorCode::Invalid))
    }
}

#[test]
#[trace("FR-107-AC-1")]
fn a_slow_workload_uses_one_watcher_and_never_exceeds_the_bound() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let plan = source(root.path(), &["demo"], None)?;
    let names = ["slow", "one", "three", "two", "zero"];
    let render = names.map(|name| deployment("demo", name)).concat();
    let scope =
        Helm::new(&Provider::rendering(render)).render(first(&plan)?, RenderMode::Install)?;
    let rollouts = Rollouts::default();
    let watchers = NonZeroUsize::new(2).ok_or_else(|| io::Error::other("no watchers"))?;
    let reports = reconcile_workloads(&rollouts, &scope, false, watchers);
    assert_eq!(
        reports
            .iter()
            .map(|report| (report.workload.name(), report.state))
            .collect::<Vec<_>>(),
        ["one", "slow", "three", "two", "zero"].map(|name| (name, WorkloadState::Ready))
    );
    let progress = rollouts
        .progress
        .lock()
        .map_err(|_| io::Error::other("poisoned"))?;
    assert_eq!((progress.active, progress.peak), (0, 2));
    Ok(())
}

#[test]
#[trace("FR-113-AC-1")]
fn every_required_credential_is_checked_after_authority_and_before_any_write() -> Test {
    let root = TempDir::new()?;
    for name in ["one", "two"] {
        project(root.path(), name)?;
        write(
            &root
                .path()
                .join(format!("dev/{name}/helm/ix-local.secrets.yaml")),
            format!(
                "secrets:\n  - name: {name}-login\n    keys:\n      - secretKey: token\n        env: [FIRST, SECOND]\n      - secretKey: made\n        generate: uuidV4\n      - secretKey: optional\n        env: THIRD\n        required: false\n"
            ),
        )?;
    }
    let mut session = Session::new()?;

    // Invalid local input ends before a session exists. An unusable plan ends before a lookup.
    let site = root.path().join("config/values.d/two.yaml");
    write(&site, "[malformed]\n")?;
    let selected = || source(root.path(), &["one", "two"], None);
    assert_eq!(code(selected()), Some(DeployErrorCode::Invalid));
    fs::remove_file(site)?;
    assert_eq!(
        code(selected()?.apply(&mut session, true)),
        Some(DeployErrorCode::Unavailable)
    );
    assert_eq!(session.take_log(), [] as [String; 0]);

    // A stale receipt or another authority refusal ends the preflight before a lookup.
    let plan = rendered(selected()?, RenderMode::Install)?;
    session.guarded = false;
    assert_eq!(
        code(plan.apply(&mut session, true)),
        Some(DeployErrorCode::Unavailable)
    );
    assert_eq!(session.take_log(), [] as [String; 0]);

    session.guarded = true;
    session.unresolved.insert("two-login".to_owned());
    let error = plan
        .apply(&mut session, true)
        .err()
        .ok_or_else(|| io::Error::other("expected a refusal"))?;
    assert_eq!(error.code(), DeployErrorCode::Unavailable);
    assert!(error.to_string().contains("apps/two-login"));
    let lookups = ["lookup one-login token", "lookup two-login token"];
    assert_eq!(session.take_log(), lookups, "neither release is written");
    assert_eq!(
        plan.required_credentials()?
            .iter()
            .map(|required| required.environment.clone())
            .collect::<Vec<_>>(),
        [["FIRST", "SECOND"]; 2]
    );

    session.unresolved.clear();
    assert_eq!(
        outcomes(&plan.apply(&mut session, true)?),
        [Outcome::Converged; 2]
    );
    assert_eq!(
        session.take_log(),
        [&lookups[..], &["helm one", "helm two"]].concat()
    );
    Ok(())
}

struct Live {
    owner: Option<EffectOwner>,
    version: u32,
    failed_hook: bool,
}

/// A cluster whose only write path enforces the server-side precondition.
#[derive(Default)]
struct Api {
    objects: BTreeMap<ObjectKey, Live>,
    /// Stored keys of each Secret.
    secrets: BTreeMap<ObjectKey, BTreeMap<String, String>>,
    writes: Vec<(ObjectKey, EffectKind)>,
}

impl Api {
    fn version(live: &Live) -> Result<ObjectVersion, DeployError> {
        ObjectVersion::try_new(format!("uid-{}", live.version), live.version.to_string())
    }

    fn observe(&self, key: &ObjectKey) -> Result<ObjectObservation, DeployError> {
        self.objects
            .get(key)
            .map_or(Ok(ObjectObservation::Absent), |live| {
                Ok(ObjectObservation::Present {
                    owner: live.owner.clone(),
                    version: Self::version(live)?,
                    failed_hook: live.failed_hook,
                })
            })
    }
}

impl Api {
    /// Refuse a write whose precondition no longer matches the live object.
    fn hold(&self, key: &ObjectKey, expected: &WritePrecondition) -> Result<(), DeployError> {
        let live = self.objects.get(key);
        let holds = match expected {
            WritePrecondition::Absent => live.is_none(),
            WritePrecondition::Exact(version) => {
                live.map(Self::version).transpose()?.as_ref() == Some(version)
            }
        };
        if holds {
            Ok(())
        } else {
            Err(failure(DeployErrorCode::Conflict))
        }
    }

    /// Store a Secret as another writer or an earlier apply left it.
    fn store(
        &mut self,
        key: &ObjectKey,
        owner: Option<EffectOwner>,
        version: u32,
        values: &[(&str, &str)],
    ) {
        self.objects.insert(
            key.clone(),
            Live {
                owner,
                version,
                failed_hook: false,
            },
        );
        self.secrets.insert(
            key.clone(),
            values
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        );
    }
}

impl ConditionalApi for Api {
    fn write_secret(
        &mut self,
        key: &ObjectKey,
        kind: EffectKind,
        expected: &WritePrecondition,
        values: &BTreeMap<String, SecretValue>,
    ) -> Result<(), DeployError> {
        self.hold(key, expected)?;
        let stored = self.secrets.entry(key.clone()).or_default();
        for (name, value) in values {
            stored.insert(name.clone(), value.expose_secret().to_owned());
        }
        self.writes.push((key.clone(), kind));
        Ok(())
    }

    fn write(
        &mut self,
        key: &ObjectKey,
        kind: EffectKind,
        expected: &WritePrecondition,
        _: Option<&[u8]>,
    ) -> Result<(), DeployError> {
        self.hold(key, expected)?;
        if matches!(kind, EffectKind::Prune | EffectKind::DeleteFailedHook) {
            self.objects.remove(key);
        } else {
            self.objects.insert(
                key.clone(),
                Live {
                    owner: None,
                    version: 100,
                    failed_hook: false,
                },
            );
        }
        self.writes.push((key.clone(), kind));
        Ok(())
    }
}

type Request = (ObjectKey, EffectKind, Option<String>);

/// Session whose synthetic Helm child can reach the cluster only through admitted effects.
#[derive(Default)]
struct Guarded {
    api: Api,
    previous: Option<RenderScope>,
    admitted: BTreeMap<ReleaseKey, EffectSet>,
    requests: Vec<Request>,
    replace: Option<ObjectKey>,
    revision: Option<ReleaseObservation>,
    commands: Vec<Vec<OsString>>,
}

impl ApplySession for Guarded {
    fn context(&self) -> &'static str {
        "guarded-context"
    }

    fn preflight(
        &mut self,
        plan: &Plan,
    ) -> Result<BTreeMap<ReleaseKey, ReleaseState>, DeployError> {
        for release in plan.releases() {
            let scope = release
                .scope()
                .ok_or_else(|| failure(DeployErrorCode::Invalid))?;
            let observed = scope
                .objects()
                .chain(self.previous.iter().flat_map(RenderScope::objects))
                .map(|key| Ok((key.clone(), self.api.observe(key)?)))
                .collect::<Result<_, DeployError>>()?;
            let effects =
                plan_helm_effects(release.key(), scope, self.previous.as_ref(), &observed)?;
            self.admitted.insert(release.key().clone(), effects);
        }
        if let Some(live) = self
            .replace
            .as_ref()
            .and_then(|key| self.api.objects.get_mut(key))
        {
            live.version += 1;
        }
        states(self, plan)
    }

    fn observe(&mut self, _: &DesiredRelease) -> Result<ReleaseObservation, DeployError> {
        Ok(self.revision.unwrap_or(ReleaseObservation::Absent))
    }

    fn dispatch(
        &mut self,
        release: &DesiredRelease,
        _: Change,
        _: ReleaseObservation,
        command: &HelmUpgrade,
    ) -> Result<(), DeployError> {
        self.commands.push(command.args().to_vec());
        let effects = self
            .admitted
            .get_mut(release.key())
            .ok_or_else(|| failure(DeployErrorCode::Invalid))?;
        for (key, kind, body) in &self.requests {
            effects.dispatch(
                &mut self.api,
                key,
                *kind,
                body.as_deref().map(str::as_bytes),
            )?;
        }
        if !effects.is_complete() {
            return Err(failure(DeployErrorCode::Indeterminate));
        }
        self.revision = Some(ReleaseObservation::Deployed {
            revision: 2,
            intent: Some(release.intent()?),
            degraded: None,
        });
        Ok(())
    }

    fn finish(
        &mut self,
        _: &DesiredRelease,
        _: u64,
        _: ImageChange,
    ) -> Result<Vec<WorkloadReport>, DeployError> {
        Err(failure(DeployErrorCode::Invalid))
    }
}

/// Bind one exact render of the `demo` source release.
fn guarded_plan(
    root: &Path,
    render: &str,
    mode: RenderMode,
) -> Result<Plan, Box<dyn std::error::Error>> {
    let plan = source(root, &["demo"], None)?;
    let release = first(&plan)?;
    let scope = Helm::new(&Provider::rendering(render)).render(release, mode)?;
    let key = release.key().clone();
    Ok(plan.bind_renders(BTreeMap::from([(key, scope)]))?)
}

fn apps(api: &str, kind: &str, name: &str) -> Result<ObjectKey, Box<dyn std::error::Error>> {
    Ok(ObjectKey::try_new(
        api,
        kind,
        Namespace::try_new("apps")?,
        name,
    )?)
}

#[test]
#[trace("FR-112-AC-2", "FR-112-AC-5")]
fn guarded_helm_writes_only_the_admitted_object_payload_on_the_exact_target() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let body = object(
        "demo",
        "v1",
        "ConfigMap",
        "settings",
        "data:\n  mode: admitted\n",
    );
    let settings = apps("v1", "ConfigMap", "settings")?;
    let create =
        |key: &ObjectKey, body: &str| (key.clone(), EffectKind::Create, Some(body.to_owned()));

    let plan = guarded_plan(root.path(), &body, RenderMode::Install)?;
    let mut session = Guarded {
        requests: vec![create(&settings, &body)],
        ..Guarded::default()
    };
    assert_eq!(
        outcomes(&plan.apply(&mut session, false)?),
        [Outcome::Converged]
    );
    assert_eq!(session.api.writes, [(settings.clone(), EffectKind::Create)]);
    let command = session
        .commands
        .first()
        .ok_or_else(|| io::Error::other("no Helm call"))?;
    let chart = first(&plan)?.chart().as_os_str().to_owned();
    assert_eq!(command.get(3), Some(&chart));
    for pair in [
        ["--namespace", "apps"],
        ["--kube-context", "guarded-context"],
    ] {
        assert!(
            command
                .windows(2)
                .any(|found| found == pair.map(OsString::from)),
            "{pair:?}"
        );
    }

    let foreign = apps("v1", "Secret", "unlisted")?;
    let foreign_body = object("demo", "v1", "Secret", "unlisted", "");
    let altered = body.replace("admitted", "altered");
    for request in [
        create(&foreign, &foreign_body),
        create(&settings, &altered),
        (settings.clone(), EffectKind::Prune, None),
        (settings.clone(), EffectKind::Update, Some(body.clone())),
        (settings.clone(), EffectKind::Create, None),
    ] {
        let mut session = Guarded {
            requests: vec![request],
            ..Guarded::default()
        };
        let reports = plan.apply(&mut session, false)?;
        assert_eq!(outcomes(&reports), [Outcome::Failed]);
        assert_eq!(
            reports.first().and_then(|report| report.diagnostic),
            Some("deploy_conflict")
        );
        assert_eq!(session.api.writes, [] as [(ObjectKey, EffectKind); 0]);
    }

    // An existing object without verified ownership stops the plan before Helm.
    let mut session = Guarded::default();
    session.api.objects.insert(
        settings,
        Live {
            owner: None,
            version: 1,
            failed_hook: false,
        },
    );
    assert_eq!(
        code(plan.apply(&mut session, false)),
        Some(DeployErrorCode::Conflict)
    );
    assert!(session.commands.is_empty() && session.api.writes.is_empty());
    Ok(())
}

#[test]
#[trace("FR-112-AC-3", "FR-112-AC-4")]
fn whole_upgrade_admits_failed_hook_cleanup_and_prune_only_for_unchanged_owned_objects() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let hook_body = object(
        "demo",
        "batch/v1",
        "Job",
        "migrate",
        "  annotations:\n    helm.sh/hook: pre-upgrade\n",
    );
    let hook = apps("batch/v1", "Job", "migrate")?;
    let old = apps("v1", "ConfigMap", "old-config")?;
    let owner = EffectOwner::Release(ReleaseKey::new(
        ReleaseName::try_new("demo")?,
        Namespace::try_new("apps")?,
    ));
    let previous = |plan: &Plan| -> Result<_, Box<dyn std::error::Error>> {
        let text = object("demo", "v1", "ConfigMap", "old-config", "");
        Ok(Helm::new(&Provider::rendering(text)).render(first(plan)?, RenderMode::Upgrade)?)
    };
    let attempt = |hook_owner: Option<EffectOwner>, failed_hook, replace: Option<&ObjectKey>| {
        let plan = guarded_plan(root.path(), &hook_body, RenderMode::Upgrade)?;
        let mut session = Guarded {
            previous: Some(previous(&plan)?),
            requests: vec![
                (hook.clone(), EffectKind::DeleteFailedHook, None),
                (hook.clone(), EffectKind::Create, Some(hook_body.clone())),
                (old.clone(), EffectKind::Prune, None),
            ],
            replace: replace.cloned(),
            revision: Some(ReleaseObservation::Failed),
            ..Guarded::default()
        };
        for (key, owner, failed_hook) in [
            (&hook, hook_owner, failed_hook),
            (&old, Some(owner.clone()), false),
        ] {
            session.api.objects.insert(
                key.clone(),
                Live {
                    owner,
                    version: 1,
                    failed_hook,
                },
            );
        }
        let result = plan.apply(&mut session, false);
        Ok::<_, Box<dyn std::error::Error>>((result, session))
    };

    let (result, session) = attempt(Some(owner.clone()), true, None)?;
    assert_eq!(outcomes(&result?), [Outcome::Converged]);
    assert_eq!(session.api.writes.len(), 3);
    assert!(!session.api.objects.contains_key(&old));

    for (hook_owner, failed) in [(None, true), (Some(owner.clone()), false)] {
        let (result, session) = attempt(hook_owner, failed, None)?;
        assert_eq!(code(result), Some(DeployErrorCode::Conflict));
        assert!(session.api.writes.is_empty() && session.commands.is_empty());
    }
    for (replaced, admitted_before) in [(&hook, 0), (&old, 2)] {
        let (result, session) = attempt(Some(owner.clone()), true, Some(replaced))?;
        assert_eq!(outcomes(&result?), [Outcome::Failed]);
        assert_eq!(session.api.writes.len(), admitted_before);
        assert_eq!(
            session.api.objects.get(replaced).map(|live| live.version),
            Some(2),
            "the replacement survives"
        );
    }
    Ok(())
}

#[test]
#[trace("FR-113-AC-5")]
fn managed_secret_writes_keep_replacements_and_change_only_admitted_keys() -> Test {
    let owner = EffectOwner::Release(ReleaseKey::new(
        ReleaseName::try_new("demo")?,
        Namespace::try_new("apps")?,
    ));
    let key = apps("v1", "Secret", "demo-login")?;
    let destination = || SecretDestination {
        key: key.clone(),
        owner: owner.clone(),
        keys: BTreeMap::from([("token".to_owned(), "source".to_owned())]),
    };
    let planned = |api: &Api| {
        plan_secret_writes(
            vec![destination()],
            &BTreeMap::from([(key.clone(), api.observe(&key)?)]),
        )
    };
    let values = |name: &str| BTreeMap::from([(name.to_owned(), SecretValue::new("wanted"))]);
    let stored = |api: &Api| {
        api.secrets
            .get(&key)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect::<Vec<_>>()
    };
    let pairs = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect::<Vec<_>>()
    };
    let before = [("other", "kept"), ("token", "former")];

    // An unchanged owned Secret updates its admitted key and keeps the other one.
    let mut api = Api::default();
    api.store(&key, Some(owner.clone()), 1, &before);
    let mut writes = planned(&api)?;
    assert_eq!(
        code(writes.dispatch(&mut api, &key, &values("other"))),
        Some(DeployErrorCode::Conflict),
        "a key outside the admitted set never reaches the API"
    );
    assert!(api.writes.is_empty() && !writes.is_complete());
    writes.dispatch(&mut api, &key, &values("token"))?;
    assert!(writes.is_complete());
    assert_eq!(
        stored(&api),
        pairs(&[("other", "kept"), ("token", "wanted")])
    );
    assert_eq!(api.writes, [(key.clone(), EffectKind::Update)]);
    assert_eq!(
        code(writes.dispatch(&mut api, &key, &values("token"))),
        Some(DeployErrorCode::Conflict),
        "one admission allows one write"
    );

    // Equal values complete the Secret without a write.
    let mut writes = planned(&api)?;
    writes.dispatch(&mut api, &key, &BTreeMap::new())?;
    assert!(writes.is_complete());
    assert_eq!(api.writes.len(), 1);

    // A replacement after the observation survives, whether or not a Secret was there.
    for observed in [Some(&before[..]), None] {
        let mut api = Api::default();
        if let Some(values) = observed {
            api.store(&key, Some(owner.clone()), 1, values);
        }
        let mut writes = planned(&api)?;
        let replacement = [("token", "replacement")];
        api.store(&key, Some(owner.clone()), 2, &replacement);
        assert_eq!(
            code(writes.dispatch(&mut api, &key, &values("token"))),
            Some(DeployErrorCode::Conflict)
        );
        assert_eq!(stored(&api), pairs(&replacement));
        assert!(api.writes.is_empty() && !writes.is_complete());
    }

    // Create needs absence. An object without the admitted owner admits no write.
    let mut api = Api::default();
    planned(&api)?.dispatch(&mut api, &key, &values("token"))?;
    assert_eq!(api.writes, [(key.clone(), EffectKind::Create)]);
    api.store(&key, None, 3, &before);
    assert_eq!(code(planned(&api)), Some(DeployErrorCode::Conflict));
    assert_eq!(
        code(plan_secret_writes(vec![destination()], &BTreeMap::new())),
        Some(DeployErrorCode::Indeterminate)
    );
    Ok(())
}

#[test]
#[trace("FR-112-AC-3", "FR-112-AC-4", "FR-113-AC-4")]
fn namespace_secrets_and_failed_hook_permits_require_exact_owner_and_version() -> Test {
    let ns = Namespace::try_new("apps")?;
    let release = ReleaseKey::new(ReleaseName::try_new("demo")?, ns.clone());
    let owner = EffectOwner::Release(release);
    let hook = ObjectKey::try_new("batch/v1", "Job", ns.clone(), "demo-migrate")?;
    let original = ObjectVersion::try_new("owned-hook".to_owned(), "23".to_owned())?;
    let replaced = ObjectVersion::try_new("peer-hook".to_owned(), "24".to_owned())?;
    let failed = |live_owner, failed_hook| Effect {
        key: hook.clone(),
        kind: EffectKind::DeleteFailedHook,
        owner: owner.clone(),
        live_owner,
        precondition: WritePrecondition::Exact(original.clone()),
        failed_hook,
        content: None,
    };
    assert!(admit_effects(vec![failed(None, true)]).is_err());
    assert!(admit_effects(vec![failed(Some(owner.clone()), false)]).is_err());
    let create = Effect {
        key: hook.clone(),
        kind: EffectKind::Create,
        owner: owner.clone(),
        live_owner: None,
        precondition: WritePrecondition::Absent,
        failed_hook: false,
        content: None,
    };
    let mut permit = admit_effects(vec![failed(Some(owner.clone()), true), create])?;
    assert_eq!(permit.precondition(&hook, EffectKind::Create), None);
    assert_ne!(
        permit.precondition(&hook, EffectKind::DeleteFailedHook),
        Some(&WritePrecondition::Exact(replaced))
    );
    permit.confirm(&hook, EffectKind::DeleteFailedHook)?;
    assert_eq!(
        permit.precondition(&hook, EffectKind::Create),
        Some(&WritePrecondition::Absent)
    );
    let secret = ObjectKey::try_new("v1", "Secret", ns, "ghcr-creds")?;
    let pulls = SecretDestination {
        key: secret.clone(),
        owner: EffectOwner::Registry,
        keys: BTreeMap::from([(".dockerconfigjson".to_owned(), "registry-source".to_owned())]),
    };
    assert_eq!(
        admit_secrets(vec![pulls.clone(), pulls.clone()], &BTreeSet::new())?.len(),
        1
    );
    assert!(admit_secrets(vec![pulls.clone()], &BTreeSet::from([secret.clone()])).is_err());
    let wrong_writer = SecretDestination {
        owner,
        ..pulls.clone()
    };
    assert!(admit_secrets(vec![pulls, wrong_writer], &BTreeSet::new()).is_err());
    Ok(())
}
