// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Tunnel mutations bound to the same deployment guard and request gate as release halt.

use ix_cluster::{ClusterIdentity, Executor};
use ix_trace_rs::implements;

use super::{HaltOutcome, LiveSession};
use crate::error::{conflict, invalid};
use crate::revision::{Revision, RevisionState};
use crate::{DeployError, ObjectVersion, ReleaseKey, ReleaseName};

/// Chart identity and exact revision observed by the tunnel controller.
pub struct TunnelRevision {
    cluster: ClusterIdentity,
    key: ReleaseKey,
    number: u64,
    chart: ReleaseName,
    version: String,
    object: ObjectVersion,
}

impl TunnelRevision {
    pub(super) fn matches(&self, revision: &Revision) -> bool {
        self.object == revision.version
            && matches_release(revision, self.number, self.chart.as_str(), &self.version)
    }
}

fn matches_release(revision: &Revision, number: u64, chart: &str, version: &str) -> bool {
    revision.number == number
        && revision.record.chart() == Some(chart)
        && revision.record.chart_version() == Some(version)
        && matches!(
            revision.state,
            RevisionState::Deployed | RevisionState::Failed
        )
}

impl<E: Executor + Sync> LiveSession<'_, '_, E> {
    /// Bind an admitted chart and release revision to its guarded Kubernetes Secret.
    ///
    /// # Errors
    /// Refuses invalid identities and missing, changed or unreadable release revisions.
    pub fn observe_tunnel_revision(
        &self,
        key: &ReleaseKey,
        number: u64,
        chart: &str,
        version: &str,
    ) -> Result<TunnelRevision, DeployError> {
        if number == 0 || semver::Version::parse(version).is_err() {
            return Err(invalid(
                "Invalid observed tunnel chart version or revision.",
            ));
        }
        let chart = ReleaseName::try_new(chart)?;
        let revisions = self.revisions(key)?;
        let revision = revisions
            .last()
            .filter(|revision| matches_release(revision, number, chart.as_str(), version))
            .ok_or_else(|| {
                conflict("The observed tunnel release revision changed before admission.")
            })?;
        Ok(TunnelRevision {
            cluster: self.guard.deployment().identity().clone(),
            key: key.clone(),
            number,
            chart,
            version: version.to_owned(),
            object: revision.version.clone(),
        })
    }

    /// Uninstall only the tunnel release that matches the observed revision under this guard.
    ///
    /// # Errors
    /// Refuses a replaced, unreadable or unconfirmed release.
    #[implements("FR-160-AC-4", "FR-160-AC-7", "FR-160-AC-10")]
    pub fn remove_tunnel_release(
        &mut self,
        key: &ReleaseKey,
        expected: &TunnelRevision,
    ) -> Result<HaltOutcome, DeployError> {
        if key != &expected.key || self.guard.deployment().identity() != &expected.cluster {
            return Err(conflict(
                "The observed tunnel revision belongs to another release or cluster.",
            ));
        }
        self.privacy.require()?;
        self.check_helm()?;
        self.check_interrupted()?;
        self.uninstall(
            key,
            Some(expected.chart.as_str()),
            Some(expected),
            &mut Vec::new(),
        )
    }
}
