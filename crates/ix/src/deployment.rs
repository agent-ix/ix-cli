// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Host composition for target-bound deployment planning.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::ArgMatches;
use ix_cluster::{Cluster, Environment, SystemExecutor, Target};
use ix_config::{ConfigRoots, ConfigStore, LOCAL, LocalIngress};
use ix_deploy::{
    Change, DeployError, DeployErrorCode, DesiredRelease, Helm, ImageOptions, ImagePackage, Plan,
    ReleaseName, ReleaseObservation, SourceOptions, SourceRequest, plan_image, plan_source,
    read_values,
};
use ix_discovery::{
    Chart, ChartCache, ChartSource, DeployableRole, DiscoveryError, DiscoveryErrorCode,
    DiscoveryMode, GhcrOrganization, Namespace,
};
use ix_trace_rs::implements;

use crate::diagnostics::HostError;
use crate::dispatch::{InvocationOutput, write_output};

#[implements("FR-105-AC-1", "FR-106-AC-4", "FR-114-AC-1", "FR-114-AC-2")]
pub(crate) fn run(
    args: &ArgMatches,
    output: &mut InvocationOutput<'_, '_, impl Write, impl Write>,
) -> Result<ExitCode, HostError> {
    let roots = crate::config::invocation_roots(args)?;
    let names = collected(args, "services");
    if names.is_empty() {
        return Err(unavailable("Deployment planning requires explicitly named releases.").into());
    }
    let namespace = args
        .get_one::<String>("namespace")
        .map(|name| Namespace::try_new(name.trim()))
        .transpose()
        .map_err(|_| invalid("Invalid requested deployment namespace."))?;
    let tags = Tags {
        include: collected(args, "include-tag"),
        exclude: collected(args, "exclude-tag"),
    };
    let from_source = args.get_flag("from-source") || args.get_flag("src");
    let snapshot = ConfigStore::new(roots.clone(), &[LOCAL])?.snapshot(
        "local",
        &|name: &str| env::var_os(name),
        &[],
    )?;
    let ingress = LocalIngress::resolve(&snapshot, &|name: &str| env::var_os(name))?;
    let settings = helm_values(ingress);
    let home = home::home_dir()
        .ok_or_else(|| unavailable("Could not resolve the local deployment home."))?;
    let target = Target::try_new(env::var_os("IX_KIND_CLUSTER_NAME").as_deref())?;
    let lock_root = home.join(".cache/ix/cluster-locks");
    let development_root =
        env::var_os("IX_DEV_DIR").map_or_else(|| home.join("dev"), PathBuf::from);
    let docker_context = env::var_os("DOCKER_CONTEXT").filter(|value| !value.is_empty());
    let docker_host = env::var_os("DOCKER_HOST").filter(|value| !value.is_empty());
    let kubeconfig = env::var_os("KUBECONFIG").filter(|value| !value.is_empty());
    let executor = SystemExecutor::process()?;
    let cluster = Cluster::connect(
        &executor,
        target,
        Environment {
            docker_context: docker_context.as_deref(),
            docker_host: docker_host.as_deref(),
            kubeconfig: kubeconfig.as_deref(),
            lock_root: &lock_root,
        },
    )?;
    let bound = cluster.deployment_context()?;
    let tag = args.get_one::<String>("tag").map(String::as_str);
    let plan = if from_source {
        let names = names
            .iter()
            .map(|name| ReleaseName::try_new(name))
            .collect::<Result<Vec<_>, _>>()?;
        let profile = env::var("IX_PROFILE")
            .unwrap_or_else(|_| "local".to_owned())
            .to_ascii_lowercase();
        let configured_tag = env::var("IX_IMAGE_TAG").unwrap_or_else(|_| "latest".to_owned());
        plan_source(SourceRequest {
            cluster: bound.identity(),
            development_root: &development_root,
            config_root: roots.user(),
            names: &names,
            options: SourceOptions {
                namespace,
                include_tags: &tags.include,
                exclude_tags: &tags.exclude,
                profile: &profile,
                image_tag: tag.unwrap_or(&configured_tag),
                settings: &settings,
                refresh: args.get_flag("refresh"),
                offline: args.get_flag("offline"),
            },
        })?
    } else {
        cached_images(
            &roots,
            bound.identity(),
            &names,
            &tags,
            namespace,
            tag,
            &settings,
        )?
    };
    let helm = Helm::new(&executor);
    let preview = if args.get_flag("diff") {
        let mut observe = |release: &DesiredRelease| {
            helm.observe(bound.context(), release)
                .unwrap_or(ReleaseObservation::Unknown)
        };
        plan.preview(Some(&mut observe))?
    } else {
        plan.preview(None)?
    };
    if args.get_flag("dry-run") {
        for release in plan.releases() {
            helm.render(release)?;
        }
    }
    if !(args.get_flag("plan") || args.get_flag("diff") || args.get_flag("dry-run")) {
        return Err(unavailable(
            "This build does not have a guarded Helm writer. Use --plan, --diff or --dry-run.",
        )
        .into());
    }
    if args.get_flag("expose") {
        return Err(unavailable("Tunnel exposure requires the separate tunnel provider.").into());
    }
    if args.get_flag("json") {
        let mut json = ix_cli_kit::json::encode_canonical(&preview, false)
            .map_err(HostError::OutputEncoding)?;
        json.push('\n');
        return write_output(output.stdout, json.as_bytes());
    }
    let mut text = format!("Local cluster {}\n", bound.target().name());
    use std::fmt::Write as _;
    for row in preview {
        let change = match row.change {
            None => "planned",
            Some(Change::Install) => "install",
            Some(Change::Upgrade) => "upgrade",
            Some(Change::Observe) => "observe",
            Some(Change::Unchanged) => "unchanged",
            Some(Change::Indeterminate) => "indeterminate",
        };
        let _ = writeln!(
            text,
            "{change} {}/{} ({})",
            row.key.namespace(),
            row.key.name().as_str(),
            row.provenance
        );
        if let Some(path) = row.site_path {
            let _ = writeln!(text, "Site values: {}", path.display());
        }
        for prerequisite in row.prerequisites {
            let _ = writeln!(text, "Requires {prerequisite}");
        }
    }
    write_output(output.stdout, text.as_bytes())
}

fn collected(args: &ArgMatches, name: &str) -> Vec<String> {
    args.get_many::<String>(name)
        .into_iter()
        .flatten()
        .cloned()
        .collect()
}

struct Tags {
    include: Vec<String>,
    exclude: Vec<String>,
}

impl Tags {
    fn matches(&self, tags: &[String]) -> bool {
        self.include.iter().all(|tag| tags.contains(tag))
            && self.exclude.iter().all(|tag| !tags.contains(tag))
    }
}

struct OfflineCharts;

impl ChartSource for OfflineCharts {
    fn discover(&self, _: &GhcrOrganization) -> Result<Vec<Chart>, DiscoveryError> {
        Err(DiscoveryError::new(
            DiscoveryErrorCode::OfflineCacheMiss,
            "The deployment preview uses cached chart metadata.",
        ))
    }
}

fn cached_images(
    roots: &ConfigRoots,
    cluster: String,
    names: &[String],
    tags: &Tags,
    namespace: Option<Namespace>,
    image_tag: Option<&str>,
    settings: &BTreeMap<String, String>,
) -> Result<Plan, DeployError> {
    let org = env::var("IX_ORG").unwrap_or_else(|_| "agent-ix".to_owned());
    let org = GhcrOrganization::try_new(&org).map_err(|_| invalid("Invalid GHCR organization."))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| unavailable("The current time cannot validate a chart cache."))?
        .as_secs();
    let cache = roots.cache().join("deployments");
    let discovery = ChartCache::new(cache.join("metadata"))
        .load(&OfflineCharts, &org, DiscoveryMode::Offline, now)
        .map_err(|error| unavailable(error.to_string()))?;
    let mut packages = Vec::new();
    let mut paths = Vec::new();
    for selected in names {
        let matching = discovery
            .charts
            .iter()
            .filter(|chart| {
                selected == chart.pin.repository.name()
                    || *selected
                        == format!(
                            "oci://ghcr.io/{}/{}",
                            chart.pin.organization, chart.pin.repository
                        )
            })
            .collect::<Vec<_>>();
        let [chart] = matching.as_slice() else {
            return Err(invalid(
                "An image chart selection is missing or ambiguous in the cached catalog.",
            ));
        };
        if chart.metadata.role == DeployableRole::Service && !tags.matches(&chart.metadata.tags) {
            return Err(invalid(
                "A selected image service does not match the requested tag filters.",
            ));
        }
        let name = ReleaseName::try_new(chart.pin.repository.name())?;
        let values_path = roots
            .user()
            .join("values.d")
            .join(format!("{}.yaml", name.as_str()));
        let values = read_values(&values_path)?.map(|values| (values_path, values));
        let digest = chart
            .pin
            .digest
            .as_str()
            .strip_prefix("sha256:")
            .ok_or_else(|| invalid("Unknown OCI digest algorithm."))?;
        let directory = cache.join("charts").join(digest);
        paths.push((
            *chart,
            directory.join("manifest.json"),
            directory.join("chart.tgz"),
            values,
        ));
    }
    for (chart, manifest, archive, values) in &mut paths {
        packages.push(ImagePackage {
            chart,
            manifest,
            archive,
            site: values.take(),
        });
    }
    let children = if tags.include.is_empty() && tags.exclude.is_empty() {
        None
    } else {
        Some(
            discovery
                .charts
                .iter()
                .filter(|chart| tags.matches(&chart.metadata.tags))
                .filter_map(|chart| ReleaseName::try_new(chart.pin.repository.name()).ok())
                .collect::<BTreeSet<_>>(),
        )
    };
    plan_image(
        cluster,
        packages,
        &ImageOptions {
            namespace,
            image_tag,
            settings,
            children: children.as_ref(),
        },
    )
}

fn helm_values(ingress: LocalIngress) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    values.insert(
        "global.imageRegistry".to_owned(),
        env::var("IX_IMAGE_REGISTRY").unwrap_or_else(|_| "ghcr.io/agent-ix".to_owned()),
    );
    if let Some((primary, extra)) = ingress.hosts.split_first() {
        values.insert("global.internalBaseDomain".to_owned(), primary.clone());
        for (index, hostname) in extra.iter().enumerate() {
            values.insert(
                format!("global.extraBaseDomains[{index}]"),
                hostname.clone(),
            );
        }
    }
    if ingress.external_host_enabled
        && let Some(domain) = ingress.external_base_domain
    {
        values.insert("global.enableExternalHost".to_owned(), "true".to_owned());
        values.insert("global.externalBaseDomain".to_owned(), domain);
    }
    if let Some(url) = ingress.public_base_url {
        values.insert("global.publicBaseUrl".to_owned(), url);
    }
    values
}

fn invalid(message: &'static str) -> DeployError {
    DeployError::new(DeployErrorCode::Invalid, message)
}

fn unavailable(message: impl Into<Box<str>>) -> DeployError {
    DeployError::new(DeployErrorCode::Unavailable, message)
}
