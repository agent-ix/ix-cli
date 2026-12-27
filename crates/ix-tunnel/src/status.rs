// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Read-only connector and routing observations (FR-125).

use std::collections::BTreeSet;

use ix_cluster::Executor;
use ix_lifecycle::EventSink;
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};

use crate::connector::{NAMESPACE, RELEASE, Rollout};
use crate::controller::Tunnel;
use crate::events::{OperationEvents, TunnelEvent, TunnelOperation};
use crate::provider::Ingress;
use crate::state::Exposure;
use crate::{Authority, Error, ErrorCode, Hostname, InstalledRelease, LegacyEntry};

/// Observed state of the connector Deployment.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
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
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedHost {
    /// Host name.
    pub host: String,
    /// Release that serves it, as `<namespace>/<name>`.
    pub release: String,
    /// `false` for a host that matches only an unresolved legacy entry.
    pub managed: bool,
}

/// Kind of an unconfirmed change.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingKind {
    /// An exposure change without a confirmed outcome.
    Application,
    /// A removal that is not complete.
    Removal,
}

/// A recorded change that is not confirmed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PendingExposure {
    /// Release of the change, as `<namespace>/<name>`.
    pub release: String,
    /// Kind of the change.
    pub kind: PendingKind,
}

/// Why an active exposure could not be proven from the cluster response.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExposureUnknownReason {
    /// Helm values for the release were unreadable or undecodable.
    ReleaseValues,
    /// The cluster's Ingress list was unreadable or undecodable.
    Ingress,
}

/// Current proof state of one recorded exposure.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ExposureState {
    /// The recorded values and all recorded hosts are observed.
    Proven,
    /// Recorded values or hosts differ from the current release.
    Drifted {
        /// Recorded hosts not served by the release now.
        missing_hosts: Vec<String>,
        /// Whether the release values still contain the recorded route.
        values_match: bool,
    },
    /// A change was written but has no conclusive outcome.
    Pending {
        /// Pending change kind.
        kind: PendingKind,
    },
    /// The cluster did not provide enough evidence to classify the exposure.
    Unknown {
        /// Stable evidence category that prevented classification.
        reason: ExposureUnknownReason,
    },
}

/// One recorded exposure and its current proof state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExposureStatus {
    /// Release of the record, as `<namespace>/<name>`.
    pub release: String,
    /// Current proof state.
    pub exposure: ExposureState,
}

/// Whether the status command may report success, a warning or an unreadable exposure.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StatusSummary {
    /// The connector is ready and every selected-instance exposure is proven.
    Success,
    /// The command completed, but readiness or exposure proof is incomplete.
    Warning {
        /// Stable warning code.
        code: String,
    },
    /// An exposure could not be read or decoded.
    Error {
        /// Stable failure code.
        code: String,
    },
}

/// Independent observations of the connector and its routes.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TunnelStatus {
    /// Whether Helm reports the connector release.
    pub installed: bool,
    /// Connector workload state. Readiness does not confirm connectivity to Cloudflare.
    pub workload: Workload,
    /// Hosts that release Ingresses serve now.
    pub hosts: Vec<ObservedHost>,
    /// Unconfirmed changes.
    pub pending: Vec<PendingExposure>,
    /// Every exposure record of the selected cluster instance.
    pub exposures: Vec<ExposureStatus>,
    /// Number of records retained for an earlier instance of this cluster.
    pub replaced_instance_records: usize,
    /// Legacy entries that no release is bound to.
    pub unresolved_legacy: Vec<String>,
    /// Whether a credential of a removed connector remains recorded for cleanup.
    pub deferred_credential: bool,
    /// Result summary shared by text and JSON output.
    pub summary: StatusSummary,
}

/// Compatibility name for [`TunnelStatus`].
pub type StatusReport = TunnelStatus;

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
        "FR-124-AC-1",
        "FR-212-AC-1",
        "FR-212-AC-2",
        "FR-212-AC-3",
        "FR-212-AC-4"
    )]
    pub fn status(&self) -> Result<TunnelStatus, Error> {
        self.status_with_events(&mut |_| {})
    }

    /// Observe the connector and exposures, emitting only a final typed report.
    pub fn status_with_events(
        &self,
        sink: &mut dyn EventSink<TunnelEvent>,
    ) -> Result<TunnelStatus, Error> {
        let mut events = OperationEvents::new(TunnelOperation::Status, sink);
        let result = self.status_inner();
        if let Ok(status) = &result {
            events.report_mut().status = Some(status.clone());
        }
        events.finish(result.as_ref().err().map(Error::code));
        result
    }

    fn status_inner(&self) -> Result<TunnelStatus, Error> {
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
        let (ingresses, ingress_unreadable) = match self.provider.ingresses() {
            Ok(ingresses) => (ingresses, false),
            Err(error) if error.code() == ErrorCode::Interrupted => return Err(error),
            Err(_) => (Vec::new(), true),
        };
        let mut hosts = BTreeSet::new();
        let mut pending = Vec::new();
        let mut exposures = Vec::new();
        let replaced_instance_records = state
            .exposures
            .iter()
            .filter(|record| self.identity.replaces(&record.key.cluster))
            .count();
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
            let exposure = match &record.exposure {
                Exposure::Applying { .. } => ExposureState::Pending {
                    kind: PendingKind::Application,
                },
                Exposure::Removing { .. } => ExposureState::Pending {
                    kind: PendingKind::Removal,
                },
                Exposure::Active(intent) => {
                    let release_record = releases.iter().find(|candidate| {
                        candidate.name.as_str() == name && candidate.namespace.as_str() == namespace
                    });
                    if ingress_unreadable {
                        ExposureState::Unknown {
                            reason: ExposureUnknownReason::Ingress,
                        }
                    } else if let Some(release_record) = release_record {
                        match self
                            .provider
                            .view_values(release_record, intent.projection.entry.as_deref())
                        {
                            Ok(view) => {
                                let view =
                                    self.provider
                                        .with_ingresses(view, release_record, &ingresses);
                                let values_match = view.holds_all(&intent.projection.parts);
                                let observed =
                                    view.classify(Some(&intent.projection), &intent.projection);
                                if observed == crate::Classification::Proposed {
                                    ExposureState::Proven
                                } else {
                                    let missing_hosts = intent
                                        .projection
                                        .hosts()
                                        .filter(|host| !view.served.contains(host.as_str()))
                                        .map(|host| host.as_str().to_owned())
                                        .collect();
                                    ExposureState::Drifted {
                                        missing_hosts,
                                        values_match,
                                    }
                                }
                            }
                            Err(error) if error.code() == ErrorCode::Interrupted => {
                                return Err(error);
                            }
                            Err(_) => ExposureState::Unknown {
                                reason: ExposureUnknownReason::ReleaseValues,
                            },
                        }
                    } else {
                        let served = served(&ingresses, name, namespace).collect::<BTreeSet<_>>();
                        let missing_hosts = intent
                            .projection
                            .hosts()
                            .filter(|host| !served.contains(host.as_str()))
                            .map(|host| host.as_str().to_owned())
                            .collect();
                        ExposureState::Drifted {
                            missing_hosts,
                            values_match: false,
                        }
                    }
                }
            };
            exposures.push(ExposureStatus {
                release: release.clone(),
                exposure,
            });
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
        let summary = if exposures
            .iter()
            .any(|row| matches!(row.exposure, ExposureState::Unknown { .. }))
        {
            StatusSummary::Error {
                code: "tunnel_exposure_unknown".to_owned(),
            }
        } else if installed
            && workload == Workload::Ready
            && exposures
                .iter()
                .all(|row| matches!(row.exposure, ExposureState::Proven))
        {
            StatusSummary::Success
        } else {
            StatusSummary::Warning {
                code: if installed && workload == Workload::Ready {
                    "tunnel_exposure_unproven".to_owned()
                } else {
                    "tunnel_not_ready".to_owned()
                },
            }
        };
        Ok(TunnelStatus {
            installed,
            workload,
            hosts: hosts.into_iter().collect(),
            pending,
            exposures,
            replaced_instance_records,
            unresolved_legacy,
            deferred_credential: state.cleanup(self.identity).is_some(),
            summary,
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
