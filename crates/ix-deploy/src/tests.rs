// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Synthetic render, admission and interrupted apply evidence.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use ix_cluster::{
    ApiConnection, ApiReadiness, CommandRequest, CommandResult, Context, Executor, Program,
};
use ix_discovery::{
    Chart, ChartPin, ChartRepository, ChartTag, DeployableRole, DeploymentMetadata,
    GhcrOrganization, Namespace,
};
use ix_marketplace::ArtifactDigest;
use ix_trace_rs::trace;
use tempfile::TempDir;

use crate::*;

type Test = Result<(), Box<dyn std::error::Error>>;

const CHART: &str =
    "apiVersion: v2\nname: demo\nversion: 1.0.0\nannotations:\n  org.agent-ix.namespace: apps\n";
const RELEASE: &str =
    "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: demo\n  namespace: preview\n";

fn write(path: &Path, text: impl AsRef<[u8]>) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)
}

fn names(items: &[&str]) -> Result<Vec<ReleaseName>, DeployError> {
    items
        .iter()
        .map(|name| ReleaseName::try_new(name))
        .collect()
}

fn source(root: &Path, items: &[&str], namespace: Option<Namespace>) -> Result<Plan, DeployError> {
    plan_source(SourceRequest {
        cluster: "fixture-instance".to_owned(),
        development_root: &root.join("dev"),
        config_root: &root.join("config"),
        names: &names(items)?,
        options: SourceOptions {
            namespace,
            include_tags: &[],
            exclude_tags: &[],
            profile: "demo",
            image_tag: "sample,v=evil",
            settings: &BTreeMap::new(),
            auth_audience: None,
            refresh: false,
            offline: true,
        },
    })
}

fn project(root: &Path, service: &str) -> io::Result<()> {
    write(&root.join(format!("dev/{service}/helm/Chart.yaml")), CHART)?;
    write(
        &root.join(format!("dev/{service}/helm/values.yaml")),
        "value: default\n",
    )
}

fn first(plan: &Plan) -> Result<&DesiredRelease, io::Error> {
    plan.releases()
        .first()
        .ok_or_else(|| io::Error::other("expected one release"))
}

struct RenderFixture {
    stdout: &'static str,
    code: i32,
    calls: RefCell<Vec<(Vec<String>, Vec<String>)>>,
}

impl RenderFixture {
    fn new(stdout: &'static str) -> Self {
        Self {
            stdout,
            code: 0,
            calls: RefCell::new(Vec::new()),
        }
    }
}

impl Executor for RenderFixture {
    fn execute(&self, request: CommandRequest<'_>) -> Result<CommandResult, ix_cluster::Error> {
        assert_eq!(request.program, Program::Helm);
        assert!(request.kubeconfig.is_some());
        let args = request
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(args.first().map(String::as_str), Some("template"));
        let captures = args
            .windows(2)
            .filter_map(|pair| {
                if let [flag, path] = pair
                    && flag == "--values"
                {
                    fs::read_to_string(path).ok()
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        self.calls.borrow_mut().push((args, captures));
        Ok(CommandResult {
            code: Some(self.code),
            stdout: self.stdout.as_bytes().to_vec(),
        })
    }

    fn connect_api(&self, _: SocketAddr, _: Duration) -> Result<ApiConnection, ix_cluster::Error> {
        Err(ix_cluster::Error::new(
            ix_cluster::ErrorCode::Failed,
            "unexpected API probe",
        ))
    }

    fn api_readiness(&self, _: &Context, _: Duration) -> Result<ApiReadiness, ix_cluster::Error> {
        Err(ix_cluster::Error::new(
            ix_cluster::ErrorCode::Failed,
            "unexpected readiness probe",
        ))
    }

    fn check_cancelled(&self) -> Result<(), ix_cluster::Error> {
        Ok(())
    }
}

#[test]
#[trace(
    "FR-106-AC-1",
    "FR-106-AC-4",
    "FR-108-AC-1",
    "FR-108-AC-3",
    "FR-114-AC-2"
)]
fn source_override_and_value_order_through_real_helm_argument_builder() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "standalone")?;
    project(root.path(), "child")?;
    write(
        &root.path().join("dev/app/helm/app/Chart.yaml"),
        "name: app\ndependencies:\n  - name: child\n    version: 1.0.0\n",
    )?;
    write(
        &root.path().join("dev/app/helm/app/values-demo.yaml"),
        "global:\n  repository: true\nchild:\n  value: app\n",
    )?;
    write(
        &root.path().join("config/values.d/app.yaml"),
        "child:\n  value: site\n",
    )?;
    let plan = source(
        root.path(),
        &["standalone", "app"],
        Some(Namespace::try_new("preview")?),
    )?;
    let report = plan.preview(None)?;
    assert_eq!(report.len(), 2);
    assert!(
        report
            .iter()
            .all(|row| row.key.namespace().as_str() == "preview")
    );
    let child = plan
        .releases()
        .iter()
        .find(|release| release.key().name().as_str() == "child")
        .ok_or_else(|| io::Error::other("no planned child"))?;
    let fixture = RenderFixture::new(RELEASE);
    let scope = Helm::new(&fixture).render(child)?;
    assert_eq!(
        scope
            .objects()
            .iter()
            .map(|object| object.namespace().as_str())
            .collect::<Vec<_>>(),
        ["preview"]
    );
    let calls = fixture.calls.borrow();
    let (args, layers) = calls
        .first()
        .ok_or_else(|| io::Error::other("no render call"))?;
    assert_eq!(
        layers,
        &[
            "value: default\n",
            "global:\n  repository: true\nvalue: app\n",
            "value: site\n"
        ]
    );
    let set_strings = args.iter().position(|arg| arg == "--set-string");
    assert!(args.iter().rposition(|arg| arg == "--values") < set_strings);
    assert!(args.contains(&"global.imageTag=sample\\,v=evil".to_owned()));
    Ok(())
}

#[test]
#[trace("FR-108-AC-2", "FR-112-AC-1", "FR-114-AC-3")]
fn malformed_values_and_rendered_scope_refuse_without_exposing_payload() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "one")?;
    write(
        &root.path().join("config/values.d/two.yaml"),
        "[sensitive-sentinel]\n",
    )?;
    let error = source(root.path(), &["missing", "two"], None)
        .err()
        .ok_or_else(|| io::Error::other("expected values refusal"))?;
    assert!(error.to_string().contains("two.yaml"));
    assert!(!error.to_string().contains("sensitive-sentinel"));
    let plan = source(root.path(), &["one"], None)?;
    assert_eq!(
        Helm::new(&RenderFixture::new(RELEASE))
            .render(first(&plan)?)
            .err()
            .map(|error| error.code()),
        Some(DeployErrorCode::Conflict)
    );
    let crd = "apiVersion: apiextensions.k8s.io/v1\nkind: CustomResourceDefinition\nmetadata:\n  name: traps.synthetic.invalid\n";
    assert!(
        Helm::new(&RenderFixture::new(crd))
            .render(first(&plan)?)
            .is_err()
    );
    let mut fixture = RenderFixture::new("provider echoed sensitive-sentinel");
    fixture.code = 1;
    let error = Helm::new(&fixture)
        .render(first(&plan)?)
        .err()
        .ok_or_else(|| io::Error::other("expected Helm refusal"))?;
    assert!(!error.to_string().contains("sensitive-sentinel"));
    Ok(())
}

fn digest(bytes: &[u8]) -> Result<ArtifactDigest, ix_marketplace::CatalogError> {
    use std::fmt::Write as _;
    let mut value = "sha256:".to_owned();
    for byte in aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes).as_ref() {
        let _ = write!(value, "{byte:02x}");
    }
    ArtifactDigest::try_new(&value)
}

fn chart_archive(chart: &[u8]) -> Result<Vec<u8>, io::Error> {
    let compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut archive = tar::Builder::new(compressed);
    let mut header = tar::Header::new_gnu();
    header.set_size(chart.len() as u64);
    header.set_mode(0o600);
    header.set_cksum();
    archive.append_data(&mut header, "demo/Chart.yaml", chart)?;
    archive.into_inner()?.finish()
}

#[test]
#[trace("FR-107-AC-1", "FR-107-AC-2", "FR-107-AC-3", "FR-107-AC-4")]
fn one_verified_umbrella_release_retains_namespace_split() -> Test {
    let root = TempDir::new()?;
    let raw = chart_archive(b"name: demo\ndependencies:\n  - name: worker\n")?;
    let manifest = format!(
        r#"{{"schemaVersion":2,"layers":[{{"mediaType":"application/vnd.cncf.helm.chart.content.v1.tar+gzip","digest":"{}","size":{}}}]}}"#,
        digest(&raw)?.as_str(),
        raw.len()
    );
    let manifest_path = root.path().join("manifest.json");
    let archive = root.path().join("chart.tgz");
    write(&manifest_path, &manifest)?;
    write(&archive, raw)?;
    let chart = Chart {
        pin: ChartPin {
            organization: GhcrOrganization::try_new("agent-ix")?,
            repository: ChartRepository::try_new("charts/demo")?,
            version: ChartTag::try_new("1.0.0")?,
            digest: digest(manifest.as_bytes())?,
        },
        metadata: DeploymentMetadata {
            role: DeployableRole::App,
            namespace: Namespace::try_new("apps")?,
            title: None,
            category: None,
            tags: vec![],
            source: None,
            entry: None,
        },
    };
    let settings = BTreeMap::new();
    let opts = ImageOptions {
        namespace: Some(Namespace::try_new("preview")?),
        image_tag: Some("latest"),
        settings: &settings,
        auth_audience: None,
        excluded_children: &BTreeSet::new(),
        advertised_versions: &BTreeMap::new(),
    };
    let package = || ImagePackage {
        chart: &chart,
        manifest: &manifest_path,
        archive: &archive,
        site: None,
    };
    let plan = plan_image("fixture".to_owned(), vec![package()], &opts)?;
    assert_eq!(plan.releases().len(), 1);
    let release = first(&plan)?;
    assert_eq!(release.key().namespace().as_str(), "apps");
    assert_eq!(
        plan.preview(None)?
            .first()
            .and_then(|row| row.children.first())
            .map(|child| child.name.as_str()),
        Some("worker")
    );
    assert!(
        Helm::new(&RenderFixture::new(RELEASE))
            .render(release)
            .is_ok()
    );
    let wrong_namespace =
        "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  namespace: apps\n  name: demo\n";
    assert!(
        Helm::new(&RenderFixture::new(wrong_namespace))
            .render(release)
            .is_err()
    );
    write(&archive, b"retagged content")?;
    assert_eq!(
        plan_image("fixture".to_owned(), vec![package()], &opts)
            .err()
            .map(|error| error.code()),
        Some(DeployErrorCode::Conflict)
    );
    Ok(())
}

#[derive(Default)]
struct ApplyFixture {
    owned: BTreeMap<ReleaseKey, ReleaseObservation>,
    commands: Vec<String>,
    fail: Option<String>,
    lost_reply: bool,
    preflight_ok: bool,
    finishes: Vec<ReleaseKey>,
    image_change: Option<ImageChange>,
}

impl ApplySession for ApplyFixture {
    fn preflight(&mut self, _: &Plan) -> Result<(), DeployError> {
        if self.preflight_ok {
            Ok(())
        } else {
            Err(crate::error::unavailable("guard missing"))
        }
    }

    fn observe(&mut self, release: &DesiredRelease) -> Result<ReleaseObservation, DeployError> {
        Ok(self
            .owned
            .get(release.key())
            .copied()
            .unwrap_or(ReleaseObservation::Absent))
    }

    fn dispatch(
        &mut self,
        release: &DesiredRelease,
        _: Change,
        _: ReleaseObservation,
        command: &HelmUpgrade,
    ) -> Result<(), DeployError> {
        let verbs = command.args().iter().take(2).collect::<Vec<_>>();
        assert_eq!(
            verbs,
            [
                std::ffi::OsStr::new("upgrade"),
                std::ffi::OsStr::new("--install")
            ]
        );
        assert!(command.args().iter().any(|arg| arg == "--skip-crds"));
        assert!(!command.args().iter().any(|arg| arg == "--atomic"));
        let name = release.key().name().as_str();
        self.commands.push(name.to_owned());
        if self.fail.as_deref() == Some(name) {
            return Err(DeployError::new(
                DeployErrorCode::Provider,
                "fixture failed before apply",
            ));
        }
        self.owned.insert(
            release.key().clone(),
            ReleaseObservation::Deployed {
                revision: 1,
                intent: Some(release.intent()?),
                ready: true,
            },
        );
        if self.lost_reply {
            return Err(DeployError::new(
                DeployErrorCode::Indeterminate,
                "fixture lost reply",
            ));
        }
        Ok(())
    }

    fn prepare_image(&mut self, _: &DesiredRelease) -> Result<ImageChange, DeployError> {
        self.image_change
            .ok_or_else(|| crate::error::unavailable("image runtime unavailable"))
    }

    fn finish(
        &mut self,
        release: &DesiredRelease,
        _: u64,
        _: ImageChange,
    ) -> Result<(), DeployError> {
        self.finishes.push(release.key().clone());
        Ok(())
    }
}

#[test]
#[trace(
    "FR-109-AC-2",
    "FR-110-AC-1",
    "FR-110-AC-2",
    "FR-111-AC-1",
    "FR-112-AC-5"
)]
fn guarded_apply_recovers_a_lost_helm_reply_without_duplicate_upgrade() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "one")?;
    project(root.path(), "two")?;
    let plan = source(root.path(), &["one", "two"], None)?;
    let mut provider = ApplyFixture::default();
    assert!(plan.apply(&mut provider, false).is_err());
    assert!(provider.commands.is_empty());
    provider.preflight_ok = true;
    provider.lost_reply = true;
    provider.fail = Some("two".to_owned());
    let reports = plan.apply(&mut provider, true)?;
    assert_eq!(
        reports
            .iter()
            .map(|report| report.outcome)
            .collect::<Vec<_>>(),
        [Outcome::Converged, Outcome::Failed]
    );
    assert_eq!(reports.first().and_then(|report| report.revision), Some(1));
    provider.fail = None;
    let reports = plan.apply(&mut provider, true)?;
    assert_eq!(
        reports
            .iter()
            .map(|report| report.outcome)
            .collect::<Vec<_>>(),
        [Outcome::Unchanged, Outcome::Converged]
    );
    assert_eq!(provider.commands, ["one", "two", "two"]);
    Ok(())
}

#[test]
#[trace("FR-110-AC-5")]
fn an_image_only_change_reconciles_the_existing_release_revision() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "one")?;
    write(
        &root.path().join("dev/one/Makefile"),
        "build:\nkind-load:\n",
    )?;
    let plan = source(root.path(), &["one"], None)?;
    let release = first(&plan)?;
    let mut provider = ApplyFixture {
        preflight_ok: true,
        image_change: Some(ImageChange::Changed),
        ..ApplyFixture::default()
    };
    provider.owned.insert(
        release.key().clone(),
        ReleaseObservation::Deployed {
            revision: 4,
            intent: Some(release.intent()?),
            ready: true,
        },
    );
    let reports = plan.apply(&mut provider, false)?;
    assert_eq!(reports.first().and_then(|report| report.revision), Some(4));
    provider.image_change = Some(ImageChange::Unchanged);
    plan.apply(&mut provider, false)?;
    assert_eq!(provider.finishes, [release.key().clone()]);
    assert!(provider.commands.is_empty());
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

struct NodeFixture {
    images: BTreeMap<String, NodeImage>,
    writes: Vec<String>,
    unreadable: Option<String>,
}

impl LocalImageRuntime for NodeFixture {
    fn nodes(&mut self) -> Result<BTreeSet<String>, DeployError> {
        Ok(self.images.keys().cloned().collect())
    }

    fn observe(&mut self, node: &str) -> Result<NodeImage, DeployError> {
        if self.unreadable.as_deref() == Some(node) {
            return Err(crate::error::unavailable("fixture runtime erased"));
        }
        self.images
            .get(node)
            .cloned()
            .ok_or_else(|| crate::error::invalid("unknown fixture node"))
    }

    fn import(&mut self, node: &str, image: &ArtifactDigest) -> Result<(), DeployError> {
        self.writes.push(node.to_owned());
        self.images
            .insert(node.to_owned(), NodeImage::Present(image.clone()));
        Err(DeployError::new(
            DeployErrorCode::Indeterminate,
            "fixture lost import reply",
        ))
    }
}

#[test]
#[trace("FR-110-AC-4", "FR-111-AC-4")]
fn partial_node_load_recovers_only_missing_exact_image_and_stops_on_unknown() -> Test {
    let image = digest(b"build-image")?;
    let mut runtime = NodeFixture {
        images: BTreeMap::from([
            ("first".to_owned(), NodeImage::Present(image.clone())),
            ("second".to_owned(), NodeImage::Absent),
        ]),
        writes: Vec::new(),
        unreadable: None,
    };
    let nodes = runtime.nodes()?;
    let verified = reconcile_local_image(&mut runtime, &nodes, &image)?;
    assert!(
        verified
            .iter()
            .all(|report| report.state == NodeLoad::Verified)
    );
    assert_eq!(runtime.writes, ["second"]);
    runtime.unreadable = Some("first".to_owned());
    runtime
        .images
        .insert("second".to_owned(), NodeImage::Absent);
    let partial = reconcile_local_image(&mut runtime, &nodes, &image)?;
    assert_eq!(
        partial
            .iter()
            .map(|report| report.state)
            .collect::<Vec<_>>(),
        [NodeLoad::Indeterminate, NodeLoad::Missing]
    );
    assert_eq!(runtime.writes, ["second"]);
    Ok(())
}

#[test]
#[trace("FR-105-AC-2", "FR-111-AC-1", "FR-113-AC-1", "FR-113-AC-2")]
fn source_secret_references_order_release_actions_and_block_dependents() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "consumer")?;
    project(root.path(), "producer")?;
    project(root.path(), "independent")?;
    write(
        &root.path().join("dev/producer/helm/ix-local.secrets.yaml"),
        "secrets:\n  - name: supplied\n    namespace: apps\n    keys:\n      - secretKey: value\n        generate: uuidV4\n",
    )?;
    write(
        &root.path().join("dev/consumer/helm/ix-local.secrets.yaml"),
        "secrets:\n  - name: demanded\n    keys:\n      - secretKey: use\n        valueFrom:\n          secretKeyRef:\n            namespace: preview\n            name: supplied\n            key: value\n",
    )?;
    let plan = source(
        root.path(),
        &["consumer", "producer", "independent"],
        Some(Namespace::try_new("preview")?),
    )?;
    assert_eq!(
        plan.releases()
            .iter()
            .map(|release| release.key().name().as_str())
            .collect::<Vec<_>>(),
        ["producer", "consumer", "independent"],
    );
    assert!(
        plan.secret_destinations(&BTreeSet::new())?
            .iter()
            .all(|secret| secret.key.namespace().as_str() == "preview")
    );
    let mut provider = ApplyFixture {
        preflight_ok: true,
        fail: Some("producer".to_owned()),
        ..ApplyFixture::default()
    };
    let report = plan.apply(&mut provider, true)?;
    assert_eq!(provider.commands, ["producer", "independent"]);
    assert_eq!(
        report
            .iter()
            .map(|outcome| outcome.outcome)
            .collect::<Vec<_>>(),
        [Outcome::Failed, Outcome::Blocked, Outcome::Converged]
    );
    Ok(())
}

#[test]
#[trace("FR-112-AC-3", "FR-112-AC-4")]
fn rendered_helm_upgrade_effects_include_default_hooks_and_owned_pruning() -> Test {
    let root = TempDir::new()?;
    project(root.path(), "demo")?;
    let namespace = Namespace::try_new("preview")?;
    let plan = source(root.path(), &["demo"], Some(namespace.clone()))?;
    let release = first(&plan)?;
    let before = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: old-config\n";
    let after = "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: migrate\n  annotations:\n    helm.sh/hook: pre-upgrade\n";
    let previous = Helm::new(&RenderFixture::new(before)).render(release)?;
    let desired = Helm::new(&RenderFixture::new(after)).render(release)?;
    let old = ObjectKey::try_new("v1", "ConfigMap", namespace.clone(), "old-config")?;
    let hook = ObjectKey::try_new("batch/v1", "Job", namespace, "migrate")?;
    let version = ObjectVersion::try_new("fixture".to_owned(), "2".to_owned())?;
    let owned = EffectOwner::Release(release.key().clone());
    let mut observed = BTreeMap::from([
        (
            hook.clone(),
            ObjectObservation::Present {
                owner: None,
                version: version.clone(),
                failed_hook: true,
            },
        ),
        (
            old.clone(),
            ObjectObservation::Present {
                owner: Some(owned.clone()),
                version: version.clone(),
                failed_hook: false,
            },
        ),
    ]);
    assert!(plan_helm_effects(release.key(), &desired, Some(&previous), &observed).is_err());
    observed.insert(
        hook.clone(),
        ObjectObservation::Present {
            owner: Some(owned),
            version: version.clone(),
            failed_hook: true,
        },
    );
    let permits = plan_helm_effects(release.key(), &desired, Some(&previous), &observed)?;
    assert_eq!(
        permits.precondition(&hook, EffectKind::DeleteFailedHook),
        Some(&WritePrecondition::Exact(version.clone()))
    );
    assert_eq!(
        permits.precondition(&old, EffectKind::Prune),
        Some(&WritePrecondition::Exact(version))
    );
    assert_eq!(permits.precondition(&hook, EffectKind::Create), None);
    observed.remove(&old);
    assert!(plan_helm_effects(release.key(), &desired, Some(&previous), &observed).is_err());
    Ok(())
}
