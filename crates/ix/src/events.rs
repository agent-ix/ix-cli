// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Host-owned application event envelope and readers (FR-207).

use ix_cluster::{ClusterCompletion, ClusterEvent};
use ix_deploy::{DeployCompletion, DeployEvent};
use ix_lifecycle::EventSink;
use ix_marketplace::lifecycle::{ModuleLifecycleEvent, ModuleReport};
use ix_secrets::{SecretEvent, SecretReport};
use ix_trace_rs::implements;
use ix_tunnel::{TunnelEvent, TunnelReport};

use crate::identity::IdentityEvent;

/// One domain event wrapped for host projections.
#[implements("FR-207-AC-1", "FR-207-AC-2", "FR-207-AC-3", "FR-207-AC-4")]
#[derive(Debug)]
pub(crate) enum AppEvent {
    /// Scoped module lifecycle evidence.
    Module(ModuleLifecycleEvent),
    /// Local identity lifecycle evidence.
    Identity(IdentityEvent),
    /// Local deployment lifecycle evidence.
    Deployment(DeployEvent),
    /// Local cluster lifecycle evidence.
    Cluster(ClusterEvent),
    /// Host exposure lifecycle evidence.
    Tunnel(TunnelEvent),
    /// Credential store lifecycle evidence.
    Secret(SecretEvent),
}

/// Buffers the operation event stream until the host projects it.
#[derive(Default)]
pub(crate) struct AppEvents(Vec<AppEvent>);

impl AppEvents {
    /// The ordered wrapped event stream.
    pub(crate) fn as_slice(&self) -> &[AppEvent] {
        &self.0
    }

    /// Reads the terminal report from the wrapped domain event stream.
    #[implements("FR-207-AC-5")]
    pub(crate) fn module_report(&self) -> Option<&ModuleReport> {
        self.0.iter().rev().find_map(|event| match event {
            AppEvent::Module(ModuleLifecycleEvent::Finished(report)) => Some(report),
            AppEvent::Module(_)
            | AppEvent::Identity(_)
            | AppEvent::Deployment(_)
            | AppEvent::Cluster(_)
            | AppEvent::Tunnel(_)
            | AppEvent::Secret(_) => None,
        })
    }

    /// Reads the terminal identity projection from the wrapped event stream.
    #[implements("FR-207-AC-1")]
    pub(crate) fn identity_completion(&self) -> Option<&crate::identity::IdentityCompletion> {
        self.0.iter().rev().find_map(|event| match event {
            AppEvent::Identity(crate::identity::IdentityEvent::Finished(report)) => Some(report),
            _ => None,
        })
    }

    /// Reads the terminal deployment result from the wrapped event stream.
    #[implements("FR-207-AC-2")]
    pub(crate) fn deployment_completion(&self) -> Option<&DeployCompletion> {
        self.0.iter().rev().find_map(|event| match event {
            AppEvent::Deployment(DeployEvent::Finished(report)) => Some(report),
            _ => None,
        })
    }

    /// Reads the terminal cluster result from the wrapped event stream.
    #[implements("FR-207-AC-3")]
    pub(crate) fn cluster_completion(&self) -> Option<&ClusterCompletion> {
        self.0.iter().rev().find_map(|event| match event {
            AppEvent::Cluster(ClusterEvent::Finished(report)) => Some(report),
            _ => None,
        })
    }

    /// Reads the terminal tunnel report from the wrapped event stream.
    #[implements("FR-207-AC-3")]
    pub(crate) fn tunnel_report(&self) -> Option<&TunnelReport> {
        self.0.iter().rev().find_map(|event| match event {
            AppEvent::Tunnel(TunnelEvent::Finished(report)) => Some(report.as_ref()),
            _ => None,
        })
    }

    /// Reads the terminal secret report from the wrapped event stream.
    #[implements("FR-207-AC-4")]
    pub(crate) fn secret_report(&self) -> Option<&SecretReport> {
        self.0.iter().rev().find_map(|event| match event {
            AppEvent::Secret(SecretEvent::Finished(report)) => Some(report),
            _ => None,
        })
    }
}

impl EventSink<ModuleLifecycleEvent> for AppEvents {
    fn emit(&mut self, event: ModuleLifecycleEvent) {
        self.0.push(AppEvent::Module(event));
    }
}

impl EventSink<IdentityEvent> for AppEvents {
    fn emit(&mut self, event: IdentityEvent) {
        self.0.push(AppEvent::Identity(event));
    }
}

impl EventSink<DeployEvent> for AppEvents {
    fn emit(&mut self, event: DeployEvent) {
        self.0.push(AppEvent::Deployment(event));
    }
}

impl EventSink<ClusterEvent> for AppEvents {
    fn emit(&mut self, event: ClusterEvent) {
        self.0.push(AppEvent::Cluster(event));
    }
}

impl EventSink<TunnelEvent> for AppEvents {
    fn emit(&mut self, event: TunnelEvent) {
        self.0.push(AppEvent::Tunnel(event));
    }
}

impl EventSink<SecretEvent> for AppEvents {
    fn emit(&mut self, event: SecretEvent) {
        self.0.push(AppEvent::Secret(event));
    }
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
