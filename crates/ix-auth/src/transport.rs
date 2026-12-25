// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bounded HTTP requests and the time that a login spends waiting.

use std::time::{Duration, Instant};

use ix_trace_rs::implements;
use jiff::Timestamp;
use ureq::Agent;
use ureq::http::Response;
use url::Url;
use zeroize::Zeroizing;

const REQUEST_LIMIT: Duration = Duration::from_secs(15);
const RESPONSE_LIMIT: u64 = 1024 * 1024;

/// A complete response. The body can hold tokens.
pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) body: Zeroizing<Vec<u8>>,
}

impl Reply {
    pub(crate) fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// No complete response arrived within the limits.
#[derive(Debug)]
pub(crate) struct Unanswered;

/// Requests to a login service.
pub(crate) trait Transport {
    fn get(&self, address: &Url) -> Result<Reply, Unanswered>;

    /// Sends a JSON document.
    fn post(&self, address: &Url, document: &str) -> Result<Reply, Unanswered>;
}

/// Requests over HTTP without redirects or a proxy.
pub(crate) struct Http(Agent);

impl Http {
    #[implements("FR-171-AC-4")]
    pub(crate) fn new() -> Self {
        Self(
            Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .max_redirects_will_error(false)
                .http_status_as_error(false)
                .timeout_global(Some(REQUEST_LIMIT))
                .build()
                .into(),
        )
    }
}

impl Transport for Http {
    fn get(&self, address: &Url) -> Result<Reply, Unanswered> {
        read(
            self.0
                .get(address.as_str())
                .header("Accept", "application/json")
                .call(),
        )
    }

    fn post(&self, address: &Url, document: &str) -> Result<Reply, Unanswered> {
        read(
            self.0
                .post(address.as_str())
                .header("Accept", "application/json")
                .header("Content-Type", "application/json")
                .send(document),
        )
    }
}

fn read(response: Result<Response<ureq::Body>, ureq::Error>) -> Result<Reply, Unanswered> {
    let mut response = response.map_err(|_| Unanswered)?;
    let body = response
        .body_mut()
        .with_config()
        .limit(RESPONSE_LIMIT)
        .read_to_vec()
        .map_err(|_| Unanswered)?;
    Ok(Reply {
        status: response.status().as_u16(),
        body: Zeroizing::new(body),
    })
}

/// Time for deadlines, waits and recorded expiry.
pub(crate) trait Clock {
    /// Time since a fixed point that wall-clock changes do not move.
    fn elapsed(&self) -> Duration;

    fn now(&self) -> Timestamp;

    fn sleep(&self, duration: Duration);
}

pub(crate) struct SystemClock(Instant);

impl SystemClock {
    pub(crate) fn new() -> Self {
        Self(Instant::now())
    }
}

impl Clock for SystemClock {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }

    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}
