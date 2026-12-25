// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Normalization of a server supplied by the host activation provider (FR-092).

use ix_marketplace::{
    ArtifactIdentity, ContributionKind, ContributionOffer, ContributionRef, InstallScope,
};
use ix_trace_rs::implements;

use crate::{Deployable, DeployableOrigin, DeploymentMetadata, DiscoveryError, DiscoveryErrorCode};

/// Server data handed off by the host after validating a current activation.
pub struct ActiveServer<L> {
    /// Active installation scope.
    pub scope: InstallScope,
    /// Immutable verified artifact for the active module.
    pub artifact: ArtifactIdentity,
    /// Named declaration carried by that artifact.
    pub contribution: ContributionRef,
    /// Deployment metadata from the admitted definition.
    pub metadata: DeploymentMetadata,
    /// Receipt lease supplied by the activation provider.
    pub lease: L,
}

impl<L> ActiveServer<L> {
    /// Normalizes the handoff for planning and keeps its exact lease.
    ///
    /// # Errors
    /// Refuses a contribution that is not a server of the active artifact.
    pub fn pin(self) -> Result<PinnedServer<L>, DiscoveryError> {
        if ContributionKind::from(self.contribution.kind) != ContributionKind::Server
            || self.contribution.module != self.artifact.module
        {
            return Err(DiscoveryError::new(
                DiscoveryErrorCode::ActivationMismatch,
                "the active contribution is not a server of its artifact",
            ));
        }
        Ok(PinnedServer {
            deployable: Deployable {
                origin: DeployableOrigin::Marketplace {
                    artifact: self.artifact,
                    contribution: self.contribution,
                    scope: self.scope,
                },
                metadata: self.metadata,
            },
            lease: self.lease,
        })
    }
}

/// Host-owned port for obtaining an admitted server and current receipt lease.
pub trait ActivatedServerProvider {
    /// Host receipt lease type. This layer treats it as opaque.
    type ReceiptLease;

    /// Validates current authority and returns the exact active server in `scope`.
    ///
    /// # Errors
    /// Refuses inactive, untrusted or stale bindings and unavailable verified artifacts.
    fn active_server(
        &self,
        scope: &InstallScope,
        offer: &ContributionOffer,
    ) -> Result<ActiveServer<Self::ReceiptLease>, DiscoveryError>;
}

/// Normalized deployment metadata kept with the marketplace receipt lease.
pub struct PinnedServer<L> {
    deployable: Deployable,
    lease: L,
}

impl<L> PinnedServer<L> {
    /// Returns the normalized record for planning.
    #[must_use]
    pub const fn deployable(&self) -> &Deployable {
        &self.deployable
    }

    /// Returns the provider's exact lease for use within its operation-start lifetime.
    #[must_use]
    pub const fn lease(&self) -> &L {
        &self.lease
    }
}

/// Obtains the active server handoff for an explicit, exact marketplace offer.
///
/// # Errors
/// Propagates provider refusals and rejects a returned binding that does not
/// match the requested scope, source, contribution or version.
#[implements("FR-092-AC-2")]
pub fn pin_active_server<P: ActivatedServerProvider>(
    provider: &P,
    scope: &InstallScope,
    offer: &ContributionOffer,
) -> Result<PinnedServer<P::ReceiptLease>, DiscoveryError> {
    if ContributionKind::from(offer.contribution.kind) != ContributionKind::Server {
        return Err(DiscoveryError::new(
            DiscoveryErrorCode::InvalidMetadata,
            "the selected marketplace contribution is not a server",
        ));
    }
    let active = provider.active_server(scope, offer)?;
    if active.scope != *scope
        || active.contribution != offer.contribution
        || active.artifact.module != offer.contribution.module
        || active.artifact.source != offer.source
        || active.artifact.version != offer.version
    {
        return Err(DiscoveryError::new(
            DiscoveryErrorCode::ActivationMismatch,
            "the active marketplace server does not match the selected offer and scope",
        ));
    }
    active.pin()
}
