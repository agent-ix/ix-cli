// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Pinned packages, bundled children, marketplace handoff and registry credential evidence.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::rc::Rc;

use ix_discovery::{
    ActivatedServerProvider, ActiveServer, Chart, ChartPin, ChartRepository, ChartTag,
    DeployableRole, DeploymentMetadata, DiscoveryError, GhcrOrganization, pin_active_server,
};
use ix_marketplace::lifecycle::{ContributionBinding, LifecycleCode, LifecycleError, ReceiptLease};
use ix_marketplace::{
    ArtifactDigest, ArtifactIdentity, CatalogError, CatalogSourceId, ContributionOffer,
    ContributionRef, InstallScope, MetadataOrigin, TargetPlatform,
};
use ix_trace_rs::trace;
use tempfile::TempDir;

mod public_credentials;
mod shared;

use super::*;

pub(super) fn sha256(bytes: &[u8]) -> Result<ArtifactDigest, CatalogError> {
    use std::fmt::Write as _;
    let mut value = "sha256:".to_owned();
    for byte in aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes).as_ref() {
        let _ = write!(value, "{byte:02x}");
    }
    ArtifactDigest::try_new(&value)
}

pub(super) fn archive(files: &[(&str, &[u8])]) -> io::Result<Vec<u8>> {
    let compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut archive = tar::Builder::new(compressed);
    for (path, bytes) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o600);
        header.set_cksum();
        archive.append_data(&mut header, path, *bytes)?;
    }
    archive.into_inner()?.finish()
}

/// A packaged chart that holds only its own name and version.
pub(super) fn packaged(name: &str, version: &str) -> io::Result<Vec<u8>> {
    archive(&[(
        &format!("{name}/Chart.yaml"),
        format!("apiVersion: v2\nname: {name}\nversion: {version}\n").as_bytes(),
    )])
}

fn metadata(role: DeployableRole) -> Result<DeploymentMetadata, DiscoveryError> {
    Ok(DeploymentMetadata {
        role,
        namespace: Namespace::try_new("apps")?,
        title: None,
        category: None,
        tags: vec![],
        source: None,
        entry: None,
    })
}

/// One locally acquired OCI chart and its exact pin.
struct Package {
    chart: Chart,
    manifest: PathBuf,
    archive: PathBuf,
}

impl Package {
    fn new(
        root: &Path,
        name: &str,
        role: DeployableRole,
        bytes: &[u8],
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let manifest = json!({
            "schemaVersion": 2,
            "config": {"mediaType": "application/vnd.cncf.helm.config.v1+json"},
            "layers": [{
                "mediaType": "application/vnd.cncf.helm.chart.content.v1.tar+gzip",
                "digest": sha256(bytes)?.as_str(),
                "size": bytes.len(),
            }],
        })
        .to_string();
        let package = Self {
            chart: Chart {
                pin: ChartPin {
                    organization: GhcrOrganization::try_new("agent-ix")?,
                    repository: ChartRepository::try_new(&format!("charts/{name}"))?,
                    version: ChartTag::try_new("1.0.0")?,
                    digest: sha256(manifest.as_bytes())?,
                },
                metadata: metadata(role)?,
            },
            manifest: root.join(name).join("manifest.json"),
            archive: root.join(name).join("chart.tgz"),
        };
        write(&package.manifest, &manifest)?;
        write(&package.archive, bytes)?;
        Ok(package)
    }

    fn image(&self) -> ImagePackage<'_> {
        ImagePackage {
            chart: &self.chart,
            manifest: &self.manifest,
            archive: &self.archive,
            site: None,
            anonymous_public: false,
        }
    }
}

/// Umbrella with an enabled child, a filtered enabled child and a disabled child.
pub(super) struct Umbrella {
    _root: TempDir,
    package: Package,
}

impl Umbrella {
    pub(super) fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let contract = |name: &str| {
            format!(
                "secrets:\n  - name: {name}\n    keys:\n      - secretKey: value\n        generate: uuidV4\n"
            )
        };
        let disabled = archive(&[
            ("idle/Chart.yaml", b"name: idle\nversion: 3.0.0\n"),
            (
                "idle/ix-local.secrets.yaml",
                contract("idle-creds").as_bytes(),
            ),
        ])?;
        let bytes = archive(&[
            (
                "demo/Chart.yaml",
                b"name: demo\ndependencies:\n  - name: worker\n    version: 1.x\n  - name: shadow\n    alias: hidden\n    version: 2.0.0\n  - name: idle\n    version: 3.0.0\n",
            ),
            ("demo/charts/worker/Chart.yaml", b"name: worker\nversion: 1.4.0\n"),
            ("demo/charts/shadow/Chart.yaml", b"name: shadow\nversion: 2.0.0\n"),
            (
                "demo/charts/shadow/ix-local.secrets.yaml",
                contract("shadow-creds").as_bytes(),
            ),
            ("demo/charts/idle-3.0.0.tgz", &disabled),
        ])?;
        let root = TempDir::new()?;
        let package = Package::new(root.path(), "demo", DeployableRole::App, &bytes)?;
        Ok(Self {
            _root: root,
            package,
        })
    }

    fn plan(&self) -> Result<Plan, Box<dyn std::error::Error>> {
        let shadow = ReleaseName::try_new("shadow")?;
        let advertised = BTreeMap::from([
            (ReleaseName::try_new("worker")?, ChartTag::try_new("1.9.0")?),
            (shadow.clone(), ChartTag::try_new("2.9.0")?),
        ]);
        Ok(plan_image(
            "fixture".to_owned(),
            vec![self.package.image()],
            &ImageOptions {
                namespace: Some(Namespace::try_new("preview")?),
                image_tag: Some("latest"),
                settings: &BTreeMap::new(),
                auth_audience: None,
                excluded_children: &BTreeSet::from([shadow]),
                advertised_versions: &advertised,
            },
        )?)
    }

    /// A plan bound to a render of the two enabled children in the workload namespace.
    pub(super) fn prepared(&self) -> Result<Plan, Box<dyn std::error::Error>> {
        let plan = self.plan()?;
        let text = ["worker", "hidden"]
            .map(|name| in_preview(&format!("demo/charts/{name}"), name))
            .concat();
        bind(plan, &text)
    }
}

fn in_preview(source: &str, name: &str) -> String {
    object(
        source,
        "apps/v1",
        "Deployment",
        name,
        "  namespace: preview\n",
    )
}

fn bind(plan: Plan, text: &str) -> Result<Plan, Box<dyn std::error::Error>> {
    let release = first(&plan)?;
    let scope = Helm::new(&Provider::rendering(text)).render(release, RenderMode::Install)?;
    let key = release.key().clone();
    Ok(plan.bind_renders(BTreeMap::from([(key, scope)]))?)
}

fn defaults(
    settings: &BTreeMap<String, String>,
    use_options: impl FnOnce(&ImageOptions<'_>) -> Result<Plan, DeployError>,
) -> Result<Plan, DeployError> {
    use_options(&ImageOptions {
        namespace: None,
        image_tag: None,
        settings,
        auth_audience: None,
        excluded_children: &BTreeSet::new(),
        advertised_versions: &BTreeMap::new(),
    })
}

#[test]
#[trace("FR-107-AC-1", "FR-107-AC-3", "FR-107-AC-4", "FR-113-AC-2")]
fn one_umbrella_release_reports_enabled_rows_and_keeps_filtered_prerequisites() -> Test {
    let umbrella = Umbrella::new()?;
    let plan = umbrella.plan()?;
    let unrendered = plan.preview(None)?;
    let row = unrendered
        .first()
        .ok_or_else(|| io::Error::other("no preview"))?;
    assert!(
        row.children.is_empty(),
        "enablement is unknown before a render"
    );
    assert_eq!(row.prerequisites, ["verified_helm_render"]);

    let plan = umbrella.prepared()?;
    assert_eq!(plan.releases().len(), 1);
    let release = first(&plan)?;
    assert_eq!(release.key().namespace().as_str(), "apps");
    let rows = plan.preview(None)?;
    let row = rows.first().ok_or_else(|| io::Error::other("no preview"))?;
    assert_eq!(row.workload_namespace.as_str(), "preview");
    assert_eq!(
        row.children
            .iter()
            .map(|child| (
                child.name.as_str(),
                child.declared_version.as_deref(),
                child.advertised_version.as_deref()
            ))
            .collect::<Vec<_>>(),
        [("worker", Some("1.x"), Some("1.9.0"))]
    );
    // The filter hides a row only. The hidden child still renders and needs its Secret.
    assert_eq!(
        plan.secret_destinations(&BTreeSet::new())?
            .iter()
            .filter_map(|secret| Some((secret.key.namespace()?.as_str(), secret.key.name())))
            .collect::<Vec<_>>(),
        [("preview", "shadow-creds")]
    );
    assert_eq!(row.prerequisites, ["scoped_deployment_credentials"]);
    Ok(())
}

#[test]
#[trace("FR-107-AC-2", "FR-107-AC-4", "FR-112-AC-1")]
fn a_replaced_package_or_unprovable_child_is_refused() -> Test {
    let umbrella = Umbrella::new()?;
    let refusal = |text: &str| -> Result<_, Box<dyn std::error::Error>> {
        let plan = umbrella.plan()?;
        let release = first(&plan)?;
        let key = release.key().clone();
        Ok(
            match Helm::new(&Provider::rendering(text)).render(release, RenderMode::Install) {
                Err(error) => Some(error.code()),
                Ok(scope) => code(plan.bind_renders(BTreeMap::from([(key, scope)]))),
            },
        )
    };
    let worker = in_preview("demo/charts/worker", "worker");
    assert_eq!(refusal(&worker)?, None);
    for (text, expected) in [
        (
            in_preview("demo/charts/undeclared", "worker"),
            DeployErrorCode::Conflict,
        ),
        (in_preview("other", "worker"), DeployErrorCode::Conflict),
        (deployment("demo", "demo"), DeployErrorCode::Conflict),
        (
            worker.replace("# Source: demo/charts/worker/templates/object.yaml\n", ""),
            DeployErrorCode::Invalid,
        ),
    ] {
        assert_eq!(refusal(&text)?, Some(expected), "{text}");
    }
    write(&umbrella.package.archive, b"retagged content")?;
    let settings = BTreeMap::new();
    assert_eq!(
        code(defaults(&settings, |options| plan_image(
            "fixture".to_owned(),
            vec![umbrella.package.image()],
            options
        ))),
        Some(DeployErrorCode::Conflict)
    );
    Ok(())
}

#[test]
#[trace("FR-113-AC-3", "FR-054-AC-3")]
fn one_registry_secret_serves_each_image_namespace_and_none_serves_source() -> Test {
    let root = TempDir::new()?;
    let pulls = |name: &str| {
        object(
            name,
            "apps/v1",
            "Deployment",
            name,
            "spec:\n  template:\n    spec:\n      imagePullSecrets:\n        - name: ghcr-creds\n      containers:\n        - image: ghcr.io/agent-ix/demo:1\n",
        )
    };
    let mut packages = Vec::new();
    for name in ["one", "two"] {
        let bytes = archive(&[(
            &format!("{name}/Chart.yaml"),
            format!("name: {name}\n").as_bytes(),
        )])?;
        packages.push(Package::new(
            root.path(),
            name,
            DeployableRole::Service,
            &bytes,
        )?);
    }
    let scoped = |plan: Plan| -> Result<_, DeployError> {
        let mut scopes = BTreeMap::new();
        for release in plan.releases() {
            let provider = Provider::rendering(pulls(release.key().name().as_str()));
            scopes.insert(
                release.key().clone(),
                Helm::new(&provider).render(release, RenderMode::Install)?,
            );
        }
        let plan = plan.bind_renders(scopes)?;
        let report = format!(
            "{:?}{}",
            plan.preview(None)?,
            serde_json::to_string(&plan.preview(None)?).unwrap_or_default()
        );
        assert!(!report.contains(SENTINEL));
        plan.secret_destinations(&BTreeSet::new())
    };
    let settings = BTreeMap::new();
    let images = scoped(defaults(&settings, |options| {
        plan_image(
            "fixture".to_owned(),
            packages.iter().map(Package::image).collect(),
            options,
        )
    })?)?;
    assert_eq!(
        images
            .iter()
            .filter_map(|secret| Some((secret.key.namespace()?.as_str(), secret.key.name())))
            .collect::<Vec<_>>(),
        [("apps", "ghcr-creds")]
    );
    project(root.path(), "one")?;
    assert!(scoped(source(root.path(), &["one"], None)?)?.is_empty());
    Ok(())
}

#[test]
#[trace("FR-108-AC-3")]
fn image_selections_set_exactly_their_tag_policy_domain_and_audience_keys() -> Test {
    const AUDIENCE: &str = r#"{"ix-cli":["filament"]}"#;
    let root = TempDir::new()?;
    let host = [("global.internalBaseDomain", "dev.invalid")];
    let inputs = host
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .into();
    let audience = [
        ("ix-service.config.enabled", "true"),
        (
            "ix-service.config.data.AUTH_CLIENT_AUDIENCE_ALLOWLIST",
            AUDIENCE,
        ),
    ];
    let named = |prefix: &str, pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(key, value)| (format!("{prefix}{key}"), (*value).to_owned()))
            .collect::<Vec<_>>()
    };
    let always = [("ix-service.image.pullPolicy", "Always")];
    let umbrella = archive(&[(
        "platform/Chart.yaml",
        b"name: platform\ndependencies:\n  - name: auth-service\n    alias: login\n  - name: worker\n",
    )])?;
    for (tag, floating) in [(None, true), (Some("latest"), true), (Some("v2"), false)] {
        let settings = |name: &str, role, bytes: &[u8]| -> Result<_, Box<dyn std::error::Error>> {
            let package = Package::new(root.path(), name, role, bytes)?;
            let plan = plan_image(
                "fixture".to_owned(),
                vec![package.image()],
                &ImageOptions {
                    namespace: None,
                    image_tag: tag,
                    settings: &inputs,
                    auth_audience: Some(AUDIENCE),
                    excluded_children: &BTreeSet::new(),
                    advertised_versions: &BTreeMap::new(),
                },
            )?;
            Ok(first(&plan)?.settings.clone())
        };
        let policy = if floating { &always[..] } else { &[] };
        let service_tag = tag.map(|tag| ("ix-service.image.tag", tag));
        for (name, scoped) in [("worker", &[][..]), ("auth-service", &audience[..])] {
            let expected = [
                named("", &host),
                named("", policy),
                named("", service_tag.as_slice()),
                named("", scoped),
            ]
            .concat();
            assert_eq!(
                settings(name, DeployableRole::Service, &packaged(name, "1.0.0")?)?,
                expected.into_iter().collect(),
                "{name} {tag:?}"
            );
        }
        let umbrella_tag = tag.map(|tag| ("global.imageTag", tag));
        let expected = [
            named("", &host),
            named("", umbrella_tag.as_slice()),
            named("login.", policy),
            named("worker.", policy),
            named("login.", &audience),
        ]
        .concat();
        assert_eq!(
            settings("platform", DeployableRole::App, &umbrella)?,
            expected.into_iter().collect(),
            "umbrella {tag:?}"
        );
    }
    Ok(())
}

#[test]
#[trace("FR-107-AC-1")]
fn a_service_installs_its_verified_chart_in_the_override_namespace() -> Test {
    let root = TempDir::new()?;
    let bytes = packaged("demo", "1.0.0")?;
    let package = Package::new(root.path(), "demo", DeployableRole::Service, &bytes)?;
    let plan = plan_image(
        "fixture".to_owned(),
        vec![package.image()],
        &ImageOptions {
            namespace: Some(Namespace::try_new("preview")?),
            image_tag: None,
            settings: &BTreeMap::new(),
            auth_audience: None,
            excluded_children: &BTreeSet::new(),
            advertised_versions: &BTreeMap::new(),
        },
    )?;
    let release = first(&plan)?;
    assert_eq!(release.key().namespace().as_str(), "preview");
    assert_eq!(fs::read(release.chart())?, bytes);
    let command = crate::helm::upgrade(release, "guarded-context")?;
    assert!(
        command
            .args()
            .windows(2)
            .any(|pair| pair == ["--namespace", "preview"])
    );
    let scope = Helm::new(&Provider::rendering(deployment("demo", "demo")))
        .render(release, RenderMode::Install)?;
    assert!(scope.objects().all(|object| {
        object
            .namespace()
            .is_some_and(|namespace| namespace.as_str() == "preview")
    }));
    assert_eq!(
        code(
            Helm::new(&Provider::rendering(object(
                "demo",
                "apps/v1",
                "Deployment",
                "demo",
                "  namespace: apps\n"
            )))
            .render(release, RenderMode::Install)
        ),
        Some(DeployErrorCode::Conflict)
    );
    Ok(())
}

/// Lease whose release is observable.
struct Lease(Rc<Cell<bool>>);

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.set(true);
    }
}

struct NoReceipts;

impl ModuleReceipts for NoReceipts {
    fn lease(&self, _: &ContributionBinding) -> Result<ReceiptLease<'_>, LifecycleError> {
        Err(LifecycleError::new(
            LifecycleCode::ActivationStale,
            "The fixture has no receipts.",
        ))
    }
}

struct Activation {
    artifact: ArtifactIdentity,
    released: Rc<Cell<bool>>,
}

impl ActivatedServerProvider for Activation {
    type ReceiptLease = Lease;

    fn active_server(
        &self,
        scope: &InstallScope,
        offer: &ContributionOffer,
    ) -> Result<ActiveServer<Lease>, DiscoveryError> {
        Ok(ActiveServer {
            scope: scope.clone(),
            artifact: self.artifact.clone(),
            contribution: offer.contribution.clone(),
            metadata: metadata(DeployableRole::Service)?,
            lease: Lease(self.released.clone()),
        })
    }
}

/// The planned rows and chart bytes without the locator of their source.
fn unsourced(plan: &Plan) -> Result<(Vec<u8>, serde_json::Value), Box<dyn std::error::Error>> {
    let mut rows = plan.preview(None)?;
    for row in &mut rows {
        row.provenance.clear();
    }
    Ok((
        fs::read(first(plan)?.chart())?,
        serde_json::to_value(&rows)?,
    ))
}

#[test]
#[trace("FR-105-AC-1", "FR-181-AC-5", "FR-054-AC-1")]
fn a_marketplace_server_keeps_its_lease_and_uses_only_its_admitted_chart() -> Test {
    let root = TempDir::new()?;
    let bytes = archive(&[("server/Chart.yaml", b"name: server\n")])?;
    let path = root.path().join("server.tgz");
    write(&path, &bytes)?;
    let digest = sha256(&bytes)?;
    let contribution: ContributionRef = serde_json::from_value(serde_json::json!({
        "module": "fixture/module", "kind": "server", "name": "server",
    }))?;
    let offer = ContributionOffer {
        source: CatalogSourceId::try_new("primary")?,
        contribution: contribution.clone(),
        version: "1.2.3".parse()?,
        origin: MetadataOrigin::Cached,
        age_seconds: 0,
    };
    let artifact = ArtifactIdentity {
        source: offer.source.clone(),
        module: contribution.module.clone(),
        version: offer.version.clone(),
        platform: TargetPlatform::try_new("linux/x86_64")?,
        digest: sha256(b"module artifact")?,
    };
    let released = Rc::new(Cell::new(false));
    let activation = Activation {
        artifact: artifact.clone(),
        released: released.clone(),
    };
    let scope = InstallScope::user(root.path())?;
    let settings = BTreeMap::new();
    let attempt = |chart: Option<AdmittedChart<'_>>| -> Result<_, Box<dyn std::error::Error>> {
        released.set(false);
        let server = pin_active_server(&activation, &scope, &offer)?;
        Ok(defaults(&settings, |options| {
            plan_server(
                "fixture".to_owned(),
                ServerPackage {
                    server,
                    chart,
                    defaults: None,
                    site: None,
                },
                options,
            )
        }))
    };
    let admitted = |artifact, digest| AdmittedChart {
        artifact,
        contribution: &contribution,
        digest,
        archive: &path,
    };

    let plan = attempt(Some(admitted(&artifact, &digest)))??;
    let release = first(&plan)?;
    assert_eq!(release.key().name().as_str(), "server");
    assert!(release.provenance.ends_with(artifact.digest.as_str()));
    let handoff = release
        .authority::<ix_discovery::PinnedServer<Lease>>()
        .ok_or_else(|| io::Error::other("the exact handoff was dropped"))?;
    assert!(!handoff.lease().0.get());
    let chart = Package::new(root.path(), "server", DeployableRole::Service, &bytes)?;
    let oci = defaults(&settings, |options| {
        plan_image("fixture".to_owned(), vec![chart.image()], options)
    })?;
    assert_eq!(unsourced(&plan)?, unsourced(&oci)?);
    // A handoff without receipt bindings cannot start an operation.
    assert!(matches!(
        plan.authorize(&NoReceipts),
        Err(ModulePlanError::Deployment(error)) if error.code() == DeployErrorCode::Unavailable
    ));
    let plan = bind(plan, &deployment("server", "server"))?;
    assert!(!released.get(), "a bound plan still holds the lease");
    drop(plan);
    assert!(released.get());

    let other = ArtifactIdentity {
        digest: sha256(b"another artifact")?,
        ..artifact.clone()
    };
    for (chart, expected) in [
        (None, DeployErrorCode::Unavailable),
        (Some(admitted(&other, &digest)), DeployErrorCode::Conflict),
        (
            Some(admitted(&artifact, &other.digest)),
            DeployErrorCode::Conflict,
        ),
    ] {
        assert_eq!(code(attempt(chart)?), Some(expected));
        assert!(released.get(), "a refused server releases its lease");
    }
    Ok(())
}

/// One anchored list that `count` aliases repeat.
fn aliases(items: usize, count: usize) -> String {
    format!(
        "base: &base [{}]\nlist: [{}]\n",
        vec!["x"; items].join(","),
        vec!["*base"; count].join(",")
    )
}

#[test]
#[trace("FR-181-AC-3")]
fn values_expand_aliases_only_within_the_limit() {
    assert!(Values::parse(aliases(10, 10).as_bytes()).is_ok());
    assert!(Values::parse(b"tagged: !custom {key: [1, 2.5, true, null, text]}\n").is_ok());
    let text = format!(
        "base: &base {}\nlist: [{}]\n",
        "x".repeat(1024 * 1024),
        ["*base"; 16].join(",")
    );
    for refused in [aliases(1_000, 1_000), text] {
        assert_eq!(
            code(Values::parse(refused.as_bytes())),
            Some(DeployErrorCode::Invalid)
        );
    }
}

/// One rendered pod for each way in which a chart can run as the account `operator`.
fn account_references() -> Vec<(&'static str, String)> {
    let deployment = |pod: &str| {
        object(
            "server",
            "apps/v1",
            "Deployment",
            "server",
            &format!("spec:\n  template:\n    spec: {pod}\n"),
        )
    };
    vec![
        ("workload", deployment("{serviceAccountName: operator}")),
        ("legacy field", deployment("{serviceAccount: operator}")),
        (
            "scheduled job",
            object(
                "server",
                "batch/v1",
                "CronJob",
                "server",
                "spec: {jobTemplate: {spec: {template: {spec: {serviceAccountName: operator}}}}}\n",
            ),
        ),
        (
            "inactive hook Pod",
            object(
                "server",
                "v1",
                "Pod",
                "server",
                "  annotations: {helm.sh/hook: test}\nspec: {serviceAccountName: operator}\n",
            ),
        ),
    ]
}

/// One rendered object for each way in which a chart can name the managed registry Secret.
fn registry_references() -> Vec<(&'static str, String)> {
    let workload = |pod: &str| {
        object(
            "server",
            "apps/v1",
            "Deployment",
            "server",
            &format!("spec:\n  template:\n    spec: {pod}\n"),
        )
    };
    let container = |fields: &str| {
        workload(&format!(
            "{{containers: [{{name: main, image: docker.io/demo:1, {fields}}}]}}"
        ))
    };
    vec![
        (
            "service account",
            object(
                "server",
                "v1",
                "ServiceAccount",
                "server",
                "imagePullSecrets: [{name: ghcr-creds}]\n",
            ),
        ),
        (
            "pull from GHCR",
            workload(
                "{imagePullSecrets: [{name: ghcr-creds}], containers: [{image: ghcr.io/demo:1}]}",
            ),
        ),
        (
            "pull from another registry",
            workload(
                "{imagePullSecrets: [{name: ghcr-creds}], containers: [{image: docker.io/demo:1}]}",
            ),
        ),
        (
            "volume",
            workload("{volumes: [{name: login, secret: {secretName: ghcr-creds}}]}"),
        ),
        (
            "projected volume",
            workload(
                "{volumes: [{name: login, projected: {sources: [{secret: {name: ghcr-creds}}]}}]}",
            ),
        ),
        (
            "secretKeyRef",
            container(
                "env: [{name: LOGIN, valueFrom: {secretKeyRef: {name: ghcr-creds, key: .dockerconfigjson}}}]",
            ),
        ),
        (
            "driver volume",
            workload("{volumes: [{name: login, csi: {nodePublishSecretRef: {name: ghcr-creds}}}]}"),
        ),
        (
            "init container",
            workload("{initContainers: [{envFrom: [{secretRef: {name: ghcr-creds}}]}]}"),
        ),
        (
            "envFrom",
            container("envFrom: [{secretRef: {name: ghcr-creds}}]"),
        ),
        (
            "scheduled job",
            object(
                "server",
                "batch/v1",
                "CronJob",
                "server",
                "spec: {jobTemplate: {spec: {template: {spec: {volumes: [{name: login, secret: {secretName: ghcr-creds}}]}}}}}\n",
            ),
        ),
        (
            "ingress",
            object(
                "server",
                "networking.k8s.io/v1",
                "Ingress",
                "server",
                "spec: {tls: [{secretName: ghcr-creds}]}\n",
            ),
        ),
        (
            "object name",
            object("server", "v1", "Secret", "ghcr-creds", ""),
        ),
        (
            "inactive hook Pod",
            object(
                "server",
                "v1",
                "Pod",
                "server",
                "  annotations: {helm.sh/hook: test}\nspec: {volumes: [{name: login, secret: {secretName: ghcr-creds}}]}\n",
            ),
        ),
    ]
}

/// Every form of a pod account is refused unless the release creates it or it is the default.
fn refuses_foreign_accounts(plan: &dyn Fn() -> Result<Plan, Box<dyn std::error::Error>>) -> Test {
    for (form, render) in account_references() {
        let error = bind(plan()?, &render)
            .err()
            .ok_or_else(|| format!("{form} was planned"))?;
        assert!(
            error.to_string().contains("ServiceAccount apps/operator"),
            "{form}: {error}"
        );
        let created = object("server", "v1", "ServiceAccount", "operator", "");
        let own = format!("{render}{created}");
        assert!(bind(plan()?, &own).is_ok(), "{form}");
        // A same-named account of another namespace is not the one the pod uses.
        let elsewhere = created.replace("metadata:\n", "metadata:\n  namespace: other\n");
        assert_ne!(elsewhere, created, "{form}");
        assert!(
            bind(plan()?, &format!("{render}{elsewhere}")).is_err(),
            "{form}"
        );
        let default = render.replace("operator", "default");
        assert!(bind(plan()?, &default).is_ok(), "{form}");
    }
    Ok(())
}

#[test]
#[trace("FR-181-AC-7", "FR-181-AC-8", "FR-181-AC-3")]
fn a_marketplace_chart_declares_no_credential_and_expands_within_the_limit() -> Test {
    let root = TempDir::new()?;
    let path = root.path().join("server.tgz");
    let contribution: ContributionRef = serde_json::from_value(serde_json::json!({
        "module": "fixture/module", "kind": "server", "name": "server",
    }))?;
    let artifact = ArtifactIdentity {
        source: CatalogSourceId::try_new("primary")?,
        module: contribution.module.clone(),
        version: "1.2.3".parse()?,
        platform: TargetPlatform::try_new("linux/x86_64")?,
        digest: sha256(b"module artifact")?,
    };
    let settings = BTreeMap::new();
    let attempt = |files: &[(&str, &[u8])]| -> Result<_, Box<dyn std::error::Error>> {
        let bytes = archive(files)?;
        write(&path, &bytes)?;
        let server = ActiveServer {
            scope: InstallScope::user(root.path())?,
            artifact: artifact.clone(),
            contribution: contribution.clone(),
            metadata: metadata(DeployableRole::Service)?,
            lease: (),
        }
        .pin()?;
        let digest = sha256(&bytes)?;
        Ok(defaults(&settings, |options| {
            plan_server(
                "fixture".to_owned(),
                ServerPackage {
                    server,
                    chart: Some(AdmittedChart {
                        artifact: &artifact,
                        contribution: &contribution,
                        digest: &digest,
                        archive: &path,
                    }),
                    defaults: None,
                    site: None,
                },
                options,
            )
        }))
    };
    let chart: (&str, &[u8]) = ("server/Chart.yaml", b"name: server\n");
    let contract = "server/ix-local.secrets.yaml";
    assert!(attempt(&[chart, (contract, b"secrets: []\n")])?.is_ok());

    let key = |source: &str| {
        format!(
            "secrets:\n  - name: login\n    keys:\n      - secretKey: token\n        {source}\n"
        )
    };
    let environment = key("env: [GITHUB_TOKEN]");
    for declared in [
        environment.clone(),
        key("valueFrom: {secretKeyRef: {namespace: other, name: login, key: token}}"),
        key("generate: uuidV4"),
        "secrets:\n  - name: login\n    type: dockerconfigjson\n    registries:\n      - {host: ghcr.io, passwordEnv: GITHUB_TOKEN}\n".to_owned(),
    ] {
        let result = attempt(&[chart, (contract, declared.as_bytes())])?;
        assert_eq!(code(result), Some(DeployErrorCode::Unavailable), "{declared}");
    }
    let bundled = attempt(&[
        chart,
        ("server/charts/child/Chart.yaml", b"name: child\n"),
        (
            "server/charts/child/ix-local.secrets.yaml",
            environment.as_bytes(),
        ),
    ])?;
    assert_eq!(code(bundled), Some(DeployErrorCode::Unavailable));

    let wide = aliases(1_000, 1_000);
    let annotated = format!("name: server\nannotations: {{}}\n{wide}");
    for files in [
        &[("server/Chart.yaml", annotated.as_bytes())][..],
        &[chart, (contract, wide.as_bytes())],
    ] {
        assert_eq!(code(attempt(files)?), Some(DeployErrorCode::Invalid));
    }

    refuses_foreign_accounts(&|| Ok(attempt(&[chart])??))?;

    for (form, render) in registry_references() {
        let refused = bind(attempt(&[chart])??, &render)
            .err()
            .and_then(|error| error.downcast::<DeployError>().ok())
            .map(|error| error.code());
        assert_eq!(refused, Some(DeployErrorCode::Unavailable), "{form}");
        // The same reference to another Secret needs one unless the release creates it.
        let other = render.replace("ghcr-creds", "server-login");
        let read_by_a_pod = !matches!(form, "ingress" | "object name");
        let foreign = bind(attempt(&[chart])??, &other);
        assert_eq!(foreign.is_err(), read_by_a_pod, "{form}");
        if let Err(error) = foreign {
            assert!(
                error.to_string().contains("/server-login"),
                "{form}: {error}"
            );
            let created = object("server", "v1", "Secret", "server-login", "");
            let own = format!("{other}{created}");
            assert!(bind(attempt(&[chart])??, &own).is_ok(), "{form}");
        }
    }
    Ok(())
}
