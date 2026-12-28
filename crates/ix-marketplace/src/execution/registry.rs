// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! One invocation's snapshot of active module commands.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use ix_module::manifest::{
    AdmittedModule, CommandContribution, CommandRoute, DispatchMode, ModuleId,
};
use ix_module::protocol::{BrokerFailure, Operation};
use ix_trace_rs::implements;

use super::authority::{self, RetainedArtifact, RouteAuthority};
use super::broker::OperationProvider;
use super::error::ExecutionError;
use super::supervise::Supervised;
use crate::ModuleOrigin;

/// Why an installed root cannot run.
#[derive(Clone)]
pub(crate) enum Ineligibility {
    /// Current authority or state denies the module.
    Denied(BrokerFailure),
    /// The catalog withdrew the release. The text is the operator's notice.
    Withdrawn(String),
}

/// Active command roots, roots that cannot run, and mediated operations.
///
/// Reading the registry starts no process and confers no authority.
#[derive(Default)]
pub struct ModuleRegistry<'a> {
    reserved: BTreeSet<String>,
    assignments: BTreeMap<String, ModuleId>,
    commands: BTreeMap<String, ModuleCommand<'a>>,
    ineligible: BTreeMap<String, Ineligibility>,
    unavailable: Option<BrokerFailure>,
    operations: Vec<&'a dyn OperationProvider>,
}

impl<'a> ModuleRegistry<'a> {
    /// Create an empty registry for a host that owns `reserved` command roots.
    #[must_use]
    pub fn new(reserved: BTreeSet<String>) -> Self {
        Self {
            reserved,
            ..Self::default()
        }
    }

    /// Return the host's own command roots, for manifest admission.
    #[must_use]
    pub fn reserved_roots(&self) -> &BTreeSet<String> {
        &self.reserved
    }

    /// Keep provider hints separate from the visible, active command list.
    #[implements("FR-200-AC-4")]
    pub fn assign(&mut self, assignment: &crate::RootAssignment) {
        self.assignments
            .insert(assignment.root.to_string(), assignment.module.clone());
    }

    /// Return the assigned provider for a missing command, if known offline.
    #[must_use]
    pub fn assigned_provider(&self, root: &str) -> Option<&ModuleId> {
        self.assignments.get(root)
    }

    /// Register one command root of an admitted module with its bound authority.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionError::RootConflict`] when the host or another
    /// registration owns the root, and [`ExecutionError::RootUndeclared`] when the
    /// module does not declare it.
    #[implements("FR-049-AC-8")]
    pub fn register(
        &mut self,
        module: &'a AdmittedModule,
        root: &str,
        authority: &'a dyn RouteAuthority,
    ) -> Result<(), ExecutionError> {
        let contribution = module
            .manifest()
            .commands
            .iter()
            .find(|command| command.root == root)
            .ok_or_else(|| ExecutionError::RootUndeclared(root.to_owned()))?;
        self.claim(root)?;
        self.commands.insert(
            root.to_owned(),
            ModuleCommand {
                module,
                contribution,
                authority,
            },
        );
        Ok(())
    }

    /// Record an installed root that cannot run, with the reason to report.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionError::RootConflict`] when the root already has an owner.
    pub fn register_ineligible(
        &mut self,
        root: &str,
        reason: BrokerFailure,
    ) -> Result<(), ExecutionError> {
        self.exclude(root, Ineligibility::Denied(reason))
    }

    pub(crate) fn exclude(
        &mut self,
        root: &str,
        reason: Ineligibility,
    ) -> Result<(), ExecutionError> {
        self.claim(root)?;
        self.ineligible.insert(root.to_owned(), reason);
        Ok(())
    }

    /// Record that the installation set could not be read completely.
    ///
    /// Roots without a registration then report `reason` instead of being unknown.
    pub fn mark_unavailable(&mut self, reason: BrokerFailure) {
        self.unavailable = Some(reason);
    }

    /// Register the provider of a mediated operation. The first registration wins.
    pub fn register_operation(&mut self, provider: &'a dyn OperationProvider) {
        self.operations.push(provider);
    }

    /// Return the active command for `root`, or `None` when no module owns it.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionError::Withdrawn`] for a root of a withdrawn release and
    /// [`ExecutionError::Denied`] for any other ineligible root.
    #[implements("FR-203-AC-2", "FR-203-AC-5")]
    pub fn command(&self, root: &str) -> Result<Option<ModuleCommand<'a>>, ExecutionError> {
        if let Some(command) = self.commands.get(root) {
            return Ok(Some(*command));
        }
        match (self.ineligible.get(root), self.unavailable.as_ref()) {
            (Some(Ineligibility::Withdrawn(notice)), _) => {
                Err(ExecutionError::Withdrawn(notice.clone()))
            }
            (Some(Ineligibility::Denied(reason)), _) | (None, Some(reason)) => {
                Err(ExecutionError::Denied(*reason))
            }
            (None, None) => Ok(None),
        }
    }

    /// Iterate over active commands in root order.
    pub fn commands(&self) -> impl Iterator<Item = ModuleCommand<'a>> {
        self.commands.values().copied()
    }

    pub(super) fn operation(&self, operation: &Operation) -> Option<&'a dyn OperationProvider> {
        self.operations
            .iter()
            .copied()
            .find(|provider| provider.operation() == operation)
    }

    fn claim(&self, root: &str) -> Result<(), ExecutionError> {
        if self.reserved.contains(root)
            || self.commands.contains_key(root)
            || self.ineligible.contains_key(root)
        {
            return Err(ExecutionError::RootConflict(root.to_owned()));
        }
        Ok(())
    }
}

/// One active command root.
#[derive(Clone, Copy)]
pub struct ModuleCommand<'a> {
    module: &'a AdmittedModule,
    contribution: &'a CommandContribution,
    authority: &'a dyn RouteAuthority,
}

impl<'a> ModuleCommand<'a> {
    /// Environment patterns approved for this particular command.
    #[must_use]
    #[implements("FR-201-AC-3")]
    pub fn assigned_environment(&self) -> &'a [crate::VariablePattern] {
        self.authority.assigned_environment()
    }

    /// Return the identity of the module that owns the root.
    #[must_use]
    pub fn module_id(&self) -> &'a ModuleId {
        &self.module.manifest().id
    }

    /// Return who vouches for the module that owns the root.
    #[must_use]
    pub fn origin(&self) -> ModuleOrigin {
        self.authority.origin()
    }

    /// Return the admitted root and route declarations.
    #[must_use]
    pub fn contribution(&self) -> &'a CommandContribution {
        self.contribution
    }

    /// Select the route whose path begins `args` and return the arguments after it.
    ///
    /// Admission guarantees that no route path is a prefix of another.
    #[must_use]
    pub fn select<'list, 'args>(
        &self,
        args: &'list [&'args OsStr],
    ) -> Option<(ModuleRoute<'a>, &'list [&'args OsStr])> {
        self.contribution.routes.iter().find_map(|route| {
            let (path, rest) = args.split_at_checked(route.path.len())?;
            let selected = path
                .iter()
                .zip(&route.path)
                .all(|(arg, name)| *arg == name.as_str());
            selected.then_some((
                ModuleRoute {
                    command: *self,
                    route,
                },
                rest,
            ))
        })
    }
}

/// The executable of an admitted route. Its artifact stays pinned until this is dropped.
pub struct PinnedProgram {
    path: PathBuf,
    _artifact: Box<dyn RetainedArtifact>,
}

impl PinnedProgram {
    /// Return the path of the executable in the retained artifact.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// One admitted executable route.
#[derive(Clone, Copy)]
pub struct ModuleRoute<'a> {
    pub(super) command: ModuleCommand<'a>,
    pub(super) route: &'a CommandRoute,
}

impl<'a> ModuleRoute<'a> {
    /// Operator notice or denial for this exact installed release.
    #[must_use]
    #[implements("FR-203-AC-2", "FR-203-AC-5")]
    pub fn withdrawal(&self) -> Option<crate::Withdrawal> {
        self.authority().withdrawal()
    }

    /// Return the command that declares the route.
    #[must_use]
    pub fn command(&self) -> ModuleCommand<'a> {
        self.command
    }

    /// Return the route's admitted help and argument metadata.
    #[must_use]
    pub fn metadata(&self) -> &'a CommandRoute {
        self.route
    }

    /// Return how the executable is invoked.
    #[must_use]
    pub fn mode(&self) -> DispatchMode {
        self.route.executable.mode
    }

    /// Return the command path, beginning with the root.
    #[must_use]
    pub fn command_path(&self) -> Vec<String> {
        std::iter::once(&self.command.contribution.root)
            .chain(&self.route.path)
            .cloned()
            .collect()
    }

    /// Start the route's executable under the authority's lease.
    pub(super) fn launch(
        &self,
        spawn: impl FnOnce(&Path) -> Result<Supervised, ExecutionError>,
    ) -> Result<Supervised, ExecutionError> {
        authority::launch(
            self.command.authority,
            self.route,
            self.entrypoint()?,
            spawn,
        )
    }

    /// Pin the route's executable for a program that starts it by path.
    ///
    /// The authority checks the route as for a start of its own.
    ///
    /// # Errors
    ///
    /// Returns the authority's denial.
    #[implements("FR-187-AC-6")]
    pub fn pin(&self) -> Result<PinnedProgram, ExecutionError> {
        let program = self.entrypoint()?;
        let artifact = authority::pin(self.command.authority, self.route, program)?;
        Ok(PinnedProgram {
            path: program.to_owned(),
            _artifact: artifact,
        })
    }

    fn entrypoint(&self) -> Result<&'a Path, ExecutionError> {
        self.command
            .module
            .entrypoint(&self.route.executable.entrypoint)
            .ok_or(ExecutionError::Denied(BrokerFailure::ArtifactMismatch))
    }

    pub(super) fn protocol(&self) -> Option<u32> {
        self.command.module.protocol()
    }

    pub(super) fn authority(&self) -> &'a dyn RouteAuthority {
        self.command.authority
    }
}
