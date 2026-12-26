// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Tunnel mutations bound to the same deployment guard and request gate as release halt.

use ix_cluster::Executor;
use ix_trace_rs::implements;

use super::{HaltOutcome, LiveSession};
use crate::error::invalid;
use crate::revision::{Revision, RevisionState};
use crate::{DeployError, ReleaseKey, ReleaseName};

/// Chart identity and exact revision observed by the tunnel controller.
pub struct TunnelRevision {
    number: u64,
    chart: ReleaseName,
    version: String,
}

impl TunnelRevision {
    /// Construct the expected tunnel revision from validated Helm evidence.
    ///
    /// # Errors
    /// Rejects zero revisions and invalid chart names or versions.
    pub fn try_new(number: u64, chart: &str, version: &str) -> Result<Self, DeployError> {
        if number == 0 || semver::Version::parse(version).is_err() {
            return Err(invalid(
                "Invalid observed tunnel chart version or revision.",
            ));
        }
        Ok(Self {
            number,
            chart: ReleaseName::try_new(chart)?,
            version: version.to_owned(),
        })
    }

    pub(super) fn matches(&self, revision: &Revision) -> bool {
        revision.number == self.number
            && revision.record.chart() == Some(self.chart.as_str())
            && revision.record.chart_version() == Some(self.version.as_str())
            && matches!(
                revision.state,
                RevisionState::Deployed | RevisionState::Failed
            )
    }
}

impl<E: Executor + Sync> LiveSession<'_, '_, E> {
    /// Uninstall only the tunnel release that matches the observed revision under this guard.
    ///
    /// # Errors
    /// Refuses a replaced, unreadable or unconfirmed release.
    #[implements("FR-160-AC-4", "FR-160-AC-7")]
    pub fn remove_tunnel_release(
        &mut self,
        key: &ReleaseKey,
        expected: &TunnelRevision,
    ) -> Result<HaltOutcome, DeployError> {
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
