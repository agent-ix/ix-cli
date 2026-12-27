// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Exposure changes, removal and reconciliation on one verified cluster (FR-126 through FR-129).

use std::collections::BTreeSet;

use ix_cluster::{ClusterIdentity, Context, Executor};
use ix_deploy::ReleaseName;
use ix_discovery::Namespace;
use ix_lifecycle::EventSink;
use ix_trace_rs::implements;
use serde_json::Value;

use crate::events::{
    ExposureLifecycleState, OperationEvents, TunnelEvent, TunnelOperation, TunnelOutcome,
};
use crate::projection::{Entry, ReleaseView};
use crate::provider::Provider;
use crate::state::{Document, Exposure, Intent, Record};
use crate::{
    AdmittedChart, Authority, Classification, ConnectorOutcome, Credentials, DesiredHost, Error,
    ErrorCode, Hostname, InstalledRelease, LegacyEntry, LegacyScope, Projection, ReleaseKey, Route,
    RoutingAdmission, Settings, StateStore,
};

/// Operator selection of one release.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Selector {
    /// Exact release name.
    pub name: ReleaseName,
    /// Namespace, needed when several releases share the name.
    pub namespace: Option<Namespace>,
    /// Explicit binding of a name-only legacy entry.
    pub legacy: Option<LegacyScope>,
}

/// Whether an exposure needed a change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExposeOutcome {
    /// The requested route was already in place.
    Unchanged,
    /// Helm and the observed routing confirm the requested route.
    Applied,
}

/// Confirmed exposure of one release.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Exposed {
    /// Release that serves the host.
    pub key: ReleaseKey,
    /// Public host name.
    pub host: Hostname,
    /// Whether the release was changed.
    pub outcome: ExposeOutcome,
}

/// Confirmed removal of one exposure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnexposeOutcome {
    /// Release that no longer serves the exposure.
    pub key: ReleaseKey,
    /// Host names that were withdrawn. Empty when no owned route was found.
    pub hosts: Vec<Hostname>,
}

/// Reconciliation result of one recorded or legacy exposure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RowOutcome {
    /// The recorded route is in place and admitted.
    Healthy(Hostname),
    /// The route was brought to the current intent.
    Applied(Hostname),
    /// A recorded removal is complete.
    Removed,
    /// Nothing was attempted, for the given reason.
    Skipped(&'static str),
    /// An application is recorded without a confirmed outcome. The observation is given.
    Pending(Classification),
    /// The reconciliation failed and the recorded intent is preserved.
    Failed(Error),
}

/// One row of a reconciliation report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReconcileRow {
    /// Release or legacy entry name.
    pub name: String,
    /// Namespace of a bound release.
    pub namespace: Option<Namespace>,
    /// Result for this release.
    pub outcome: RowOutcome,
}

/// Result of a tunnel start.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StartReport {
    /// Confirmed connector result. It says nothing about connectivity to Cloudflare.
    pub connector: ConnectorOutcome,
    /// Result for every recorded or legacy exposure of the cluster.
    pub rows: Vec<ReconcileRow>,
}

impl StartReport {
    /// Whether any exposure failed or stays pending.
    #[must_use]
    #[implements("FR-129-AC-2")]
    pub fn is_incomplete(&self) -> bool {
        self.rows
            .iter()
            .any(|row| matches!(row.outcome, RowOutcome::Failed(_) | RowOutcome::Pending(_)))
    }
}

/// Tunnel operations on one verified cluster instance.
///
/// The caller holds the cluster's mutation lease for every operation except
/// [`Tunnel::status`]. That lease is the guard for each release of the cluster.
pub struct Tunnel<'a, E: Executor, A: Authority> {
    pub(crate) provider: Provider<'a, E>,
    pub(crate) identity: &'a ClusterIdentity,
    pub(crate) settings: &'a Settings<'a>,
    pub(crate) store: &'a StateStore,
    pub(crate) authority: &'a A,
}

/// Everything needed to bring one release to a requested host.
struct Plan<'p> {
    key: ReleaseKey,
    release: &'p InstalledRelease,
    chart: AdmittedChart,
    view: ReleaseView,
    host: DesiredHost,
    prior: Option<Intent>,
    legacy: Option<LegacyEntry>,
}

impl<'a, E: Executor, A: Authority> Tunnel<'a, E, A> {
    /// Bind the operations to a verified cluster, its settings, its state and its admissions.
    #[must_use]
    pub const fn new(
        executor: &'a E,
        (identity, context): (&'a ClusterIdentity, &'a Context),
        settings: &'a Settings<'a>,
        store: &'a StateStore,
        authority: &'a A,
    ) -> Self {
        Self {
            provider: Provider::new(executor, context),
            identity,
            settings,
            store,
            authority,
        }
    }

    /// Publish one release under its derived or an explicit host name.
    ///
    /// # Errors
    /// Refuses an ambiguous or absent release, an unresolved legacy entry, a missing admission
    /// or a conflicting route before any write. A failure after the pending record was written
    /// keeps that record.
    #[implements("FR-126-AC-2", "FR-127-AC-2", "FR-127-AC-4")]
    pub fn expose(
        &self,
        selector: &Selector,
        hostname: Option<Hostname>,
    ) -> Result<Exposed, Error> {
        self.expose_with_events(selector, hostname, &mut |_| {})
    }

    /// Expose one release and emit typed lifecycle events into `sink`.
    ///
    /// The sink owns consumer failures. They do not change provider effects or the result.
    ///
    /// # Errors
    /// Fails for the same reasons as [`Self::expose`].
    pub fn expose_with_events(
        &self,
        selector: &Selector,
        hostname: Option<Hostname>,
        sink: &mut dyn EventSink<TunnelEvent>,
    ) -> Result<Exposed, Error> {
        let mut events = OperationEvents::new(TunnelOperation::Expose, sink);
        let result = self.expose_inner(selector, hostname, &mut events);
        if let Ok(exposed) = &result {
            let report = events.report_mut();
            report.release = Some(exposed.key.clone());
            report.exposure = Some(ExposureLifecycleState::Active);
            report.host = Some(exposed.host.as_str().to_owned());
            report.outcome = Some(match exposed.outcome {
                ExposeOutcome::Applied => TunnelOutcome::Applied,
                ExposeOutcome::Unchanged => TunnelOutcome::Unchanged,
            });
        }
        events.finish(result.as_ref().err().map(Error::code));
        result
    }

    fn expose_inner(
        &self,
        selector: &Selector,
        hostname: Option<Hostname>,
        events: &mut OperationEvents<'_>,
    ) -> Result<Exposed, Error> {
        let releases = self.provider.releases()?;
        let state = self.store.load()?;
        let key = self.select(selector, &releases, &[])?;
        let release = &self
            .installed(&releases, &key)?
            .ok_or_else(|| absent(&key))?;
        let record = state.record(&key);
        events.report_mut().release = Some(key.clone());
        let legacy = self.bind_legacy(selector, &key, &state)?;
        let adopted = record.is_none().then_some(legacy.as_ref()).flatten();
        let host = match (
            hostname,
            adopted.and_then(|entry| entry.hostname.as_deref()),
        ) {
            (Some(host), _) => DesiredHost::Explicit(host),
            (None, Some(host)) => DesiredHost::Explicit(Hostname::try_new(host)?),
            (None, None) => DesiredHost::Derived,
        };
        let chart = self.installed_chart(release)?;
        let view = self.provider.view(release, chart.entry.as_deref())?;
        let observed = match record.map(|record| &record.exposure) {
            Some(Exposure::Active(intent))
                if view.classify(Some(&intent.projection), &intent.projection)
                    != Classification::Proposed =>
            {
                ExposureLifecycleState::Drifted
            }
            Some(exposure) => lifecycle_state(exposure),
            None => ExposureLifecycleState::Unexposed,
        };
        events.observed(&key, observed);
        let prior = match record.map(|record| &record.exposure) {
            None => match adopted {
                Some(entry) => self.legacy_projection(release, &chart, &view, entry)?,
                None => None,
            }
            .map(|projection| Intent {
                host: host.clone(),
                projection,
            }),
            Some(Exposure::Active(intent)) => Some(intent.clone()),
            Some(Exposure::Applying { prior, proposed }) => {
                confirmed(&view, prior.as_ref(), proposed)?.cloned()
            }
            Some(Exposure::Removing { .. }) => {
                return Err(Error::new(
                    ErrorCode::Pending,
                    "A removal of this exposure is recorded. Complete it with `ix tunnel \
                     unexpose` first.",
                ));
            }
        };
        let (host, outcome) = self.converge(
            Plan {
                key: key.clone(),
                release,
                chart,
                view,
                host,
                prior,
                legacy,
            },
            record,
            Some(events),
        )?;
        Ok(Exposed { key, host, outcome })
    }

    /// Withdraw exactly the route that one exposure owns.
    ///
    /// # Errors
    /// Refuses an unresolved or changed legacy entry and inconclusive ownership before any
    /// write. Once removal is recorded, a failure keeps the removal pending.
    #[implements("FR-128-AC-1", "FR-128-AC-3", "FR-128-AC-4")]
    pub fn unexpose(&self, selector: &Selector) -> Result<UnexposeOutcome, Error> {
        self.unexpose_with_events(selector, &mut |_| {})
    }

    /// Withdraw one release route and emit typed lifecycle events into `sink`.
    ///
    /// The sink owns consumer failures. They do not change provider effects or the result.
    ///
    /// # Errors
    /// Fails for the same reasons as [`Self::unexpose`].
    pub fn unexpose_with_events(
        &self,
        selector: &Selector,
        sink: &mut dyn EventSink<TunnelEvent>,
    ) -> Result<UnexposeOutcome, Error> {
        let mut events = OperationEvents::new(TunnelOperation::Unexpose, sink);
        let result = self.unexpose_inner(selector, &mut events);
        if let Ok(removed) = &result {
            let report = events.report_mut();
            report.release = Some(removed.key.clone());
            report.exposure = Some(ExposureLifecycleState::Unexposed);
            report.outcome = Some(TunnelOutcome::Removed);
            report.withdrawn_hosts = removed
                .hosts
                .iter()
                .map(|host| host.as_str().to_owned())
                .collect();
        }
        events.finish(result.as_ref().err().map(Error::code));
        result
    }

    fn unexpose_inner(
        &self,
        selector: &Selector,
        events: &mut OperationEvents<'_>,
    ) -> Result<UnexposeOutcome, Error> {
        let releases = self.provider.releases()?;
        let state = self.store.load()?;
        let key = self.select(selector, &releases, &state.exposures)?;
        events.report_mut().release = Some(key.clone());
        let release = self.installed(&releases, &key)?;
        let release = release.as_ref();
        let legacy = self.bind_legacy(selector, &key, &state)?;
        let projection = match (state.record(&key).map(|record| &record.exposure), &legacy) {
            (Some(Exposure::Active(intent)), _) => Some(intent.projection.clone()),
            (Some(Exposure::Removing { projection }), _) => projection.clone(),
            (Some(Exposure::Applying { prior, proposed }), _) => match release {
                Some(release) => {
                    let entry = proposed.projection.entry.as_deref();
                    let view = self.provider.view(release, entry)?;
                    confirmed(&view, prior.as_ref(), proposed)?
                        .map(|intent| intent.projection.clone())
                }
                None => Some(proposed.projection.clone()),
            },
            (None, Some(entry)) => match release {
                Some(release) => {
                    let chart = self.installed_chart(release)?;
                    let view = self.provider.view(release, chart.entry.as_deref())?;
                    self.legacy_projection(release, &chart, &view, entry)?
                }
                None => None,
            },
            (None, None) if state.replaced(&key).next().is_some() => {
                self.store.remove(&key)?;
                return Ok(UnexposeOutcome {
                    key,
                    hosts: Vec::new(),
                });
            }
            (None, None) => {
                return Err(Error::new(
                    ErrorCode::Absent,
                    format!(
                        "No managed tunnel exposure of `{}` exists.",
                        key.name.as_str()
                    ),
                ));
            }
        };
        // Every admission that the Helm call needs comes before the first durable write.
        if let (Some(release), Some(projection)) = (release, &projection) {
            let entry = projection.entry.as_deref();
            let view = self.provider.view(release, entry)?;
            let observed = match state.record(&key).map(|record| &record.exposure) {
                Some(Exposure::Active(intent))
                    if view.classify(Some(&intent.projection), &intent.projection)
                        != Classification::Proposed =>
                {
                    ExposureLifecycleState::Drifted
                }
                Some(exposure) => lifecycle_state(exposure),
                None => ExposureLifecycleState::Unexposed,
            };
            events.observed(&key, observed);
            if view.holds_any(&view.withdrawn(Some(projection), None)) {
                self.installed_chart(release)?;
                self.provider.admit_reuse(release, entry)?;
            }
        }
        self.verify_binding(&key, legacy.as_ref(), &state)?;
        let from = state
            .record(&key)
            .map_or(ExposureLifecycleState::Unexposed, |record| {
                events
                    .exposure_state()
                    .unwrap_or_else(|| match record.exposure {
                        Exposure::Active(_) => ExposureLifecycleState::Drifted,
                        _ => lifecycle_state(&record.exposure),
                    })
            });
        let record = Record {
            key: key.clone(),
            legacy,
            exposure: Exposure::Removing {
                projection: projection.clone(),
            },
        };
        self.store.put(record.clone())?;
        events.exposure(&key, from, ExposureLifecycleState::Removing);
        self.settle_removal(&record, release, &state)?;
        events.exposure(
            &key,
            ExposureLifecycleState::Removing,
            ExposureLifecycleState::Unexposed,
        );
        Ok(UnexposeOutcome {
            key,
            hosts: projection
                .iter()
                .flat_map(Projection::hosts)
                .cloned()
                .collect(),
        })
    }

    /// Start the connector and reconcile every recorded exposure of the cluster.
    ///
    /// # Errors
    /// Fails for a refused chart, missing credentials, unreadable state or a connector that did
    /// not become ready. The result of each exposure is a row of the report.
    #[implements("FR-129-AC-2", "FR-129-AC-3")]
    pub fn up(&self, credentials: &Credentials) -> Result<StartReport, Error> {
        let chart = self.authority.connector_chart()?;
        let hosts = self.authority.connector_hosts(self.identity)?;
        let state = self.store.load()?;
        let releases = self.provider.releases()?;
        let mut rows = self.reconcile(&state, &releases, true)?;
        let connector = self.start_connector(&chart, &hosts, credentials)?;
        rows.extend(self.reconcile(&state, &releases, false)?);
        rows.extend(self.unresolved_legacy(&state).map(|(name, _)| ReconcileRow {
            name: name.to_owned(),
            namespace: None,
            outcome: RowOutcome::Skipped(
                "The legacy entry names no cluster or namespace. Bind it with --resolve-legacy.",
            ),
        }));
        Ok(StartReport { connector, rows })
    }

    /// Exposure values to add to a Helm deployment of the release.
    ///
    /// Call this before Helm, and [`Tunnel::finish_deployment`] after it. `None` means that the
    /// deployment adds no tunnel values.
    ///
    /// # Errors
    /// Refuses a pending application and a route without current admission, so that the caller
    /// does not start Helm.
    #[implements("FR-129-AC-3", "FR-129-AC-4")]
    pub fn prepare_deployment(&self, key: &ReleaseKey) -> Result<Option<Value>, Error> {
        let Some(proposal) = self.propose(key, |record| self.store.put(record))? else {
            return Ok(None);
        };
        self.store.put(proposal.record)?;
        Ok(Some(proposal.overlay))
    }

    /// Exposure values that a deployment of the release would add now.
    ///
    /// The tunnel state stays as it is, so a preview shows what the deployment would send.
    ///
    /// # Errors
    /// Refuses what [`Tunnel::prepare_deployment`] refuses.
    #[implements("FR-129-AC-5")]
    pub fn preview_deployment(&self, key: &ReleaseKey) -> Result<Option<Value>, Error> {
        let proposal = self.propose(key, |_| Ok(()))?;
        Ok(proposal.map(|proposal| proposal.overlay))
    }

    /// Plan the exposure of the next deployment.
    ///
    /// `settled` receives the record of a pending application that the cluster now confirms.
    fn propose(
        &self,
        key: &ReleaseKey,
        settled: impl FnOnce(Record) -> Result<(), Error>,
    ) -> Result<Option<Proposal>, Error> {
        self.require_target(key)?;
        let state = self.store.load()?;
        let Some(mut record) = state.record(key).cloned() else {
            return Ok(None);
        };
        if let Exposure::Applying { prior, proposed } = &record.exposure {
            let releases = self.provider.releases()?;
            let release = self.installed(&releases, key)?;
            let Some(release) = release.filter(InstalledRelease::is_deployed) else {
                return Err(pending(key));
            };
            let view = self
                .provider
                .view(&release, proposed.projection.entry.as_deref())?;
            let Some(intent) = confirmed(&view, prior.as_ref(), proposed)? else {
                return Err(pending(key));
            };
            record.exposure = Exposure::Active(intent.clone());
            settled(record.clone())?;
        }
        let intent = match &record.exposure {
            Exposure::Removing { .. } => return Ok(None),
            Exposure::Applying { .. } => return Err(pending(key)),
            Exposure::Active(intent) => intent,
        };
        let recorded = &intent.projection;
        let releases = self.provider.releases()?;
        let entry = recorded.entry.as_deref();
        let view = match self.installed(&releases, key)? {
            Some(release) => self.provider.view(&release, entry)?,
            None => ReleaseView {
                label: recorded.label.clone(),
                enabled: true,
                ..ReleaseView::default()
            },
        };
        let (proposed, host) = Entry {
            chart: &recorded.chart,
            name: entry,
            label: &view.label,
        }
        .plan(&intent.host, || self.settings.domain())?;
        self.admit_route(key, &proposed, &host)?;
        view.admit(Some(recorded), &proposed)?;
        let overlay = view.overlay(
            entry,
            &view.withdrawn(Some(recorded), Some(&proposed)),
            &proposed.parts,
        );
        let record = Record {
            exposure: Exposure::Applying {
                prior: Some(intent.clone()),
                proposed: Intent {
                    host: intent.host.clone(),
                    projection: proposed,
                },
            },
            ..record.clone()
        };
        Ok(Some(Proposal { record, overlay }))
    }

    /// Confirm the observed exposure after a Helm deployment of the release.
    ///
    /// # Errors
    /// Returns an unresolved failure and keeps the pending record when the observed route is not
    /// the prepared one.
    #[implements("FR-129-AC-3")]
    pub fn finish_deployment(&self, key: &ReleaseKey) -> Result<(), Error> {
        self.require_target(key)?;
        let state = self.store.load()?;
        let Some(record) = state.record(key) else {
            return Ok(());
        };
        let releases = self.provider.releases()?;
        let release = self.installed(&releases, key)?;
        let release = release.as_ref();
        match &record.exposure {
            Exposure::Active(_) => Ok(()),
            Exposure::Removing { .. } => self.settle_removal(record, release, &state),
            Exposure::Applying { prior, proposed } => {
                self.confirm(record, release, prior.as_ref(), proposed)
            }
        }
    }

    fn require_target(&self, key: &ReleaseKey) -> Result<(), Error> {
        if key.cluster == *self.identity {
            Ok(())
        } else {
            Err(Error::conflict(
                "The release belongs to another cluster instance.",
            ))
        }
    }

    /// Resolve a name to one release of this cluster.
    #[implements("FR-126-AC-1", "FR-126-AC-2")]
    fn select(
        &self,
        selector: &Selector,
        releases: &[InstalledRelease],
        records: &[Record],
    ) -> Result<ReleaseKey, Error> {
        let scoped = selector.legacy.as_ref().map(|scope| &scope.namespace);
        if let Some(scope) = &selector.legacy
            && scope.cluster != self.identity.name()
        {
            return Err(Error::conflict(
                "The legacy scope names a cluster other than the selected one.",
            ));
        }
        if let (Some(namespace), Some(scoped)) = (&selector.namespace, scoped)
            && namespace != scoped
        {
            return Err(Error::invalid(
                "The namespace and the legacy scope select different releases.",
            ));
        }
        let wanted = selector.namespace.as_ref().or(scoped);
        let mut found: BTreeSet<&Namespace> = releases
            .iter()
            .filter(|release| release.name == selector.name)
            .map(|release| &release.namespace)
            .chain(
                records
                    .iter()
                    .filter(|record| {
                        let cluster = &record.key.cluster;
                        (cluster == self.identity || self.identity.replaces(cluster))
                            && record.key.name == selector.name
                    })
                    .map(|record| &record.key.namespace),
            )
            .filter(|namespace| wanted.is_none_or(|wanted| wanted == *namespace))
            .collect();
        if found.is_empty() {
            // A bound legacy entry may outlive its release.
            found.extend(scoped);
        }
        let mut found = found.into_iter();
        match (found.next(), found.next()) {
            (Some(namespace), None) => Ok(ReleaseKey {
                cluster: self.identity.clone(),
                namespace: namespace.clone(),
                name: selector.name.clone(),
            }),
            (None, _) => Err(Error::new(
                ErrorCode::Absent,
                format!(
                    "No Helm release `{}` exists on the selected cluster.",
                    selector.name.as_str()
                ),
            )),
            (Some(_), Some(_)) => Err(Error::conflict(format!(
                "Several namespaces hold a release `{}`. Select one with --namespace.",
                selector.name.as_str()
            ))),
        }
    }

    /// The shared legacy entry that applies to this release, if it is resolved.
    #[implements("FR-126-AC-2", "FR-126-AC-4", "FR-128-AC-1")]
    fn bind_legacy(
        &self,
        selector: &Selector,
        key: &ReleaseKey,
        state: &Document,
    ) -> Result<Option<LegacyEntry>, Error> {
        let recorded = state.record(key).and_then(|record| record.legacy.as_ref());
        let current = self.settings.legacy().get(key.name.as_str());
        match (current, recorded) {
            (None, None) if selector.legacy.is_some() => Err(Error::new(
                ErrorCode::Absent,
                format!("No legacy tunnel entry `{}` exists.", key.name.as_str()),
            )),
            (None, _) => Ok(None),
            (Some(current), Some(recorded)) if current == recorded => Ok(Some(current.clone())),
            (Some(current), _) if bound_elsewhere(state, key, current) => {
                if selector.legacy.is_some() {
                    Err(Error::conflict(
                        "The legacy tunnel entry is already bound to another release.",
                    ))
                } else {
                    Ok(None)
                }
            }
            (Some(current), _) if selector.legacy.is_some() => Ok(Some(current.clone())),
            (Some(_), _) => Err(Error::conflict(format!(
                "The legacy tunnel entry `{}` names no cluster or namespace, or it changed. Bind \
                 it with --resolve-legacy <cluster>/<namespace>.",
                key.name.as_str()
            ))),
        }
    }

    /// Compare the shared entry with the captured one, unless another release owns it.
    fn verify_binding(
        &self,
        key: &ReleaseKey,
        legacy: Option<&LegacyEntry>,
        state: &Document,
    ) -> Result<(), Error> {
        let current = self.settings.legacy().get(key.name.as_str());
        if legacy.is_none() && current.is_some_and(|current| bound_elsewhere(state, key, current)) {
            return Ok(());
        }
        self.settings.verify_legacy(&key.name)
    }

    pub(crate) fn unresolved_legacy<'s>(
        &'s self,
        state: &'s Document,
    ) -> impl Iterator<Item = (&'s str, &'s LegacyEntry)> {
        self.settings
            .legacy()
            .iter()
            .filter(|(name, entry)| {
                !state.exposures.iter().any(|record| {
                    !self.identity.replaces(&record.key.cluster)
                        && record.key.name.as_str() == name.as_str()
                        && record.legacy.as_ref() == Some(*entry)
                })
            })
            .map(|(name, entry)| (name.as_str(), entry))
    }

    /// The projection that an adopted legacy entry stands for, or `None` if it is not applied.
    #[implements("FR-128-AC-1")]
    fn legacy_projection(
        &self,
        release: &InstalledRelease,
        chart: &AdmittedChart,
        view: &ReleaseView,
        entry: &LegacyEntry,
    ) -> Result<Option<Projection>, Error> {
        let projection = Entry {
            chart: &release.chart,
            name: chart.entry.as_deref(),
            label: &view.label,
        }
        .legacy(entry, self.settings.domain()?)?;
        if !view.holds_any(&projection.parts) {
            Ok(None)
        } else if view.holds_all(&projection.parts) {
            Ok(Some(projection))
        } else {
            Err(Error::conflict(
                "The release carries only part of the legacy tunnel route, so its ownership is \
                 ambiguous.",
            ))
        }
    }

    /// The present release of a key, at the revision that an upgrade reuses.
    fn installed(
        &self,
        releases: &[InstalledRelease],
        key: &ReleaseKey,
    ) -> Result<Option<InstalledRelease>, Error> {
        releases
            .iter()
            .find(|release| release.is(key))
            .map(|release| self.provider.reusable(release))
            .transpose()
    }

    fn installed_chart(&self, release: &InstalledRelease) -> Result<AdmittedChart, Error> {
        let chart = self.authority.installed_chart(release)?;
        if chart.chart != release.chart {
            return Err(Error::new(
                ErrorCode::Unadmitted,
                "The verified chart is not the installed chart version.",
            ));
        }
        if !matches!(release.status.as_str(), "deployed" | "failed") {
            return Err(Error::new(
                ErrorCode::Unresolved,
                "Another Helm operation on this release has not finished.",
            ));
        }
        self.provider.prove_origin(release, &chart.path)?;
        Ok(chart)
    }

    #[implements("FR-121-AC-3", "FR-127-AC-2", "FR-129-AC-4")]
    fn admit_route(
        &self,
        key: &ReleaseKey,
        projection: &Projection,
        host: &Hostname,
    ) -> Result<RoutingAdmission, Error> {
        let route = Route {
            key: key.clone(),
            entry: projection.entry.clone(),
            host: host.clone(),
        };
        let admission = self.authority.admit_route(&route)?;
        if admission.route == route {
            Ok(admission)
        } else {
            Err(Error::new(
                ErrorCode::Unadmitted,
                "The routing profile admitted a different route.",
            ))
        }
    }

    /// Bring a release to the requested host, with a durable pending record around Helm.
    #[implements("FR-127-AC-1", "FR-127-AC-2", "FR-127-AC-3", "FR-129-AC-2")]
    fn converge(
        &self,
        plan: Plan<'_>,
        record: Option<&Record>,
        mut events: Option<&mut OperationEvents<'_>>,
    ) -> Result<(Hostname, ExposeOutcome), Error> {
        let Plan {
            key,
            release,
            chart,
            view,
            host: desired,
            prior,
            legacy,
        } = plan;
        let (projection, host) = Entry {
            chart: &release.chart,
            name: chart.entry.as_deref(),
            label: &view.label,
        }
        .plan(&desired, || self.settings.domain())?;
        let admission = self.admit_route(&key, &projection, &host)?;
        let owned = prior.as_ref().map(|intent| &intent.projection);
        view.admit(owned, &projection)?;
        let proposed = Intent {
            host: desired,
            projection,
        };
        if release.is_deployed()
            && view.classify(owned, &proposed.projection) == Classification::Proposed
        {
            let previous = events
                .as_deref()
                .and_then(OperationEvents::exposure_state)
                .unwrap_or_else(|| {
                    record.map_or(ExposureLifecycleState::Unexposed, |record| {
                        lifecycle_state(&record.exposure)
                    })
                });
            let active = Record {
                key: key.clone(),
                legacy,
                exposure: Exposure::Active(proposed),
            };
            if record != Some(&active) {
                self.store.put(active)?;
                if let Some(events) = events.as_deref_mut() {
                    events.exposure(&key, previous, ExposureLifecycleState::Active);
                }
            }
            return Ok((host, ExposeOutcome::Unchanged));
        }
        self.provider.admit_reuse(release, chart.entry.as_deref())?;
        let withdrawn = view.withdrawn(owned, Some(&proposed.projection));
        let overlay = view.overlay(
            chart.entry.as_deref(),
            &withdrawn,
            &proposed.projection.parts,
        );
        if self.admit_route(&key, &proposed.projection, &host)? != admission {
            return Err(Error::new(
                ErrorCode::Unadmitted,
                "The routing profile changed while the route was planned.",
            ));
        }
        self.verify_binding(&key, legacy.as_ref(), &self.store.load()?)?;
        let previous = events
            .as_deref()
            .and_then(OperationEvents::exposure_state)
            .unwrap_or_else(|| {
                record.map_or(ExposureLifecycleState::Unexposed, |record| {
                    lifecycle_state(&record.exposure)
                })
            });
        let applying = Record {
            key: key.clone(),
            legacy,
            exposure: Exposure::Applying {
                prior: prior.clone(),
                proposed: proposed.clone(),
            },
        };
        self.store.put(applying.clone())?;
        if let Some(events) = events.as_deref_mut() {
            events.exposure(&key, previous, ExposureLifecycleState::Applying);
        }
        self.provider.upgrade(release, &chart.path, &overlay)?;
        let current = self.installed(&self.provider.releases()?, &applying.key)?;
        self.confirm(&applying, current.as_ref(), prior.as_ref(), &proposed)?;
        if let Some(events) = events {
            events.exposure(
                &key,
                ExposureLifecycleState::Applying,
                ExposureLifecycleState::Active,
            );
        }
        Ok((host, ExposeOutcome::Applied))
    }

    /// Activate a pending intent once the release shows exactly its projection.
    #[implements("FR-127-AC-3")]
    fn confirm(
        &self,
        record: &Record,
        current: Option<&InstalledRelease>,
        prior: Option<&Intent>,
        proposed: &Intent,
    ) -> Result<(), Error> {
        let current = current.ok_or_else(|| absent(&record.key))?;
        let view = self
            .provider
            .view(current, proposed.projection.entry.as_deref())?;
        let observed = view.classify(prior.map(|prior| &prior.projection), &proposed.projection);
        if !current.is_deployed() || observed != Classification::Proposed {
            return Err(Error::new(
                ErrorCode::Unresolved,
                "The observed routing does not confirm the requested tunnel route.",
            ));
        }
        self.store.put(Record {
            exposure: Exposure::Active(proposed.clone()),
            ..record.clone()
        })
    }

    /// Finish a recorded removal and delete its record once the route is gone.
    #[implements("FR-128-AC-1", "FR-128-AC-2", "FR-128-AC-3")]
    fn settle_removal(
        &self,
        record: &Record,
        release: Option<&InstalledRelease>,
        state: &Document,
    ) -> Result<(), Error> {
        let key = &record.key;
        let current = self.settings.legacy().get(key.name.as_str());
        match (current, &record.legacy) {
            (None, _) => {}
            (Some(current), Some(bound)) if current == bound => {
                self.settings.clear_legacy(&key.name)?;
            }
            (Some(current), _) if bound_elsewhere(state, key, current) => {}
            (Some(_), _) => {
                return Err(Error::conflict(
                    "The legacy tunnel entry changed after the removal was recorded.",
                ));
            }
        }
        let Exposure::Removing { projection } = &record.exposure else {
            return Err(Error::invalid("No removal is recorded for the release."));
        };
        if let Some(projection) = projection {
            if let Some(release) = release {
                let entry = projection.entry.as_deref();
                let view = self.provider.view(release, entry)?;
                let withdrawn = view.withdrawn(Some(projection), None);
                if view.holds_any(&withdrawn) {
                    let chart = self.installed_chart(release)?;
                    self.provider.admit_reuse(release, entry)?;
                    let overlay = view.overlay(entry, &withdrawn, &BTreeSet::new());
                    self.provider.upgrade(release, &chart.path, &overlay)?;
                    let current = self
                        .installed(&self.provider.releases()?, key)?
                        .ok_or_else(still_served)?;
                    if self.provider.view(&current, entry)?.holds_any(&withdrawn) {
                        return Err(still_served());
                    }
                }
            } else {
                let served = self.provider.ingresses()?.iter().any(|ingress| {
                    ingress.is_owned(key.name.as_str(), key.namespace.as_str())
                        && projection
                            .hosts()
                            .any(|host| ingress.hosts().contains(host.as_str()))
                });
                if served {
                    return Err(still_served());
                }
            }
        }
        self.store.remove(key)
    }

    /// Settle removals, or bring active records to their current intent.
    fn reconcile(
        &self,
        state: &Document,
        releases: &[InstalledRelease],
        removals: bool,
    ) -> Result<Vec<ReconcileRow>, Error> {
        let mut rows = Vec::new();
        for record in &state.exposures {
            let key = &record.key;
            let removing = matches!(record.exposure, Exposure::Removing { .. });
            let current = key.cluster == *self.identity;
            if !(current || self.identity.replaces(&key.cluster)) || removing != removals {
                continue;
            }
            let outcome = if current {
                match self
                    .installed(releases, key)
                    .and_then(|release| self.reconcile_record(record, release.as_ref(), state))
                {
                    Err(error) if error.code() == ErrorCode::Interrupted => return Err(error),
                    Err(error) => RowOutcome::Failed(error),
                    Ok(outcome) => outcome,
                }
            } else {
                RowOutcome::Skipped(
                    "The record belongs to an earlier cluster of this name. `ix tunnel unexpose` \
                     deletes it.",
                )
            };
            rows.push(ReconcileRow {
                name: key.name.as_str().to_owned(),
                namespace: Some(key.namespace.clone()),
                outcome,
            });
        }
        Ok(rows)
    }

    #[implements("FR-127-AC-3", "FR-128-AC-2", "FR-129-AC-2", "FR-129-AC-4")]
    fn reconcile_record(
        &self,
        record: &Record,
        release: Option<&InstalledRelease>,
        state: &Document,
    ) -> Result<RowOutcome, Error> {
        if let Exposure::Removing { .. } = record.exposure {
            self.settle_removal(record, release, state)?;
            return Ok(RowOutcome::Removed);
        }
        let Some(release) = release else {
            return Ok(RowOutcome::Skipped(
                "The release is not installed. Its exposure stays recorded.",
            ));
        };
        match &record.exposure {
            Exposure::Applying { prior, proposed } => {
                let entry = proposed.projection.entry.as_deref();
                let view = self.provider.view(release, entry)?;
                Ok(RowOutcome::Pending(view.classify(
                    prior.as_ref().map(|intent| &intent.projection),
                    &proposed.projection,
                )))
            }
            Exposure::Active(intent) => self.reconcile_active(record, release, intent),
            Exposure::Removing { .. } => Ok(RowOutcome::Removed),
        }
    }

    fn reconcile_active(
        &self,
        record: &Record,
        release: &InstalledRelease,
        intent: &Intent,
    ) -> Result<RowOutcome, Error> {
        let chart = self.installed_chart(release)?;
        let view = self.provider.view(release, chart.entry.as_deref())?;
        let served = view.holds_all(&intent.projection.parts);
        let plan = Plan {
            key: record.key.clone(),
            release,
            chart,
            view,
            host: intent.host.clone(),
            prior: Some(intent.clone()),
            legacy: record.legacy.clone(),
        };
        match self.converge(plan, Some(record), None) {
            Ok((host, ExposeOutcome::Unchanged)) => Ok(RowOutcome::Healthy(host)),
            Ok((host, ExposeOutcome::Applied)) => Ok(RowOutcome::Applied(host)),
            Err(error) if error.code() == ErrorCode::Unadmitted => Err(Error::new(
                error.code(),
                format!(
                    "{error} The recorded route {}.",
                    if served {
                        "stays in place"
                    } else {
                        "is not in place"
                    }
                ),
            )),
            Err(error) => Err(error),
        }
    }
}

/// Exposure of the next deployment, before anything is recorded.
struct Proposal {
    /// Pending record that must be durable before Helm starts.
    record: Record,
    overlay: Value,
}

/// The recorded intent that a pending release conclusively shows.
#[implements("FR-127-AC-4", "FR-128-AC-4")]
fn confirmed<'r>(
    view: &ReleaseView,
    prior: Option<&'r Intent>,
    proposed: &'r Intent,
) -> Result<Option<&'r Intent>, Error> {
    match view.classify(prior.map(|prior| &prior.projection), &proposed.projection) {
        Classification::Prior => Ok(prior),
        Classification::Proposed => Ok(Some(proposed)),
        Classification::Mixed => Err(Error::new(
            ErrorCode::Pending,
            "The observed routing matches neither recorded state of the pending exposure. IX \
             changed nothing. Roll the release back with `helm rollback`, then repeat the command.",
        )),
    }
}

fn lifecycle_state(exposure: &Exposure) -> ExposureLifecycleState {
    match exposure {
        Exposure::Active(_) => ExposureLifecycleState::Active,
        Exposure::Applying { .. } => ExposureLifecycleState::Applying,
        Exposure::Removing { .. } => ExposureLifecycleState::Removing,
    }
}

fn bound_elsewhere(state: &Document, key: &ReleaseKey, entry: &LegacyEntry) -> bool {
    state.exposures.iter().any(|record| {
        record.key != *key
            && !key.cluster.replaces(&record.key.cluster)
            && record.key.name == key.name
            && record.legacy.as_ref() == Some(entry)
    })
}

fn absent(key: &ReleaseKey) -> Error {
    Error::new(
        ErrorCode::Absent,
        format!(
            "Release `{}` is not installed in namespace `{}`.",
            key.name.as_str(),
            key.namespace.as_str()
        ),
    )
}

fn pending(key: &ReleaseKey) -> Error {
    Error::new(
        ErrorCode::Pending,
        format!(
            "An exposure change of `{}` is recorded without a confirmed outcome. Repeat `ix \
             tunnel expose` or `ix tunnel unexpose` for it first.",
            key.name.as_str()
        ),
    )
}

fn still_served() -> Error {
    Error::new(
        ErrorCode::Unresolved,
        "The tunnel route is still observed, so its removal stays pending.",
    )
}
