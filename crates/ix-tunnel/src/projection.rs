// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! What one exposure owns, and how that compares with the observed release (FR-127, FR-128).

use std::collections::BTreeSet;

use ix_trace_rs::implements;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{DesiredHost, Error, Hostname, LegacyEntry, TunnelDomain};

/// One value or rendered host that an exposure adds to a release.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutePart {
    /// An element of `global.tunnelBaseDomains`.
    TunnelDomain(TunnelDomain),
    /// `ingress.exposeOnTunnel` of the entry.
    Toggle,
    /// An element of the entry's `ingress.extraHosts`.
    ExtraHost(Hostname),
    /// A host rule on the entry's Ingress.
    Host(Hostname),
}

/// Exactly the values and hosts that one exposure owns.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Projection {
    /// Installed chart that the projection was planned for.
    pub chart: String,
    /// Umbrella entry that carries the ingress values, or `None` for a single service.
    pub entry: Option<String>,
    /// Full name of the entry, which is also its Ingress name.
    pub label: String,
    /// Owned values and hosts.
    pub parts: BTreeSet<RoutePart>,
}

impl Projection {
    /// Public host names of the exposure.
    pub fn hosts(&self) -> impl Iterator<Item = &Hostname> {
        self.parts.iter().filter_map(|part| match part {
            RoutePart::Host(host) => Some(host),
            _ => None,
        })
    }

    fn domains(&self) -> impl Iterator<Item = &TunnelDomain> {
        self.parts.iter().filter_map(|part| match part {
            RoutePart::TunnelDomain(domain) => Some(domain),
            _ => None,
        })
    }
}

/// Where a release's ingress values live and which name its entry renders.
#[derive(Clone, Copy)]
pub(crate) struct Entry<'a> {
    pub(crate) chart: &'a str,
    pub(crate) name: Option<&'a str>,
    pub(crate) label: &'a str,
}

impl Entry<'_> {
    fn projection(&self, parts: impl IntoIterator<Item = RoutePart>) -> Projection {
        Projection {
            chart: self.chart.to_owned(),
            entry: self.name.map(str::to_owned),
            label: self.label.to_owned(),
            parts: parts.into_iter().collect(),
        }
    }

    /// Plan the parts for a requested host, and return them with that host.
    #[implements("FR-121-AC-3", "FR-127-AC-1")]
    pub(crate) fn plan(
        &self,
        desired: &DesiredHost,
        domain: impl FnOnce() -> Result<TunnelDomain, Error>,
    ) -> Result<(Projection, Hostname), Error> {
        Ok(match desired {
            DesiredHost::Explicit(host) => (
                self.projection([
                    RoutePart::ExtraHost(host.clone()),
                    RoutePart::Host(host.clone()),
                ]),
                host.clone(),
            ),
            DesiredHost::Derived => {
                let domain = domain()?;
                let host = domain.host(self.label)?;
                (
                    self.projection([
                        RoutePart::TunnelDomain(domain),
                        RoutePart::Toggle,
                        RoutePart::Host(host.clone()),
                    ]),
                    host,
                )
            }
        })
    }

    /// Everything that the npm command added for an entry: the derived name in all cases, and
    /// the explicit host name in addition.
    pub(crate) fn legacy(
        &self,
        entry: &LegacyEntry,
        domain: TunnelDomain,
    ) -> Result<Projection, Error> {
        let mut parts = vec![
            RoutePart::Host(domain.host(self.label)?),
            RoutePart::TunnelDomain(domain),
            RoutePart::Toggle,
        ];
        if let Some(name) = &entry.hostname {
            let host = Hostname::try_new(name)?;
            parts.push(RoutePart::ExtraHost(host.clone()));
            parts.push(RoutePart::Host(host));
        }
        Ok(self.projection(parts))
    }
}

/// Which recorded projection a release shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Classification {
    /// The last verified projection, or its absence, is in place.
    Prior,
    /// The proposed projection is in place.
    Proposed,
    /// Neither recorded projection matches the observation.
    Mixed,
}

/// Host rules of one observed Ingress.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Rules {
    pub(crate) hosts: BTreeSet<String>,
    pub(crate) catch_all: bool,
    pub(crate) same_release: bool,
}

impl Rules {
    fn matches(&self, host: &Hostname) -> bool {
        self.catch_all
            || self.hosts.iter().any(|rule| match rule.strip_prefix('*') {
                Some(suffix) => host.as_str().ends_with(suffix),
                None => rule.eq_ignore_ascii_case(host.as_str()),
            })
    }
}

/// Observed ingress values and host rules of one release entry.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReleaseView {
    pub(crate) label: String,
    pub(crate) enabled: bool,
    pub(crate) toggle: bool,
    pub(crate) sibling_toggle: bool,
    pub(crate) domains: Vec<String>,
    pub(crate) extra_hosts: Vec<String>,
    pub(crate) served: BTreeSet<String>,
    pub(crate) neighbors: Vec<Rules>,
}

impl ReleaseView {
    pub(crate) fn holds(&self, part: &RoutePart) -> bool {
        let listed = |values: &[String], name: &str| values.iter().any(|value| value == name);
        match part {
            RoutePart::TunnelDomain(domain) => listed(&self.domains, domain.as_str()),
            RoutePart::Toggle => self.toggle,
            RoutePart::ExtraHost(host) => listed(&self.extra_hosts, host.as_str()),
            RoutePart::Host(host) => self.served.contains(host.as_str()),
        }
    }

    pub(crate) fn holds_all<'p>(&self, parts: impl IntoIterator<Item = &'p RoutePart>) -> bool {
        parts.into_iter().all(|part| self.holds(part))
    }

    pub(crate) fn holds_any<'p>(&self, parts: impl IntoIterator<Item = &'p RoutePart>) -> bool {
        parts.into_iter().any(|part| self.holds(part))
    }

    /// Owned parts to withdraw. A domain that a sibling still publishes under stays.
    #[implements("FR-128-AC-3")]
    pub(crate) fn withdrawn(
        &self,
        owned: Option<&Projection>,
        next: Option<&Projection>,
    ) -> BTreeSet<RoutePart> {
        owned
            .into_iter()
            .flat_map(|projection| &projection.parts)
            .filter(|part| next.is_none_or(|next| !next.parts.contains(*part)))
            .filter(|part| !(self.sibling_toggle && matches!(part, RoutePart::TunnelDomain(_))))
            .cloned()
            .collect()
    }

    /// Whether another entry of the release publishes under a domain that this exposure added.
    fn leaks(&self, projection: &Projection) -> bool {
        !self.sibling_toggle
            && projection.domains().any(|domain| {
                self.neighbors
                    .iter()
                    .filter(|rules| rules.same_release)
                    .flat_map(|rules| &rules.hosts)
                    .any(|host| {
                        host.strip_suffix(domain.as_str())
                            .is_some_and(|label| label.ends_with('.'))
                    })
            })
    }

    #[implements("FR-127-AC-3", "FR-127-AC-4", "FR-128-AC-4")]
    pub(crate) fn classify(
        &self,
        prior: Option<&Projection>,
        proposed: &Projection,
    ) -> Classification {
        let withdrawn = self.withdrawn(prior, Some(proposed));
        let prior_holds = prior.is_none_or(|prior| self.holds_all(&prior.parts));
        let added = proposed
            .parts
            .iter()
            .filter(|part| prior.is_none_or(|prior| !prior.parts.contains(*part)));
        if self.holds_all(&proposed.parts) && !self.holds_any(&withdrawn) && !self.leaks(proposed) {
            Classification::Proposed
        } else if prior_holds && !self.holds_any(added) {
            Classification::Prior
        } else {
            Classification::Mixed
        }
    }

    /// Refuse a plan that would take over or publish more than the requested host.
    #[implements("FR-127-AC-1", "FR-127-AC-2")]
    pub(crate) fn admit(
        &self,
        owned: Option<&Projection>,
        proposed: &Projection,
    ) -> Result<(), Error> {
        let owns = |part: &RoutePart| owned.is_some_and(|owned| owned.parts.contains(part));
        if !self.enabled {
            return Err(Error::conflict(
                "The selected entry has its ingress disabled, so it cannot serve a tunnel host.",
            ));
        }
        if proposed
            .parts
            .iter()
            .any(|part| !owns(part) && self.holds(part))
        {
            return Err(Error::conflict(
                "The release already carries part of this tunnel route, and IX did not add it.",
            ));
        }
        if proposed.parts.contains(&RoutePart::Toggle) {
            let foreign_domain = self.domains.iter().any(|name| {
                !proposed
                    .domains()
                    .chain(owned.into_iter().flat_map(Projection::domains))
                    .any(|domain| domain.as_str() == name)
            });
            let new_domain = proposed
                .domains()
                .any(|domain| !owns(&RoutePart::TunnelDomain(domain.clone())));
            if foreign_domain || (new_domain && self.sibling_toggle) {
                return Err(Error::conflict(
                    "Exposing the derived name would also publish another host of this release.",
                ));
            }
        }
        if proposed
            .hosts()
            .any(|host| self.neighbors.iter().any(|rules| rules.matches(host)))
        {
            return Err(Error::conflict(
                "Another Ingress already routes the requested public host.",
            ));
        }
        Ok(())
    }

    /// Values that withdraw and add exactly the given parts on top of the observed lists.
    #[implements("FR-127-AC-1", "FR-128-AC-3")]
    pub(crate) fn overlay(
        &self,
        entry: Option<&str>,
        withdrawn: &BTreeSet<RoutePart>,
        added: &BTreeSet<RoutePart>,
    ) -> Value {
        let next = |current: &[String], name: fn(&RoutePart) -> Option<&str>| {
            let gone: BTreeSet<_> = withdrawn.iter().filter_map(name).collect();
            let new: Vec<_> = added.iter().filter_map(name).collect();
            (!gone.is_empty() || !new.is_empty()).then(|| {
                let mut list: Vec<&str> = current
                    .iter()
                    .map(String::as_str)
                    .filter(|value| !gone.contains(value))
                    .collect();
                for value in new {
                    if !list.contains(&value) {
                        list.push(value);
                    }
                }
                json!(list)
            })
        };
        let domains = next(&self.domains, |part| match part {
            RoutePart::TunnelDomain(domain) => Some(domain.as_str()),
            _ => None,
        });
        let hosts = next(&self.extra_hosts, |part| match part {
            RoutePart::ExtraHost(host) => Some(host.as_str()),
            _ => None,
        });
        let mut ingress = Map::new();
        if added.contains(&RoutePart::Toggle) || withdrawn.contains(&RoutePart::Toggle) {
            ingress.insert(
                "exposeOnTunnel".to_owned(),
                added.contains(&RoutePart::Toggle).into(),
            );
        }
        ingress.extend(hosts.map(|hosts| ("extraHosts".to_owned(), hosts)));
        let mut overlay = Map::new();
        overlay.extend(
            domains.map(|domains| ("global".to_owned(), json!({ "tunnelBaseDomains": domains }))),
        );
        if !ingress.is_empty() {
            let service = json!({ "ingress": ingress });
            let (key, value) = match entry {
                Some(entry) => (entry, json!({ "ix-service": service })),
                None => ("ix-service", service),
            };
            overlay.insert(key.to_owned(), value);
        }
        Value::Object(overlay)
    }
}
