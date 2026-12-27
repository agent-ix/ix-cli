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
use crate::projection::Projection;
use crate::provider::{Ingress, with_ingresses};
use crate::state::{Exposure, Record};
use crate::{Authority, Classification, Error, ErrorCode, Hostname, InstalledRelease, LegacyEntry};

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
    ///
    /// # Errors
    /// Fails for the same reasons as [`Self::status`].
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
        let readable = match self.provider.ingresses() {
            Ok(ingresses) => Some(ingresses),
            Err(error) if error.code() == ErrorCode::Interrupted => return Err(error),
            Err(_) => None,
        };
        let ingresses = readable.as_deref().unwrap_or_default();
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
            let exposure = self.observe(record, &releases, readable.as_deref())?;
            if let ExposureState::Pending { kind } = exposure {
                pending.push(PendingExposure {
                    release: release.clone(),
                    kind,
                });
            }
            exposures.push(ExposureStatus {
                release: release.clone(),
                exposure,
            });
            let recorded = recorded_hosts(&record.exposure);
            hosts.extend(
                served(ingresses, name, namespace)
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
                hosts.extend(self.legacy_hosts(ingresses, release, entry));
            }
        }
        let summary = summarize(installed && workload == Workload::Ready, &exposures);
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

    /// Compare one record with the current release. `ingresses` is `None` if they are unreadable.
    fn observe(
        &self,
        record: &Record,
        releases: &[InstalledRelease],
        ingresses: Option<&[Ingress]>,
    ) -> Result<ExposureState, Error> {
        let projection = match &record.exposure {
            Exposure::Active(intent) => &intent.projection,
            Exposure::Applying { .. } => {
                return Ok(ExposureState::Pending {
                    kind: PendingKind::Application,
                });
            }
            Exposure::Removing { .. } => {
                return Ok(ExposureState::Pending {
                    kind: PendingKind::Removal,
                });
            }
        };
        let Some(ingresses) = ingresses else {
            return Ok(ExposureState::Unknown {
                reason: ExposureUnknownReason::Ingress,
            });
        };
        let drifted = |served: &BTreeSet<String>, values_match| ExposureState::Drifted {
            missing_hosts: projection
                .hosts()
                .filter(|host| !served.contains(host.as_str()))
                .map(|host| host.as_str().to_owned())
                .collect(),
            values_match,
        };
        let (name, namespace) = (record.key.name.as_str(), record.key.namespace.as_str());
        let Some(release) = releases.iter().find(|release| {
            release.name.as_str() == name && release.namespace.as_str() == namespace
        }) else {
            return Ok(drifted(
                &served(ingresses, name, namespace).collect(),
                false,
            ));
        };
        let view = match self
            .provider
            .view_values(release, projection.entry.as_deref())
        {
            Ok(view) => with_ingresses(view, release, ingresses),
            Err(error) if error.code() == ErrorCode::Interrupted => return Err(error),
            Err(_) => {
                return Ok(ExposureState::Unknown {
                    reason: ExposureUnknownReason::ReleaseValues,
                });
            }
        };
        if view.classify(Some(projection), projection) == Classification::Proposed {
            return Ok(ExposureState::Proven);
        }
        Ok(drifted(&view.served, view.holds_all(&projection.parts)))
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

/// Hosts that a record explains, including those of a change without a confirmed outcome.
fn recorded_hosts(exposure: &Exposure) -> BTreeSet<&str> {
    let projections = match exposure {
        Exposure::Active(intent) => vec![&intent.projection],
        Exposure::Applying { prior, proposed } => prior
            .iter()
            .chain([proposed])
            .map(|intent| &intent.projection)
            .collect(),
        Exposure::Removing { projection } => projection.iter().collect(),
    };
    projections
        .into_iter()
        .flat_map(Projection::hosts)
        .map(Hostname::as_str)
        .collect()
}

fn summarize(ready: bool, exposures: &[ExposureStatus]) -> StatusSummary {
    let mut states = exposures.iter().map(|row| &row.exposure);
    if states
        .clone()
        .any(|state| matches!(state, ExposureState::Unknown { .. }))
    {
        StatusSummary::Error {
            code: "tunnel_exposure_unknown".to_owned(),
        }
    } else if !ready {
        StatusSummary::Warning {
            code: "tunnel_not_ready".to_owned(),
        }
    } else if states.all(|state| matches!(state, ExposureState::Proven)) {
        StatusSummary::Success
    } else {
        StatusSummary::Warning {
            code: "tunnel_exposure_unproven".to_owned(),
        }
    }
}
