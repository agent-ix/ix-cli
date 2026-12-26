// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Read-only connector and routing observations (FR-125).

use std::collections::BTreeSet;

use ix_cluster::Executor;
use ix_lifecycle::EventSink;
use ix_trace_rs::implements;

use crate::connector::{NAMESPACE, RELEASE, Rollout};
use crate::controller::Tunnel;
use crate::events::{OperationEvents, TunnelEvent, TunnelOperation};
use crate::provider::Ingress;
use crate::state::Exposure;
use crate::{Authority, Error, Hostname, InstalledRelease, LegacyEntry};

/// Observed state of the connector Deployment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Workload {
    /// No connector Deployment exists.
    Absent,
    /// The current generation is not ready yet.
    Progressing,
    /// Every replica of the current generation is available.
    Ready,
    /// The rollout exceeded its deadline.
    Failed,
}

/// A public host that a release Ingress serves now.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ObservedHost {
    /// Host name.
    pub host: String,
    /// Release that serves it, as `<namespace>/<name>`.
    pub release: String,
    /// `false` for a host that matches only an unresolved legacy entry.
    pub managed: bool,
}

/// Kind of an unconfirmed change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PendingKind {
    /// An exposure change without a confirmed outcome.
    Application,
    /// A removal that is not complete.
    Removal,
}

/// A recorded change that is not confirmed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingExposure {
    /// Release of the change, as `<namespace>/<name>`.
    pub release: String,
    /// Kind of the change.
    pub kind: PendingKind,
}

/// Independent observations of the connector and its routes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StatusReport {
    /// Whether Helm reports the connector release.
    pub installed: bool,
    /// Connector workload state. Readiness does not confirm connectivity to Cloudflare.
    pub workload: Workload,
    /// Hosts that release Ingresses serve now.
    pub hosts: Vec<ObservedHost>,
    /// Unconfirmed changes.
    pub pending: Vec<PendingExposure>,
    /// Legacy entries that no release is bound to.
    pub unresolved_legacy: Vec<String>,
    /// Whether a credential of a removed connector remains recorded for cleanup.
    pub deferred_credential: bool,
}

impl<E: Executor, A: Authority> Tunnel<'_, E, A> {
    /// Observe the connector, its hosts and the recorded state without changing anything.
    ///
    /// Credentials are never requested.
    ///
    /// # Errors
    /// Fails when an observation is denied, unavailable or malformed. Such a failure never
    /// stands for absence.
    #[implements(
        "FR-125-AC-1",
        "FR-125-AC-2",
        "FR-125-AC-3",
        "FR-126-AC-3",
        "FR-124-AC-1"
    )]
    pub fn status(&self) -> Result<StatusReport, Error> {
        self.status_with_events(&mut |_| {})
    }

    /// Observe the connector and exposures, emitting only a final typed report.
    pub fn status_with_events(
        &self,
        sink: &mut dyn EventSink<TunnelEvent>,
    ) -> Result<StatusReport, Error> {
        let mut events = OperationEvents::new(TunnelOperation::Status, sink);
        let result = self.status_inner();
        if let Ok(status) = &result {
            events.report_mut().status = Some(status.clone());
        }
        events.finish(result.as_ref().err().map(Error::code));
        result
    }

    fn status_inner(&self) -> Result<StatusReport, Error> {
        let state = self.store.load()?;
        let releases = self.provider.releases()?;
        let installed = releases.iter().any(|release| {
            release.name.as_str() == RELEASE && release.namespace.as_str() == NAMESPACE
        });
        let workload = match self.provider.rollout()? {
            Rollout::Absent => Workload::Absent,
            Rollout::Progressing => Workload::Progressing,
            Rollout::Ready => Workload::Ready,
            Rollout::Failed => Workload::Failed,
        };
        let ingresses = self.provider.ingresses()?;
        let mut hosts = BTreeSet::new();
        let mut pending = Vec::new();
        for record in &state.exposures {
            if record.key.cluster != *self.identity {
                continue;
            }
            let (name, namespace) = (record.key.name.as_str(), record.key.namespace.as_str());
            let release = format!("{namespace}/{name}");
            let (projections, kind) = match &record.exposure {
                Exposure::Active(intent) => (vec![&intent.projection], None),
                Exposure::Applying { prior, proposed } => (
                    prior
                        .iter()
                        .map(|intent| &intent.projection)
                        .chain([&proposed.projection])
                        .collect(),
                    Some(PendingKind::Application),
                ),
                Exposure::Removing { projection } => {
                    (projection.iter().collect(), Some(PendingKind::Removal))
                }
            };
            pending.extend(kind.map(|kind| PendingExposure {
                release: release.clone(),
                kind,
            }));
            let recorded: BTreeSet<&str> = projections
                .into_iter()
                .flat_map(crate::Projection::hosts)
                .map(Hostname::as_str)
                .collect();
            hosts.extend(
                served(&ingresses, name, namespace)
                    .filter(|host| recorded.contains(host.as_str()))
                    .map(|host| ObservedHost {
                        host,
                        release: release.clone(),
                        managed: true,
                    }),
            );
        }
        let unresolved = self.unresolved_legacy(&state);
        let mut unresolved_legacy = Vec::new();
        for (name, entry) in unresolved {
            unresolved_legacy.push(name.to_owned());
            for release in releases
                .iter()
                .filter(|release| release.name.as_str() == name)
            {
                hosts.extend(self.legacy_hosts(&ingresses, release, entry));
            }
        }
        Ok(StatusReport {
            installed,
            workload,
            hosts: hosts.into_iter().collect(),
            pending,
            unresolved_legacy,
            deferred_credential: state.cleanup(self.identity).is_some(),
        })
    }

    /// Served hosts of a release that an unresolved legacy entry of the same name explains.
    fn legacy_hosts(
        &self,
        ingresses: &[Ingress],
        release: &InstalledRelease,
        entry: &LegacyEntry,
    ) -> Vec<ObservedHost> {
        let suffix = format!(".{}", self.settings.domain_text());
        served(ingresses, release.name.as_str(), release.namespace.as_str())
            .filter(|host| host.ends_with(&suffix) || entry.hostname.as_ref() == Some(host))
            .map(|host| ObservedHost {
                host,
                release: format!("{}/{}", release.namespace.as_str(), release.name.as_str()),
                managed: false,
            })
            .collect()
    }
}

fn served<'i>(
    ingresses: &'i [Ingress],
    name: &'i str,
    namespace: &'i str,
) -> impl Iterator<Item = String> + 'i {
    ingresses
        .iter()
        .filter(move |ingress| ingress.is_owned(name, namespace))
        .flat_map(Ingress::hosts)
}
