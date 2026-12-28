// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Marketplace catalogs, dependency resolution, scoped installation locks and
//! supervised execution of admitted modules.

#![forbid(unsafe_code)]

mod approval;
mod declarations;
mod error;
pub mod execution;
mod fetch;
mod index;
pub mod lifecycle;
mod lock;
mod official;
mod projection;
mod registry;
mod release;
mod resolve;
mod search;
mod source;
mod source_list;
mod storage;
mod withdrawal;

pub use ix_module::manifest::{ContributionRef, ModuleId};

pub use approval::ApprovedRelease;

pub use declarations::{
    CatalogDeclarations, CatalogPublisher, ReviewRecord, RootAssignment, VariablePattern,
    Withdrawal, WithdrawalStatus,
};
pub use error::{CatalogError, CatalogErrorCode};
pub use fetch::{
    CatalogAuthorization, CatalogCredentialLookup, CatalogFetcher, MAX_PACKAGE_BYTES, MINIMUM_GIT,
    NativeFetcher, PackageFetcher, read_repository_head,
};
pub use index::{CatalogEntry, CatalogIndex, ContributionKind, INDEX_FILENAME, MAX_INDEX_BYTES};
pub use lock::{InstallScope, LockedArtifact, MAX_RESOLUTION_LOCK_BYTES, ResolutionLock};
pub use official::{
    ModuleOrigin, OFFICIAL_INDEX_URL, OFFICIAL_PUBLISHER, OFFICIAL_SOURCE_ID, PRIVATE_INDEX_URL,
};
pub use projection::manifest_contributions;
pub use registry::CatalogSources;
pub use release::{
    ArtifactDigest, ArtifactIdentity, CatalogRelease, ContributionDeclaration, ContributionKey,
    DependencyRequirement, PackageLocation, PackageRelease, PlatformArtifact, TargetPlatform,
};
pub use resolve::{ModuleRequest, Resolution, ResolutionRequest};
pub use search::{
    CatalogRow, ContributionOffer, ContributionSearchReport, Marketplace, MetadataOrigin,
    SearchFailure, SearchMode, SearchReport, SearchRequest,
};
pub use source::{
    CatalogCredentialRef, CatalogSource, CatalogSourceId, ContributionName, GitRevision,
    HttpsEndpoint, LocalCatalogPath, ModuleName, PublisherId, RootName, SourceLocation,
};
pub use storage::{CatalogCache, StagedIndex, write_index};

/// Versions of the persisted records that another `ix` version must be able to read.
pub const STATE_FORMATS: [(&str, u8); 3] = [
    ("catalog-sources", registry::REGISTRY_VERSION),
    ("module-authority", lifecycle::AUTHORITY_FORMAT),
    ("module-generations", lifecycle::GENERATION_FORMAT),
];
