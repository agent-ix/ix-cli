// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Service host identity and the plain HTTP policy.

use std::fmt;

use ix_trace_rs::implements;
use url::Url;

use crate::error::AuthError;

/// The lowercase host and optional port that own one login session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ServiceHost(String);

impl ServiceHost {
    /// Reads the host of a stored record, whose text may carry a scheme and a path.
    pub(crate) fn recorded(text: &str) -> Self {
        let text = text.trim().to_lowercase();
        let authority = text
            .split_once("://")
            .map_or(text.as_str(), |(_, rest)| rest);
        Self(
            authority
                .split_once('/')
                .map_or(authority, |(authority, _)| authority)
                .to_owned(),
        )
    }

    /// Returns the key component that the npm entrypoint also derives for this host.
    #[implements("FR-172-AC-7")]
    pub(crate) fn slug(&self) -> String {
        let mut slug = String::new();
        for character in self.0.chars() {
            if character.is_ascii_lowercase() || character.is_ascii_digit() {
                slug.push(character);
            } else if !slug.is_empty() && !slug.ends_with('-') {
                slug.push('-');
            }
        }
        let readable = slug.trim_end_matches('-');
        let prefix = match readable.chars().next() {
            None => "host",
            Some(first) if first.is_ascii_digit() => "h-",
            Some(_) => "",
        };
        format!("{prefix}{readable}-{}", base36(fnv1a(&self.0)))
    }
}

impl fmt::Display for ServiceHost {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Hashes UTF-16 code units, as the baseline does.
fn fnv1a(text: &str) -> u32 {
    text.encode_utf16().fold(0x811c_9dc5, |hash, unit| {
        (hash ^ u32::from(unit)).wrapping_mul(0x0100_0193)
    })
}

fn base36(mut value: u32) -> String {
    let mut digits = [b'0'; 7];
    for digit in digits.iter_mut().rev() {
        let next = u8::try_from(value % 36).unwrap_or_default();
        *digit = if next < 10 {
            b'0' + next
        } else {
            b'a' + next - 10
        };
        value /= 36;
    }
    digits.into_iter().map(char::from).collect()
}

/// A host from the command line and the origin that serves it.
#[derive(Debug)]
pub(crate) struct Endpoint {
    host: ServiceHost,
    origin: Url,
    insecure: bool,
}

impl Endpoint {
    /// Admits the operator's host text. `insecure` allows plain HTTP for any host.
    #[implements("FR-171-AC-3")]
    pub(crate) fn parse(text: &str, insecure: bool) -> Result<Self, AuthError> {
        let refused = |character: char| {
            character.is_whitespace() || character.is_control() || "@?#%\\".contains(character)
        };
        if text.contains(refused) {
            return Err(AuthError::HostInvalid);
        }
        let scheme = match text.split_once("://") {
            None => "https",
            Some((scheme, _)) if scheme.eq_ignore_ascii_case("https") => "https",
            Some((scheme, _)) if scheme.eq_ignore_ascii_case("http") => "http",
            Some(_) => return Err(AuthError::HostInvalid),
        };
        let host = ServiceHost::recorded(text);
        if host.0.ends_with(':') {
            return Err(AuthError::HostInvalid);
        }
        let origin =
            Url::parse(&format!("{scheme}://{host}/")).map_err(|_| AuthError::HostInvalid)?;
        let endpoint = Self {
            host,
            origin,
            insecure,
        };
        if !endpoint.allows(&endpoint.origin) {
            return Err(AuthError::HostInsecure);
        }
        Ok(endpoint)
    }

    pub(crate) fn host(&self) -> &ServiceHost {
        &self.host
    }

    /// Returns the address of `path` on the service origin.
    pub(crate) fn address(&self, path: &str) -> Url {
        let mut address = self.origin.clone();
        address.set_path(path);
        address
    }

    /// Admits an endpoint that the service names on its own origin.
    pub(crate) fn own(&self, address: &str) -> Option<Url> {
        let address = plain(address)?;
        (address.origin() == self.origin.origin()).then_some(address)
    }

    /// Admits a page that a browser opens under the same HTTP policy as the host.
    pub(crate) fn page(&self, address: &str) -> Option<Url> {
        plain(address).filter(|address| self.allows(address))
    }

    fn allows(&self, address: &Url) -> bool {
        match address.scheme() {
            "https" => true,
            "http" => {
                self.insecure
                    || address
                        .host_str()
                        .is_some_and(|host| host == "dev.ix" || host.ends_with(".dev.ix"))
            }
            _ => false,
        }
    }
}

/// Parses an absolute address without user information.
fn plain(address: &str) -> Option<Url> {
    Url::parse(address)
        .ok()
        .filter(|address| address.username().is_empty() && address.password().is_none())
}

#[cfg(test)]
mod tests {
    use ix_trace_rs::trace;

    use super::{Endpoint, ServiceHost};
    use crate::error::AuthError;

    #[trace("FR-172-AC-7")]
    #[test]
    fn slugs_equal_the_baseline_output() {
        for (host, slug) in [
            ("filament.dev.ix", "filament-dev-ix-0cnutlt"),
            (
                "https://Filament.dev.ix/whatever",
                "filament-dev-ix-0cnutlt",
            ),
            ("filament.dev.ix:8443", "filament-dev-ix-8443-0w1ne94"),
            ("foo.bar.dev.ix", "foo-bar-dev-ix-1n5yov4"),
            ("foo-bar.dev.ix", "foo-bar-dev-ix-15vm479"),
            ("9-leading.ix", "h-9-leading-ix-124s0bi"),
            ("127.0.0.1:8080", "h-127-0-0-1-8080-1opf9v0"),
            ("[::1]:8080", "h-1-8080-0if25su"),
            ("b\u{fc}cher.ix", "b-cher-ix-12fk156"),
        ] {
            assert_eq!(ServiceHost::recorded(host).slug(), slug, "{host}");
        }
    }

    #[trace("FR-171-AC-3")]
    #[test]
    fn hosts_select_an_origin_or_are_refused() -> Result<(), AuthError> {
        for (host, insecure, origin) in [
            ("service.example", false, "https://service.example/"),
            (
                "HTTPS://Service.Example:8443/some/path",
                false,
                "https://service.example:8443/",
            ),
            ("http://dev.ix", false, "http://dev.ix/"),
            ("http://filament.dev.ix", false, "http://filament.dev.ix/"),
            ("http://127.0.0.1:80", true, "http://127.0.0.1/"),
            ("127.0.0.1:81", true, "https://127.0.0.1:81/"),
        ] {
            let endpoint = Endpoint::parse(host, insecure)?;
            assert_eq!(endpoint.address("/").as_str(), origin, "{host}");
        }
        for host in [
            "http://service.example",
            "http://notdev.ix",
            "http://dev.ix.example",
        ] {
            assert!(
                matches!(Endpoint::parse(host, false), Err(AuthError::HostInsecure)),
                "{host}"
            );
        }
        for host in [
            "",
            "https://",
            "/path",
            "http:/service.example",
            "ftp://service.example",
            "user@service.example",
            "user:word@service.example",
            "service.example?query",
            "service.example#part",
            "service.example/%2e",
            "service.example\\part",
            " service.example",
            "service.example\n",
            "service.example:port",
            "service.example:",
        ] {
            assert!(
                matches!(Endpoint::parse(host, true), Err(AuthError::HostInvalid)),
                "{host:?}"
            );
        }
        Ok(())
    }
}
