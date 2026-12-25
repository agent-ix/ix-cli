// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Apply state machine, recovery and guarded-write evidence with synthetic providers.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io;
use std::rc::Rc;

use ix_marketplace::ArtifactDigest;
use ix_trace_rs::trace;
use tempfile::TempDir;

use super::images::sha256;
use super::*;

type Log = Rc<RefCell<Vec<String>>>;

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
        self.log.borrow_mut().push(format!("load {node}"));
        self.images
            .insert(node.to_owned(), NodeImage::Present(image.clone()));
        Err(failure(DeployErrorCode::Indeterminate))
    }
}

/// Workloads that need a restart and become ready, unless a name is overridden.
struct Workloads {
    states: BTreeMap<String, WorkloadObservation>,
    log: Log,
}

impl WorkloadRuntime for Workloads {
    fn observe(&mut self, workload: &ObjectKey) -> Result<WorkloadObservation, DeployError> {
        Ok(self
            .states
            .get(workload.name())
            .copied()
            .unwrap_or(WorkloadObservation {
                restart: RestartEvidence::Missing,
                readiness: Readiness::Ready,
            }))
    }

    fn restart(&mut self, workload: &ObjectKey) -> Result<(), DeployError> {
        self.log
            .borrow_mut()
            .push(format!("restart {}", workload.name()));
        self.states.insert(
            workload.name().to_owned(),
            WorkloadObservation {
                restart: RestartEvidence::Complete,
                readiness: Readiness::Ready,
            },
        );
        Err(failure(DeployErrorCode::Indeterminate))
    }
}

struct LostReply {
    release: &'static str,
    code: DeployErrorCode,
    commits: bool,
    ready: bool,
}

struct Session {
    guarded: bool,
    releases: BTreeMap<ReleaseKey, ReleaseObservation>,
    reply: Option<LostReply>,
    nodes: Nodes,
    image: ArtifactDigest,
    change: ImageChange,
    workloads: Workloads,
    watches: usize,
    log: Log,
}

impl Session {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let log = Log::default();
        Ok(Self {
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
                states: BTreeMap::new(),
                log: log.clone(),
            },
            watches: 0,
            log,
        })
    }

    fn deployed(&mut self, release: &DesiredRelease, revision: u64, ready: bool) -> Test {
        self.releases.insert(
            release.key().clone(),
            ReleaseObservation::Deployed {
                revision,
                intent: Some(release.intent()?),
                ready,
            },
        );
        Ok(())
    }

    fn take_log(&self) -> Vec<String> {
        self.log.take()
    }
}

impl ApplySession for Session {
    fn context(&self) -> &'static str {
        "guarded-context"
    }

    fn preflight(&mut self, _: &Plan) -> Result<(), DeployError> {
        if self.guarded {
            Ok(())
        } else {
            Err(failure(DeployErrorCode::Unavailable))
        }
    }

    fn observe(&mut self, release: &DesiredRelease) -> Result<ReleaseObservation, DeployError> {
        Ok(self
            .releases
            .get(release.key())
            .copied()
            .unwrap_or(ReleaseObservation::Absent))
    }

    fn prepare_image(&mut self, release: &DesiredRelease) -> Result<PreparedImage, DeployError> {
        self.log
            .borrow_mut()
            .push(format!("build {}", release.key().name().as_str()));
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
        let has = |value: &str| command.args().contains(&OsString::from(value));
        assert!(has("upgrade") && has("--install") && has("--skip-crds"));
        assert!(!has("--atomic") && !has("--wait") && !has("--take-ownership"));
        let name = release.key().name().as_str();
        self.log.borrow_mut().push(format!("helm {name}"));
        let lost = self.reply.as_ref().filter(|reply| reply.release == name);
        if lost.is_none_or(|reply| reply.commits) {
            self.releases.insert(
                release.key().clone(),
                ReleaseObservation::Deployed {
                    revision: 1,
                    intent: Some(release.intent()?),
                    ready: lost.is_some_and(|reply| reply.ready),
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
        let reports =
            reconcile_workloads(&mut self.workloads, scope, release.requires_local_build());
        self.releases.insert(
            release.key().clone(),
            ReleaseObservation::Deployed {
                revision,
                intent: Some(release.intent()?),
                ready: reports
                    .iter()
                    .all(|report| report.state == WorkloadState::Ready),
            },
        );
        Ok(reports)
    }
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
                let expected = format!("{}: {}", text(name), text("/state"));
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
    assert!(session.take_log().is_empty());

    session.guarded = true;
    session.reply = Some(LostReply {
        release: "one",
        code: DeployErrorCode::Indeterminate,
        commits: true,
        ready: false,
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
#[trace("FR-111-AC-1", "FR-113-AC-2")]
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
            ready: false,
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
            ready: false,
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
            ready: true,
        });
        let reports = plan.apply(&mut session, true)?;
        assert_eq!(outcomes(&reports), [expected]);
        assert_eq!(session.watches, 0, "an interruption starts no more work");
    }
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
            ready: true,
        },
    );
    let reports = plan.apply(&mut session, false)?;
    assert_eq!(outcomes(&reports), [Outcome::Failed]);
    assert_eq!(
        reports.first().and_then(|report| report.diagnostic),
        Some("deploy_conflict")
    );
    assert!(session.take_log().is_empty());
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
#[trace("FR-106-AC-3", "FR-110-AC-4", "FR-110-AC-5")]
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
    assert!(session.take_log().is_empty());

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
    session.workloads.states.clear();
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
        session.workloads.states.insert(
            name.to_owned(),
            WorkloadObservation {
                restart,
                readiness: Readiness::Ready,
            },
        );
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
#[trace("FR-107-AC-1", "FR-111-AC-2")]
fn umbrella_children_report_under_one_committed_release() -> Test {
    let fixture = images::Umbrella::new()?;
    let plan = fixture.prepared()?;
    let mut session = Session::new()?;
    session.workloads.states.insert(
        "hidden".to_owned(),
        WorkloadObservation {
            restart: RestartEvidence::Complete,
            readiness: Readiness::Failed,
        },
    );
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
        ready: false,
    });
    let reports = plan.apply(&mut session, true)?;
    assert_eq!(outcomes(&reports), [Outcome::Failed]);
    assert_eq!(session.watches, 0);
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

impl ConditionalApi for Api {
    fn write(
        &mut self,
        key: &ObjectKey,
        kind: EffectKind,
        expected: &WritePrecondition,
        _: Option<&[u8]>,
    ) -> Result<(), DeployError> {
        let live = self.objects.get(key);
        let holds = match expected {
            WritePrecondition::Absent => live.is_none(),
            WritePrecondition::Exact(version) => {
                live.map(Self::version).transpose()?.as_ref() == Some(version)
            }
        };
        if !holds {
            return Err(failure(DeployErrorCode::Conflict));
        }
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

    fn preflight(&mut self, plan: &Plan) -> Result<(), DeployError> {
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
        Ok(())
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
            ready: true,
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
        assert!(session.api.writes.is_empty());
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
#[trace("FR-112-AC-3", "FR-112-AC-4", "FR-113-AC-4", "FR-113-AC-5")]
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
