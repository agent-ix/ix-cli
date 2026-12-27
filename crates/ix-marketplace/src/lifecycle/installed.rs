// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Command dispatch authority derived from installed receipts.

use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;

use ix_module::manifest::{AdmittedModule, CommandRoute, ModuleManifest};
use ix_module::protocol::{BrokerFailure, Operation};
use ix_trace_rs::implements;

use super::admission::CanonicalAdmission;
use super::artifact::{ArtifactLimits, LocalArtifacts};
use super::authority::AuthorityStore;
use super::engine::{ActiveModule, ArtifactPin, Installer};
use super::inputs::{ModuleSecrets, require_inputs};
use super::model::{ContributionBinding, LifecycleCode, LifecycleError, Result};
use crate::execution::{
    ExecutionError, Ineligibility, ModuleRegistry, OperationGrant, RetainedArtifact, RouteAuthority,
};
use crate::{ContributionKind, InstallScope, ModuleOrigin};

const NO_ARTIFACTS: LocalArtifacts<'static> = LocalArtifacts::new(&[]);

/// Host-owned inputs that revalidate installed modules at every start.
pub struct ModuleHost {
    /// Operator authority of the selected state root.
    pub authority: AuthorityStore,
    /// Canonical admission for the running host.
    pub admission: CanonicalAdmission,
    /// Command roots owned by the host.
    pub reserved_roots: BTreeSet<String>,
    /// Bounds applied when retained content is verified.
    pub limits: ArtifactLimits,
    /// Presence of declared secrets in each scope.
    pub secrets: Box<dyn ModuleSecrets>,
}

impl ModuleHost {
    fn installer(&self, scope: &InstallScope) -> Result<Installer<'_, CanonicalAdmission>> {
        Installer::new(
            scope.clone(),
            &NO_ARTIFACTS,
            &self.authority,
            Some(&self.admission),
            &self.reserved_roots,
            self.limits,
        )
    }
}

/// Command roots of every active receipt in the selected scopes.
#[derive(Default)]
pub struct InstalledModules {
    assignments: Vec<crate::RootAssignment>,
    modules: Vec<InstalledModule>,
    ineligible: Vec<(String, Ineligibility)>,
    unavailable: Option<BrokerFailure>,
}

struct InstalledModule {
    admitted: AdmittedModule,
    routes: Vec<InstalledRoute>,
}

impl InstalledModules {
    /// Composes the selected scopes without starting a process.
    ///
    /// One unreadable scope makes every module unavailable, because it could own
    /// a root that another scope also declares.
    #[must_use]
    #[implements("FR-131-AC-2", "FR-131-AC-3", "FR-131-AC-4")]
    pub fn compose(host: ModuleHost, scopes: &[InstallScope]) -> Self {
        let host = Rc::new(host);
        let mut installed = Self::default();
        for scope in scopes {
            match host
                .installer(scope)
                .and_then(|installer| installer.active_modules())
            {
                Ok(modules) => {
                    for module in modules {
                        installed.add(&host, scope, module);
                    }
                }
                Err(error) => return Self::unavailable(denial(error.code())),
            }
        }
        installed
    }

    /// Include offline hints for validated assignments without changing active bindings.
    #[must_use]
    pub fn with_assignments(
        mut self,
        assignments: Vec<(crate::CatalogSourceId, crate::RootAssignment)>,
    ) -> Self {
        self.assignments = assignments.into_iter().map(|(_, item)| item).collect();
        self
    }

    /// Records that no module can be selected.
    #[must_use]
    pub fn unavailable(reason: BrokerFailure) -> Self {
        Self {
            unavailable: Some(reason),
            ..Self::default()
        }
    }

    fn add(&mut self, host: &Rc<ModuleHost>, scope: &InstallScope, module: ActiveModule) {
        let roots = module
            .contributions
            .iter()
            .filter(|key| key.kind == ContributionKind::Command);
        let admitted = module.content.and_then(|content| {
            host.admission.module_from(
                &host.reserved_roots,
                &module.artifact,
                &content,
                module.party,
            )
        });
        match admitted {
            Ok(admitted) => {
                let manifest = Rc::new(admitted.manifest().clone());
                let routes = roots
                    .map(|key| InstalledRoute {
                        environment: module
                            .assignments
                            .iter()
                            .find(|a| {
                                a.module == module.artifact.module
                                    && a.root.as_str() == key.name.as_str()
                            })
                            .map(|a| a.environment.clone())
                            .unwrap_or_default(),
                        host: Rc::clone(host),
                        manifest: Rc::clone(&manifest),
                        origin: module.party,
                        binding: ContributionBinding {
                            scope: scope.clone(),
                            module: module.artifact.module.clone(),
                            receipt: module.receipt,
                            activation: module.activation,
                            contribution: key.clone(),
                        },
                    })
                    .collect();
                self.modules.push(InstalledModule { admitted, routes });
            }
            Err(error) => self
                .ineligible
                .extend(roots.map(|key| (key.name.as_str().to_owned(), ineligibility(&error)))),
        }
    }

    /// Returns whether an active command module of `scope` declares the secret.
    #[must_use]
    #[implements("FR-182-AC-4")]
    pub fn declares_secret(&self, scope: &InstallScope, namespace: &str, name: &str) -> bool {
        self.modules
            .iter()
            .flat_map(|module| &module.routes)
            .any(|route| {
                route.binding.scope == *scope
                    && route.manifest.id.storage_namespace() == namespace
                    && route.manifest.secrets.iter().any(|item| item.name == name)
            })
    }

    /// Registers every command root with its bound authority.
    ///
    /// # Errors
    /// Returns a conflict if two selected scopes or the host own one root.
    #[implements("FR-131-AC-1")]
    pub fn register<'a>(
        &'a self,
        registry: &mut ModuleRegistry<'a>,
    ) -> std::result::Result<(), ExecutionError> {
        for assignment in &self.assignments {
            registry.assign(assignment);
        }
        for module in &self.modules {
            for route in &module.routes {
                registry.register(
                    &module.admitted,
                    route.binding.contribution.name.as_str(),
                    route,
                )?;
            }
        }
        for (root, reason) in &self.ineligible {
            // A newer host may own a root that an older receipt declares.
            if !registry.reserved_roots().contains(root) {
                registry.exclude(root, reason.clone())?;
            }
        }
        if let Some(reason) = self.unavailable {
            registry.mark_unavailable(reason);
        }
        Ok(())
    }
}

struct InstalledRoute {
    environment: Vec<crate::VariablePattern>,
    host: Rc<ModuleHost>,
    manifest: Rc<ModuleManifest>,
    origin: ModuleOrigin,
    binding: ContributionBinding,
}

impl RouteAuthority for InstalledRoute {
    #[implements("FR-203-AC-2", "FR-203-AC-5", "FR-203-AC-8")]
    fn withdrawal(&self) -> Option<crate::Withdrawal> {
        self.host
            .installer(&self.binding.scope)
            .ok()?
            .withdrawal(&self.binding)
            .ok()?
    }

    #[implements("FR-201-AC-3", "FR-200-AC-7")]
    fn assigned_environment(&self) -> &[crate::VariablePattern] {
        &self.environment
    }

    fn origin(&self) -> ModuleOrigin {
        self.origin
    }

    #[implements("FR-064-AC-5", "FR-131-AC-1", "FR-132-AC-1", "FR-132-AC-2")]
    fn launch(
        &self,
        route: &CommandRoute,
        start: &mut dyn FnMut(&Path),
    ) -> std::result::Result<Box<dyn RetainedArtifact>, BrokerFailure> {
        let installer = self.host.installer(&self.binding.scope).map_err(refused)?;
        let lease = installer.authorize(&self.binding).map_err(refused)?;
        require_inputs(
            &self.binding.scope,
            &self.manifest,
            route,
            self.host.secrets.as_ref(),
        )?;
        let ((), pin) = lease
            .start(|pin| {
                start(pin.content());
                Ok(())
            })
            .map_err(refused)?;
        Ok(Box::new(pin))
    }

    #[implements("FR-064-AC-4", "FR-064-AC-6", "FR-131-AC-1")]
    fn operate(
        &self,
        command_path: &[String],
        operation: &Operation,
        start: &mut dyn FnMut(&OperationGrant),
    ) -> std::result::Result<(), BrokerFailure> {
        let installer = self.host.installer(&self.binding.scope).map_err(refused)?;
        let (lease, grant) = installer
            .authorize_broker(&self.binding, command_path, operation)
            .map_err(refused)?;
        lease
            .start(|_| {
                start(&grant);
                Ok(())
            })
            .map(|_| ())
            .map_err(refused)
    }
}

impl RetainedArtifact for ArtifactPin {}

#[implements("FR-203-AC-2", "FR-203-AC-5")]
fn ineligibility(error: &LifecycleError) -> Ineligibility {
    match error.code() {
        LifecycleCode::ReleaseWithdrawn => Ineligibility::Withdrawn(error.to_string()),
        code => Ineligibility::Denied(denial(code)),
    }
}

#[expect(clippy::needless_pass_by_value, reason = "used as an error adapter")]
fn refused(error: LifecycleError) -> BrokerFailure {
    denial(error.code())
}

const fn denial(code: LifecycleCode) -> BrokerFailure {
    match code {
        LifecycleCode::ReleaseWithdrawn | LifecycleCode::TrustDenied => BrokerFailure::TrustDenied,
        LifecycleCode::ModuleInactive => BrokerFailure::ModuleInactive,
        LifecycleCode::ActivationStale | LifecycleCode::ReceiptMissing => {
            BrokerFailure::ActivationStale
        }
        LifecycleCode::ArtifactMismatch => BrokerFailure::ArtifactMismatch,
        LifecycleCode::CapabilityDenied => BrokerFailure::CapabilityDenied,
        LifecycleCode::PublicationUncertain => BrokerFailure::PublicationUncertain,
        LifecycleCode::StorageUnavailable => BrokerFailure::StorageUnavailable,
        _ => BrokerFailure::StateInvalid,
    }
}
