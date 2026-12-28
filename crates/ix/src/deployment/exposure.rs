// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Tunnel exposure of the releases of one deployment (FR-129 and FR-162).

use std::collections::BTreeSet;

use ix_cluster::{DeploymentContext, Executor};
use ix_config::{ConfigRoots, ConfigStore, LOCAL};
use ix_deploy::{ApplyReport, Plan, ReleaseKey};
use ix_trace_rs::implements;
use ix_tunnel::{Authority, Error, Hostname, Selector, Settings, StateStore, Tunnel};
use serde_json::Value;

use super::{Selected, invalid};
use crate::config::process_env;
use crate::diagnostics::HostError;

/// Refuse a requested exposure that cannot follow the deployment, before any effect.
#[implements("FR-162-AC-8", "FR-123-AC-4")]
pub(super) fn admit(selected: &Selected<'_>, authority: &impl Authority) -> Result<(), HostError> {
    if selected.from_source {
        return Err(invalid("--expose applies only to image releases.").into());
    }
    authority.connector_chart()?;
    Ok(())
}

/// Tunnel controller of the bound cluster, as one deployment uses it.
///
/// The caller holds the deployment guard of the cluster for every call.
pub(super) trait Routes {
    /// Exposure values that the release needs in its next Helm call.
    fn prepare(&self, bound: &DeploymentContext, key: &ReleaseKey) -> Result<Option<Value>, Error>;

    /// Exposure values that the next Helm call would carry, without a state change.
    fn preview(&self, bound: &DeploymentContext, key: &ReleaseKey) -> Result<Option<Value>, Error>;

    /// Confirm the observed exposure after the Helm call.
    fn finish(&self, bound: &DeploymentContext, key: &ReleaseKey) -> Result<(), Error>;

    /// Publish the release under its derived host.
    fn expose(&self, bound: &DeploymentContext, key: &ReleaseKey) -> Result<Hostname, Error>;
}

/// The tunnel controller with the settings and the state of one IX user root.
pub(super) struct TunnelRoutes<'a, E, A> {
    pub(super) executor: &'a E,
    pub(super) roots: &'a ConfigRoots,
    pub(super) authority: &'a A,
}

impl<E: Executor, A: Authority> TunnelRoutes<'_, E, A> {
    fn on_tunnel<T>(
        &self,
        bound: &DeploymentContext,
        work: impl FnOnce(&Tunnel<'_, E, A>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let schemas = [LOCAL];
        let store = ConfigStore::new(self.roots.clone(), &schemas)?;
        let snapshot = store.snapshot("local", &process_env, &[])?;
        let settings = Settings::capture(&store, &snapshot)?;
        let state = StateStore::new(self.roots.user());
        work(&Tunnel::new(
            self.executor,
            (bound.identity(), bound.context()),
            &settings,
            &state,
            self.authority,
        ))
    }
}

/// The same release under the identity that tunnel state records.
fn bind(bound: &DeploymentContext, key: &ReleaseKey) -> ix_tunnel::ReleaseKey {
    ix_tunnel::ReleaseKey {
        cluster: bound.identity().clone(),
        namespace: key.namespace().clone(),
        name: key.name().clone(),
    }
}

impl<E: Executor, A: Authority> Routes for TunnelRoutes<'_, E, A> {
    fn prepare(&self, bound: &DeploymentContext, key: &ReleaseKey) -> Result<Option<Value>, Error> {
        if bound.target().is_k3d() {
            return Ok(None);
        }
        self.on_tunnel(bound, |tunnel| tunnel.prepare_deployment(&bind(bound, key)))
    }

    fn preview(&self, bound: &DeploymentContext, key: &ReleaseKey) -> Result<Option<Value>, Error> {
        if bound.target().is_k3d() {
            return Ok(None);
        }
        self.on_tunnel(bound, |tunnel| tunnel.preview_deployment(&bind(bound, key)))
    }

    fn finish(&self, bound: &DeploymentContext, key: &ReleaseKey) -> Result<(), Error> {
        if bound.target().is_k3d() {
            return Ok(());
        }
        self.on_tunnel(bound, |tunnel| tunnel.finish_deployment(&bind(bound, key)))
    }

    fn expose(&self, bound: &DeploymentContext, key: &ReleaseKey) -> Result<Hostname, Error> {
        let selector = Selector {
            name: key.name().clone(),
            namespace: Some(key.namespace().clone()),
            legacy: None,
        };
        self.on_tunnel(bound, |tunnel| tunnel.expose(&selector, None))
            .map(|exposed| exposed.host)
    }
}

/// Add the exposure values that a deployment would carry now, and name their releases.
///
/// A preview changes nothing, so it holds no deployment guard and records nothing.
#[implements("FR-129-AC-5")]
pub(super) fn preview(
    routes: &impl Routes,
    bound: &DeploymentContext,
    plan: &mut Plan,
) -> Result<BTreeSet<ReleaseKey>, HostError> {
    let mut exposed = BTreeSet::new();
    for key in keys(plan) {
        if let Some(values) = routes.preview(bound, &key)? {
            plan.add_values(&key, &values)?;
            exposed.insert(key);
        }
    }
    Ok(exposed)
}

fn keys(plan: &Plan) -> Vec<ReleaseKey> {
    plan.releases()
        .iter()
        .map(|release| release.key().clone())
        .collect()
}

/// Exposures that one deployment carries from its plan to its observed result.
pub(super) struct Exposures<'a, R> {
    routes: &'a R,
    bound: &'a DeploymentContext,
    /// Releases whose changed values are recorded as pending.
    pending: Vec<ReleaseKey>,
}

impl<'a, R: Routes> Exposures<'a, R> {
    pub(super) const fn new(routes: &'a R, bound: &'a DeploymentContext) -> Self {
        Self {
            routes,
            bound,
            pending: Vec::new(),
        }
    }

    /// Add the recorded exposure of each release to its values.
    #[implements("FR-129-AC-3", "FR-129-AC-4")]
    pub(super) fn prepare(&mut self, plan: &mut Plan) -> Result<(), HostError> {
        for key in keys(plan) {
            if let Some(values) = self.routes.prepare(self.bound, &key)? {
                self.pending.push(key.clone());
                plan.add_values(&key, &values)?;
            }
        }
        Ok(())
    }

    /// Confirm pending exposures and finish recorded removals of deployed releases.
    ///
    /// Without reports the deployment had no effect, so only pending records are read again.
    #[implements("FR-129-AC-3")]
    pub(super) fn finish(&self, reports: Option<&[ApplyReport]>) -> Vec<(ReleaseKey, Error)> {
        let deployed = reports
            .into_iter()
            .flatten()
            .filter(|report| report.outcome.succeeded() && !self.pending.contains(&report.key))
            .map(|report| &report.key);
        self.pending
            .iter()
            .chain(deployed)
            .filter_map(|key| {
                let error = self.routes.finish(self.bound, key).err()?;
                Some((key.clone(), error))
            })
            .collect()
    }
}
