// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Helm and Kubernetes requests on the verified cluster context.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

use ix_cluster::{CommandRequest, Context, Executor, Program};
use ix_deploy::ReleaseName;
use ix_discovery::Namespace;
use ix_trace_rs::implements;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use serde_json::value::RawValue;
use zeroize::Zeroizing;

use crate::projection::{ReleaseView, Rules};
use crate::{Error, ErrorCode, FailedRevision, InstalledRelease};

const READ_LIMIT: Duration = Duration::from_secs(30);
const WRITE_LIMIT: Duration = Duration::from_secs(300);
const RELEASE_NAME: &str = "meta.helm.sh/release-name";
const RELEASE_NAMESPACE: &str = "meta.helm.sh/release-namespace";
const SERVICE: &str = "ix-service";
/// Entry values that a tunnel route changes.
const ROUTE_VALUES: [&str; 2] = ["exposeOnTunnel", "extraHosts"];

/// Bound request port. No argument or values file ever carries a credential.
pub(crate) struct Provider<'a, E: Executor> {
    pub(crate) executor: &'a E,
    context: &'a Context,
}

pub(crate) fn args<const N: usize>(parts: [&str; N]) -> Vec<OsString> {
    parts.into_iter().map(OsString::from).collect()
}

impl<'a, E: Executor> Provider<'a, E> {
    pub(crate) const fn new(executor: &'a E, context: &'a Context) -> Self {
        Self { executor, context }
    }

    fn run(
        &self,
        program: Program,
        mut args: Vec<OsString>,
        input: &[u8],
        timeout: Duration,
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        self.executor.check_cancelled()?;
        let (flag, name) = match program {
            Program::Helm => ("--kube-context", "Helm"),
            _ => ("--context", "Kubernetes"),
        };
        args.push(flag.into());
        args.push(self.context.name().into());
        let result = self.executor.execute(CommandRequest {
            program,
            args: &args,
            input,
            docker_host: None,
            kubeconfig: Some(self.context.kubeconfig().as_os_str()),
            timeout,
        })?;
        let stdout = Zeroizing::new(result.stdout);
        if result.code == Some(0) {
            Ok(stdout)
        } else {
            Err(Error::new(
                ErrorCode::Provider,
                format!("A {name} request on the selected cluster failed."),
            ))
        }
    }

    pub(crate) fn read(&self, args: Vec<OsString>) -> Result<Zeroizing<Vec<u8>>, Error> {
        self.run(Program::Kubectl, args, &[], READ_LIMIT)
    }

    pub(crate) fn write(&self, args: Vec<OsString>, input: &[u8]) -> Result<(), Error> {
        self.run(Program::Kubectl, args, input, READ_LIMIT)
            .map(drop)
    }

    pub(crate) fn read_helm(&self, args: Vec<OsString>) -> Result<Zeroizing<Vec<u8>>, Error> {
        self.run(Program::Helm, args, &[], READ_LIMIT)
    }

    pub(crate) fn write_helm(&self, args: Vec<OsString>) -> Result<(), Error> {
        self.run(Program::Helm, args, &[], WRITE_LIMIT).map(drop)
    }

    /// Every present release of the cluster, in any state short of uninstalled.
    pub(crate) fn releases(&self) -> Result<Vec<InstalledRelease>, Error> {
        #[derive(Deserialize)]
        struct Listed {
            name: String,
            namespace: String,
            revision: String,
            status: String,
            chart: String,
        }

        let output = self.read_helm(args([
            "list",
            "--all-namespaces",
            "--deployed",
            "--failed",
            "--pending",
            "--uninstalling",
            "--max",
            "0",
            "--output",
            "json",
        ]))?;
        let listed: Vec<Listed> = decode(&output)?;
        listed
            .into_iter()
            .map(|release| {
                Ok(InstalledRelease {
                    name: ReleaseName::try_new(&release.name).map_err(|_| malformed())?,
                    namespace: Namespace::try_new(&release.namespace).map_err(|_| malformed())?,
                    chart: release.chart,
                    revision: release.revision.parse().map_err(|_| malformed())?,
                    status: release.status,
                    failed: None,
                })
            })
            .collect()
    }

    /// Describe a listed release by the revision that `helm upgrade --reuse-values` starts from.
    ///
    /// That is the last deployed revision when the newest one failed.
    #[implements("FR-127-AC-5")]
    pub(crate) fn reusable(&self, latest: &InstalledRelease) -> Result<InstalledRelease, Error> {
        #[derive(Deserialize)]
        struct HistoryEntry {
            revision: u64,
            status: String,
            chart: String,
        }

        if latest.status != "failed" {
            return Ok(latest.clone());
        }
        let mut args = args(["history", latest.name.as_str(), "--namespace"]);
        args.push(latest.namespace.as_str().into());
        args.extend(["--output", "json"].map(Into::into));
        let history: Vec<HistoryEntry> = decode(&self.read_helm(args)?)?;
        let deployed = history
            .into_iter()
            .filter(|revision| revision.status == "deployed")
            .max_by_key(|revision| revision.revision);
        Ok(match deployed {
            Some(deployed) => InstalledRelease {
                chart: deployed.chart,
                revision: deployed.revision,
                status: deployed.status,
                failed: Some(FailedRevision {
                    revision: latest.revision,
                    chart: latest.chart.clone(),
                }),
                ..latest.clone()
            },
            None => latest.clone(),
        })
    }

    /// Require that reusing the described revision discards no other change of a failed one.
    #[implements("FR-127-AC-5")]
    pub(crate) fn admit_reuse(
        &self,
        release: &InstalledRelease,
        entry: Option<&str>,
    ) -> Result<(), Error> {
        let Some(failed) = &release.failed else {
            return Ok(());
        };
        let reused = self.values(release, release.revision)?;
        let latest = self.values(release, failed.revision)?;
        let path: Vec<&str> = entry.into_iter().chain([SERVICE, "ingress"]).collect();
        if failed.chart == release.chart
            && same_except(text(&reused)?, text(&latest)?, &path, &ROUTE_VALUES)
        {
            Ok(())
        } else {
            Err(Error::conflict(
                "The last Helm upgrade of this release failed with changes other than the tunnel \
                 route. Roll the release back with `helm rollback`, then repeat the command.",
            ))
        }
    }

    /// Require that upgrading to the package with the installed values changes no object.
    ///
    /// A chart name and version do not tell a published chart from a source build of it.
    #[implements("FR-183-AC-4")]
    pub(crate) fn prove_origin(
        &self,
        release: &InstalledRelease,
        chart: &Path,
    ) -> Result<(), Error> {
        #[derive(Deserialize)]
        struct Rendered {
            manifest: String,
        }

        let mut command = args(["upgrade", release.name.as_str()]);
        command.push(chart.into());
        command.extend(["--namespace", release.namespace.as_str()].map(Into::into));
        command.extend(["--reuse-values", "--dry-run=server", "--output", "json"].map(Into::into));
        let rendered = decode::<Rendered>(&self.read_helm(command)?)?;
        let rendered = Zeroizing::new(rendered.manifest);
        let mut command = args(["get", "manifest", release.name.as_str(), "--revision"]);
        command.push(release.revision.to_string().into());
        command.extend(["--namespace", release.namespace.as_str()].map(Into::into));
        let installed = self.read_helm(command)?;
        if text(&installed)?.trim() == rendered.trim() {
            Ok(())
        } else {
            Err(Error::new(
                ErrorCode::Unadmitted,
                format!(
                    "The release {} was not installed from the published chart {}, or its origin \
                     cannot be proven, so IX does not change its routing. Deploy it from its \
                     published chart with `ix local up` first.",
                    release.name.as_str(),
                    release.chart
                ),
            ))
        }
    }

    /// Computed values of one revision, which may hold application credentials.
    fn values(
        &self,
        release: &InstalledRelease,
        revision: u64,
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        let mut args = args(["get", "values", "--all", "--output", "json", "--revision"]);
        args.push(revision.to_string().into());
        args.push("--namespace".into());
        args.push(release.namespace.as_str().into());
        args.push(release.name.as_str().into());
        self.read_helm(args)
    }

    /// One computed value of the described revision, or `None` when it is absent or of another type.
    pub(crate) fn value<T: DeserializeOwned>(
        &self,
        release: &InstalledRelease,
        path: &str,
    ) -> Result<Option<T>, Error> {
        let values = self.values(release, release.revision)?;
        let mut section: &RawValue = serde_json::from_slice(&values).map_err(|_| malformed())?;
        for part in path.split('.') {
            match field(section, part) {
                Ok(Some(value)) => section = value,
                _ => return Ok(None),
            }
        }
        Ok(serde_json::from_str(section.get()).ok())
    }

    pub(crate) fn ingresses(&self) -> Result<Vec<Ingress>, Error> {
        #[derive(Deserialize)]
        struct List {
            items: Vec<Ingress>,
        }

        let output = self.read(args([
            "get",
            "ingresses.networking.k8s.io",
            "--all-namespaces",
            "--output",
            "json",
        ]))?;
        Ok(decode::<List>(&output)?.items)
    }

    /// Observe the tunnel-related values and host rules of one release entry.
    #[implements("FR-125-AC-2", "FR-127-AC-2")]
    pub(crate) fn view(
        &self,
        release: &InstalledRelease,
        entry: Option<&str>,
    ) -> Result<ReleaseView, Error> {
        let view = self.view_values(release, entry)?;
        let ingresses = self.ingresses()?;
        Ok(Self::with_ingresses(view, release, &ingresses))
    }

    pub(crate) fn view_values(
        &self,
        release: &InstalledRelease,
        entry: Option<&str>,
    ) -> Result<ReleaseView, Error> {
        let values = self.values(release, release.revision)?;
        decode_values(&values, release, entry)
    }

    #[implements("FR-212-AC-1", "FR-212-AC-2")]
    pub(crate) fn with_ingresses(
        &self,
        mut view: ReleaseView,
        release: &InstalledRelease,
        ingresses: &[Ingress],
    ) -> ReleaseView {
        let owned = |ingress: &Ingress| ingress.is_owned_by(release);
        let main = ingresses
            .iter()
            .find(|ingress| owned(ingress) && ingress.metadata.name == view.label);
        view.served = main.map(Ingress::hosts).unwrap_or_default();
        let companion = format!("{}-api-", view.label);
        view.neighbors = ingresses
            .iter()
            .filter(|ingress| {
                // API gateway routes of the entry repeat exactly the entry's own hosts.
                !(owned(ingress)
                    && (ingress.metadata.name == view.label
                        || (ingress.metadata.name.starts_with(&companion)
                            && ingress.hosts() == view.served)))
            })
            .map(|ingress| Rules {
                hosts: ingress.hosts(),
                catch_all: ingress.catches_all(),
                same_release: owned(ingress),
            })
            .collect();
        view
    }

    /// Change only the given values of a release at its installed chart version.
    #[implements("FR-127-AC-1")]
    pub(crate) fn upgrade(
        &self,
        release: &InstalledRelease,
        chart: &Path,
        overlay: &Value,
    ) -> Result<(), Error> {
        let file = values_file(overlay)?;
        let mut args = args(["upgrade", release.name.as_str()]);
        args.push(chart.into());
        args.extend(["--namespace", release.namespace.as_str(), "--reuse-values"].map(Into::into));
        args.push("--values".into());
        args.push(file.path().into());
        self.write_helm(args)
    }
}

/// Owner-only values document for one Helm call.
pub(crate) fn values_file(values: &Value) -> Result<tempfile::NamedTempFile, Error> {
    let failed = |_| {
        Error::new(
            ErrorCode::State,
            "Could not write a private Helm values file.",
        )
    };
    let mut file = tempfile::Builder::new()
        .prefix("ix-tunnel-")
        .suffix(".json")
        .tempfile()
        .map_err(failed)?;
    file.write_all(values.to_string().as_bytes())
        .and_then(|()| file.flush())
        .map_err(failed)?;
    Ok(file)
}

pub(crate) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(bytes).map_err(|_| malformed())
}

pub(crate) fn malformed() -> Error {
    Error::protocol("The cluster returned malformed tunnel evidence.")
}

#[derive(Default, Deserialize)]
pub(crate) struct Metadata {
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) namespace: String,
    #[serde(default)]
    pub(crate) annotations: BTreeMap<String, String>,
}

#[derive(Deserialize)]
pub(crate) struct Ingress {
    pub(crate) metadata: Metadata,
    spec: IngressSpec,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IngressSpec {
    #[serde(default)]
    default_backend: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    rules: Vec<IngressRule>,
}

#[derive(Deserialize)]
struct IngressRule {
    #[serde(default)]
    host: String,
}

impl Ingress {
    pub(crate) fn is_owned_by(&self, release: &InstalledRelease) -> bool {
        self.is_owned(release.name.as_str(), release.namespace.as_str())
    }

    pub(crate) fn is_owned(&self, name: &str, namespace: &str) -> bool {
        let is = |key: &str, value: &str| {
            self.metadata
                .annotations
                .get(key)
                .is_some_and(|found| found == value)
        };
        self.metadata.namespace == namespace
            && is(RELEASE_NAME, name)
            && is(RELEASE_NAMESPACE, namespace)
    }

    pub(crate) fn hosts(&self) -> BTreeSet<String> {
        self.spec
            .rules
            .iter()
            .filter(|rule| !rule.host.is_empty())
            .map(|rule| rule.host.clone())
            .collect()
    }

    fn catches_all(&self) -> bool {
        self.spec.default_backend.is_some()
            || self.spec.rules.iter().any(|rule| rule.host.is_empty())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServiceValues {
    #[serde(default)]
    fullname_override: Option<String>,
    ingress: IngressValues,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IngressValues {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    expose_on_tunnel: bool,
    #[serde(default)]
    extra_hosts: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GlobalValues {
    #[serde(default)]
    tunnel_base_domains: Vec<String>,
}

type Sections<'a> = BTreeMap<String, &'a RawValue>;

fn text(bytes: &[u8]) -> Result<&str, Error> {
    std::str::from_utf8(bytes).map_err(|_| malformed())
}

/// Borrowed text of one section, so that no value is copied out of the cleared buffer.
fn raw<'v>(sections: &Sections<'v>, name: &str) -> &'v str {
    sections
        .get(name)
        .copied()
        .map_or("null", |value: &'v RawValue| value.get())
}

/// Whether two value documents are equal apart from the owned keys at the end of `path`.
///
/// Helm copies `global` into every subchart, so its tunnel domains are left out at each level.
fn same_except(one: &str, other: &str, path: &[&str], owned: &[&str]) -> bool {
    if one == other {
        return true;
    }
    let sections = |text| serde_json::from_str::<Option<Sections<'_>>>(text);
    let (Ok(one), Ok(other)) = (sections(one), sections(other)) else {
        return false;
    };
    let (one, other) = (one.unwrap_or_default(), other.unwrap_or_default());
    one.keys().chain(other.keys()).all(|key| {
        let (path, owned): (&[&str], &[&str]) = match path.split_first() {
            None if owned.contains(&key.as_str()) => return true,
            _ if key == "global" => (&[], &["tunnelBaseDomains"]),
            Some((first, rest)) if *first == key.as_str() => (rest, owned),
            _ => (&[], &[]),
        };
        same_except(raw(&one, key), raw(&other, key), path, owned)
    })
}

/// One field of a values section. A null section or field counts as absent.
fn field<'v>(section: &'v RawValue, name: &str) -> Result<Option<&'v RawValue>, serde_json::Error> {
    let sections: Option<Sections<'v>> = serde_json::from_str(section.get())?;
    Ok(sections
        .and_then(|sections| sections.get(name).copied())
        .filter(|value| value.get() != "null"))
}

/// Whether a chart template would see the tunnel toggle of a service as set.
///
/// Values of an unexpected shape count as set, so that they cannot hide a published host.
#[implements("FR-127-AC-1")]
fn is_published(service: &RawValue) -> bool {
    let toggle = || -> Result<Option<&RawValue>, serde_json::Error> {
        match field(service, "ingress")? {
            Some(ingress) => field(ingress, "exposeOnTunnel"),
            None => Ok(None),
        }
    };
    toggle().map_or(true, |toggle| {
        toggle.is_some_and(|value| !matches!(value.get(), "false" | "0" | "\"\""))
    })
}

/// Pick the ingress values out of the computed release values.
///
/// Sections are borrowed from the cleared input buffer, so other values are never copied.
#[implements("FR-127-AC-1")]
fn decode_values(
    bytes: &[u8],
    release: &InstalledRelease,
    entry: Option<&str>,
) -> Result<ReleaseView, Error> {
    let unsupported = || {
        Error::conflict(
            "The installed chart has no supported ingress values for the selected entry.",
        )
    };
    let sections: Sections<'_> = serde_json::from_slice(bytes).map_err(|_| malformed())?;
    let service = |section: Option<&&RawValue>| -> Option<ServiceValues> {
        serde_json::from_str(section?.get()).ok()
    };
    let nested = |section: &RawValue| -> Option<ServiceValues> {
        let inner: Sections<'_> = serde_json::from_str(section.get()).ok()?;
        service(inner.get(SERVICE))
    };
    let selected = match entry {
        Some(entry) => sections.get(entry).and_then(|section| nested(section)),
        None => service(sections.get(SERVICE)),
    }
    .ok_or_else(unsupported)?;
    let own = entry.unwrap_or(SERVICE);
    let sibling_toggle = sections
        .iter()
        .filter(|(name, _)| *name != own)
        .filter_map(|(name, section)| {
            if name == SERVICE {
                Some(*section)
            } else {
                field(section, SERVICE).ok().flatten()
            }
        })
        .any(is_published);
    let global = match sections.get("global") {
        Some(global) => serde_json::from_str::<Option<GlobalValues>>(global.get())
            .map_err(|_| unsupported())?
            .unwrap_or_default(),
        None => GlobalValues::default(),
    };
    let label = selected
        .fullname_override
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| release.name.as_str().to_owned());
    Ok(ReleaseView {
        label,
        enabled: selected.ingress.enabled,
        toggle: selected.ingress.expose_on_tunnel,
        sibling_toggle,
        domains: global.tunnel_base_domains,
        extra_hosts: selected.ingress.extra_hosts,
        ..ReleaseView::default()
    })
}
