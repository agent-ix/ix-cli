// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Observe and reconcile the two managed LAN certificate contracts (FR-070).

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use x509_parser::extensions::GeneralName;
use x509_parser::pem::parse_x509_pem;

use crate::cluster::{PROVIDER_LIMIT, argv, dns_label, malformed, nap, time_left};
use crate::{Cluster, Context, DeploymentGuard, Error, ErrorCode, Executor};

#[derive(Clone, Copy)]
pub(crate) struct Leaf {
    name: &'static str,
    namespace: &'static str,
    secret: &'static str,
}

pub(crate) const WILDCARD: Leaf = Leaf {
    name: "ix-dev-wildcard-cert",
    namespace: "default",
    secret: "ix-dev-wildcard-tls",
};
pub(crate) const INGRESS: Leaf = Leaf {
    name: "ix-tls",
    namespace: "ingress-nginx",
    secret: "ix-tls",
};
const LEAVES: [Leaf; 2] = [WILDCARD, INGRESS];
const ISSUER: &str = "ix-local-issuer";

/// Select the reconciliation mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshMode {
    /// Apply the declared leaf resources and wait for issuance.
    Apply,
    /// Skip writes when both issued leaves already satisfy the request.
    IfNeeded,
}

/// Result of observing both managed certificates.
pub struct CertificateReport {
    /// Whether manifests were applied.
    pub applied: bool,
    /// Issued DNS SAN entries for the ingress TLS Secret.
    pub ingress_sans: BTreeSet<String>,
}

impl<E: Executor> Cluster<'_, E> {
    /// Reconcile only the two managed leaf Certificates on the verified target.
    ///
    /// # Errors
    /// Returns a typed target, provider, malformed certificate or deadline failure.
    #[implements("FR-070-AC-1", "FR-070-AC-2", "FR-070-AC-3", "FR-070-AC-4")]
    pub fn refresh(
        &self,
        mode: RefreshMode,
        hosts: &[String],
        timeout: Duration,
    ) -> Result<CertificateReport, Error> {
        let sans = desired_sans(hosts)?;
        certificate_deadline(self.executor, timeout)?;
        let _lease = self.lease()?;
        self.existing()?;
        let context = self.context()?;
        self.refresh_context(&context, &sans, timeout, mode)
    }

    /// Conditionally refresh certificates through the exact deployment guard and context.
    ///
    /// # Errors
    /// Returns a typed target, provider, malformed certificate or deadline failure.
    #[implements("FR-120-AC-3")]
    pub fn refresh_for_deployment_under_guard(
        &self,
        guard: &DeploymentGuard<'_>,
        hosts: &[String],
        timeout: Duration,
    ) -> Result<Option<Error>, Error> {
        let result = self.refresh_under_guard(guard, hosts, timeout);
        match result {
            Ok(_) => Ok(None),
            Err(error) if error.code() == ErrorCode::Interrupted => Err(error),
            Err(error) => Ok(Some(error)),
        }
    }

    fn refresh_under_guard(
        &self,
        guard: &DeploymentGuard<'_>,
        hosts: &[String],
        timeout: Duration,
    ) -> Result<CertificateReport, Error> {
        let sans = desired_sans(hosts)?;
        certificate_deadline(self.executor, timeout)?;
        self.reverify(guard.deployment())?;
        self.refresh_context(guard.context(), &sans, timeout, RefreshMode::IfNeeded)
    }

    fn refresh_context(
        &self,
        context: &Context,
        sans: &BTreeSet<String>,
        timeout: Duration,
        mode: RefreshMode,
    ) -> Result<CertificateReport, Error> {
        let wildcard = self.observe_leaf(context, WILDCARD, sans, PROVIDER_LIMIT)?;
        let ingress = self.observe_leaf(context, INGRESS, sans, PROVIDER_LIMIT)?;
        if mode == RefreshMode::IfNeeded
            && wildcard.is_some()
            && let Some(ingress_sans) = ingress
        {
            return Ok(CertificateReport {
                applied: false,
                ingress_sans,
            });
        }
        for leaf in LEAVES {
            self.apply_leaf(context, leaf, sans)?;
        }
        let ingress_sans = self.wait_leaves(context, sans, timeout)?;
        Ok(CertificateReport {
            applied: true,
            ingress_sans,
        })
    }

    /// Run the conditional refresh ahead of a deployment.
    ///
    /// Returns a warning when the certificates could not be verified or reconciled. The
    /// deployment goes on in that case.
    ///
    /// # Errors
    /// Returns only an interruption, which ends the invocation.
    #[implements("FR-120-AC-3")]
    pub fn refresh_for_deployment(
        &self,
        hosts: &[String],
        timeout: Duration,
    ) -> Result<Option<Error>, Error> {
        match self.refresh(RefreshMode::IfNeeded, hosts, timeout) {
            Ok(_) => Ok(None),
            Err(error) if error.code() == ErrorCode::Interrupted => Err(error),
            Err(error) => Ok(Some(error)),
        }
    }

    pub(crate) fn apply_leaf(
        &self,
        context: &Context,
        leaf: Leaf,
        sans: &BTreeSet<String>,
    ) -> Result<(), Error> {
        self.managed_resource(context, leaf, PROVIDER_LIMIT)?;
        let manifest = Manifest {
            api_version: "cert-manager.io/v1",
            kind: "Certificate",
            metadata: Metadata {
                name: leaf.name,
                namespace: leaf.namespace,
            },
            spec: Spec {
                secret_name: leaf.secret,
                dns_names: sans,
                issuer_ref: default_issuer(),
            },
        };
        let bytes = serde_json::to_vec(&manifest).map_err(|_| malformed())?;
        self.kube(context, &argv(["apply", "-f", "-"]), &bytes, PROVIDER_LIMIT)?;
        Ok(())
    }

    pub(crate) fn wait_leaves(
        &self,
        context: &Context,
        sans: &BTreeSet<String>,
        timeout: Duration,
    ) -> Result<BTreeSet<String>, Error> {
        let deadline = certificate_deadline(self.executor, timeout)?;
        let mut pending = LEAVES.iter().map(|leaf| leaf.name).collect::<Vec<_>>();
        while let Some(remaining) = time_left(self.executor, deadline) {
            let mut current_pending = Vec::new();
            let mut ingress = None;
            for leaf in LEAVES {
                let Some(remaining) = time_left(self.executor, deadline) else {
                    break;
                };
                match self.observe_leaf(context, leaf, sans, remaining.min(PROVIDER_LIMIT)) {
                    Ok(Some(names)) => {
                        if leaf.name == INGRESS.name {
                            ingress = Some(names);
                        }
                    }
                    Ok(None) => current_pending.push(leaf.name),
                    Err(error) if error.code() == ErrorCode::Timeout => {
                        current_pending.push(leaf.name);
                    }
                    Err(error) => return Err(error),
                }
            }
            if current_pending.is_empty()
                && let Some(ingress) = ingress
            {
                return Ok(ingress);
            }
            if !current_pending.is_empty() {
                pending = current_pending;
            }
            nap(
                self.executor,
                deadline.min(self.executor.now() + remaining.min(Duration::from_secs(5))),
            )?;
        }
        Err(Error::new(
            ErrorCode::Timeout,
            format!(
                "Certificates not ready with the requested SANs: {}.",
                pending.join(", ")
            ),
        ))
    }

    fn managed_resource(
        &self,
        context: &Context,
        leaf: Leaf,
        timeout: Duration,
    ) -> Result<Option<Certificate>, Error> {
        let result = self.kube(
            context,
            &argv([
                "get",
                "certificate",
                leaf.name,
                "-n",
                leaf.namespace,
                "--ignore-not-found",
                "-o",
                "json",
            ]),
            &[],
            timeout,
        )?;
        if result.iter().all(u8::is_ascii_whitespace) {
            return Ok(None);
        }
        let certificate: Certificate = serde_json::from_slice(&result).map_err(|_| malformed())?;
        if certificate.spec.secret_name != leaf.secret
            || certificate.spec.issuer_ref != default_issuer()
        {
            return Err(Error::new(
                ErrorCode::Target,
                format!(
                    "Certificate {}/{} conflicts with the managed leaf.",
                    leaf.namespace, leaf.name
                ),
            ));
        }
        Ok(Some(certificate))
    }

    fn observe_leaf(
        &self,
        context: &Context,
        leaf: Leaf,
        desired: &BTreeSet<String>,
        timeout: Duration,
    ) -> Result<Option<BTreeSet<String>>, Error> {
        let started = self.executor.now();
        let Some(certificate) = self.managed_resource(context, leaf, timeout)? else {
            return Ok(None);
        };
        if !desired.is_subset(&certificate.spec.dns_names) || !certificate.ready() {
            return Ok(None);
        }
        let remaining = timeout
            .checked_sub(self.executor.now().saturating_duration_since(started))
            .ok_or_else(|| Error::new(ErrorCode::Timeout, "Certificate observation timed out."))?;
        let result = self.kube(
            context,
            &argv([
                "get",
                "secret",
                leaf.secret,
                "-n",
                leaf.namespace,
                "--ignore-not-found",
                "-o",
                r"jsonpath={.data.tls\.crt}",
            ]),
            &[],
            remaining,
        )?;
        if result.iter().all(u8::is_ascii_whitespace) {
            return Ok(None);
        }
        let sans = public_sans(&result)?;
        Ok(desired.is_subset(&sans).then_some(sans))
    }
}

fn certificate_deadline(executor: &impl Executor, timeout: Duration) -> Result<Instant, Error> {
    executor
        .now()
        .checked_add(timeout)
        .filter(|_| !timeout.is_zero())
        .ok_or_else(|| {
            Error::new(
                ErrorCode::Invalid,
                "Certificate deadline is outside the supported range.",
            )
        })
}

pub(crate) fn desired_sans(hosts: &[String]) -> Result<BTreeSet<String>, Error> {
    if hosts.is_empty()
        || hosts.iter().any(|host| {
            host.len() > 253
                || !host.contains('.')
                || !host
                    .split('.')
                    .all(|label| label.len() <= 63 && dns_label(&label.to_ascii_lowercase()))
        })
    {
        return Err(Error::new(
            ErrorCode::Invalid,
            "Provide one or more valid LAN domain suffixes.",
        ));
    }
    Ok(hosts.iter().map(|host| format!("*.{host}")).collect())
}

fn public_sans(encoded: &[u8]) -> Result<BTreeSet<String>, Error> {
    let invalid = || {
        Error::new(
            ErrorCode::Provider,
            "The issued TLS certificate could not be decoded.",
        )
    };
    let decoded = STANDARD
        .decode(encoded.trim_ascii())
        .map_err(|_| invalid())?;
    let (_, pem) = parse_x509_pem(&decoded).map_err(|_| invalid())?;
    let cert = pem.parse_x509().map_err(|_| invalid())?;
    let extension = cert.subject_alternative_name().map_err(|_| invalid())?;
    Ok(extension
        .into_iter()
        .flat_map(|extension| &extension.value.general_names)
        .filter_map(|name| {
            if let GeneralName::DNSName(name) = name {
                Some((*name).to_owned())
            } else {
                None
            }
        })
        .collect())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Manifest<'a> {
    api_version: &'static str,
    kind: &'static str,
    metadata: Metadata,
    spec: Spec<&'a BTreeSet<String>, &'static str>,
}

#[derive(Serialize)]
struct Metadata {
    name: &'static str,
    namespace: &'static str,
}

#[derive(Deserialize)]
struct Certificate {
    metadata: Generation,
    spec: Spec<BTreeSet<String>, String>,
    #[serde(default)]
    status: Status,
}

impl Certificate {
    fn ready(&self) -> bool {
        self.status.conditions.iter().any(|condition| {
            condition.kind == "Ready"
                && condition.status == "True"
                && condition
                    .observed_generation
                    .is_none_or(|value| value == self.metadata.generation)
        })
    }
}

#[derive(Deserialize)]
struct Generation {
    generation: u64,
}

#[derive(Deserialize, Default)]
struct Status {
    #[serde(default)]
    conditions: Vec<Condition>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Condition {
    #[serde(rename = "type")]
    kind: String,
    status: String,
    observed_generation: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Spec<S, T> {
    secret_name: T,
    dns_names: S,
    issuer_ref: Issuer<T>,
}

#[derive(Deserialize, Serialize)]
struct Issuer<T> {
    name: T,
    kind: T,
    group: T,
}

impl<T: PartialEq<&'static str>> PartialEq<Issuer<&'static str>> for Issuer<T> {
    fn eq(&self, other: &Issuer<&'static str>) -> bool {
        self.name == other.name && self.kind == other.kind && self.group == other.group
    }
}

fn default_issuer() -> Issuer<&'static str> {
    Issuer {
        name: ISSUER,
        kind: "ClusterIssuer",
        group: "cert-manager.io",
    }
}
