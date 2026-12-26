// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Host ports on which a new cluster publishes HTTP and HTTPS (FR-184).

use std::net::{Ipv4Addr, TcpListener};
use std::num::NonZeroU16;

use ix_trace_rs::implements;

use crate::{Error, ErrorCode};

/// Two different host ports of one cluster.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostPorts {
    http: u16,
    https: u16,
}

impl Default for HostPorts {
    fn default() -> Self {
        Self {
            http: 80,
            https: 443,
        }
    }
}

impl HostPorts {
    /// Admit each selection: a port number or `auto`. An absent one keeps its default.
    ///
    /// # Errors
    /// Refuses other text, port zero and two equal ports.
    #[implements("FR-184-AC-1", "FR-184-AC-2")]
    pub fn resolve(http: Option<&str>, https: Option<&str>) -> Result<Self, Error> {
        // Each listener stays open until both ports are chosen, so `auto` cannot repeat one.
        let mut held = Vec::new();
        let mut select = |text: Option<&str>, default: u16| -> Result<u16, Error> {
            match text {
                None => Ok(default),
                Some("auto") => {
                    let listener =
                        TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|_| refused())?;
                    let port = listener.local_addr().map_err(|_| refused())?.port();
                    held.push(listener);
                    Ok(port)
                }
                Some(text) => text
                    .parse::<NonZeroU16>()
                    .map(NonZeroU16::get)
                    .map_err(|_| refused()),
            }
        };
        let http = select(http, 80)?;
        let https = select(https, 443)?;
        if http == https {
            return Err(refused());
        }
        Ok(Self { http, https })
    }

    /// Ports that a node container publishes. An absent one keeps its default.
    pub(crate) fn published(http: Option<u16>, https: Option<u16>) -> Self {
        let default = Self::default();
        Self {
            http: http.unwrap_or(default.http),
            https: https.unwrap_or(default.https),
        }
    }

    /// Host port of HTTP.
    #[must_use]
    pub const fn http(self) -> u16 {
        self.http
    }

    /// Host port of HTTPS.
    #[must_use]
    pub const fn https(self) -> u16 {
        self.https
    }
}

fn refused() -> Error {
    Error::new(
        ErrorCode::Invalid,
        "Cluster ports must be two different numbers from 1 to 65535, or auto.",
    )
}

#[cfg(test)]
mod tests {
    use ix_trace_rs::trace;

    use super::HostPorts;

    #[trace("FR-184-AC-1", "FR-184-AC-2")]
    #[test]
    fn selections_are_admitted_or_refused() -> Result<(), crate::Error> {
        assert_eq!(HostPorts::resolve(None, None)?, HostPorts::default());
        let automatic = HostPorts::resolve(Some("auto"), Some("auto"))?;
        assert_ne!(automatic.http(), automatic.https());
        assert_ne!(automatic.http(), 0);
        for (http, https) in [("0", "1"), ("x", "1"), ("65536", "1"), ("8443", "8443")] {
            assert!(HostPorts::resolve(Some(http), Some(https)).is_err());
        }
        Ok(())
    }
}
