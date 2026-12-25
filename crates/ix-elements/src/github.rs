// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! GitHub topic search for element repositories (FR-145).

use std::ffi::OsString;
use std::time::Duration;

use ix_trace_rs::implements;
use serde::Deserialize;
use ureq::http::HeaderValue;
use url::Url;

use crate::{ElementDiscovery, ElementError, ElementErrorCode, RepositoryListing};

const TOKEN_VARIABLES: [&str; 5] = [
    "IX_GITHUB_TOKEN",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "IX_GHCR_TOKEN",
    "CR_PAT",
];
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;
const PAGE_SIZE: usize = 100;
/// GitHub search serves at most 1000 results.
const MAX_PAGES: usize = 10;
const INCOMPLETE: &str = "The result is incomplete.";

/// GitHub API authorization with no display or wire representation.
pub struct GitHubToken(HeaderValue);

impl GitHubToken {
    /// Reads the first nonempty token variable supported by npm IX.
    ///
    /// # Errors
    /// Returns `element_discovery_failed` when the selected value cannot be a token.
    #[implements("FR-145-AC-1")]
    pub fn from_environment(
        variable: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Option<Self>, ElementError> {
        for name in TOKEN_VARIABLES {
            let Some(value) = variable(name) else {
                continue;
            };
            let unusable = || {
                ElementError::new(
                    ElementErrorCode::DiscoveryFailed,
                    format!("{name} does not hold a usable GitHub token."),
                )
            };
            let value = value.to_str().ok_or_else(unusable)?.trim();
            if value.is_empty() {
                continue;
            }
            let mut header =
                HeaderValue::from_str(&format!("Bearer {value}")).map_err(|_| unusable())?;
            header.set_sensitive(true);
            return Ok(Some(Self(header)));
        }
        Ok(None)
    }
}

/// Redirect-free adapter for the GitHub repository search API.
pub struct GitHub {
    agent: ureq::Agent,
    endpoint: &'static str,
    token: Option<GitHubToken>,
}

impl GitHub {
    /// Creates the adapter without opening a connection.
    #[must_use]
    pub fn new(token: Option<GitHubToken>) -> Self {
        Self::with_endpoint("https://api.github.com/search/repositories", true, token)
    }

    fn with_endpoint(endpoint: &'static str, https_only: bool, token: Option<GitHubToken>) -> Self {
        let config = ureq::Agent::config_builder()
            .https_only(https_only)
            .max_redirects(0)
            .max_redirects_will_error(true)
            .timeout_global(Some(REQUEST_TIMEOUT))
            .build();
        Self {
            agent: config.into(),
            endpoint,
            token,
        }
    }

    fn page(&self, owner: &str, page: usize) -> Result<SearchPage, ElementError> {
        let failed = |reason: String| failed(owner, &reason);
        let url = Url::parse_with_params(
            self.endpoint,
            [
                ("q", format!("topic:ix-element org:{owner}")),
                ("per_page", PAGE_SIZE.to_string()),
                ("page", page.to_string()),
            ],
        )
        .map_err(|_| failed("The search URL is invalid.".to_owned()))?;
        let mut request = self
            .agent
            .get(url.as_str())
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28");
        if let Some(token) = &self.token {
            request = request.header("authorization", token.0.clone());
        }
        let response = request.call().map_err(|error| match error {
            ureq::Error::StatusCode(status) => failed(format!("GitHub returned status {status}.")),
            _ => failed("GitHub could not be reached.".to_owned()),
        })?;
        let bytes = response
            .into_body()
            .into_with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_vec()
            .map_err(|_| failed("The response could not be read.".to_owned()))?;
        let page: SearchPage = serde_json::from_slice(&bytes)
            .map_err(|_| failed("The response is not a repository list.".to_owned()))?;
        if page.incomplete_results || page.total_count > MAX_PAGES * PAGE_SIZE {
            return Err(failed(INCOMPLETE.to_owned()));
        }
        Ok(page)
    }
}

fn failed(owner: &str, reason: &str) -> ElementError {
    ElementError::new(
        ElementErrorCode::DiscoveryFailed,
        format!("GitHub element search failed for '{owner}'. {reason}"),
    )
    .with_context("tap", format!("github.com/{owner}"))
}

impl ElementDiscovery for GitHub {
    #[implements("FR-145-AC-1")]
    fn repositories(&self, owner: &str) -> Result<Vec<RepositoryListing>, ElementError> {
        let mut repositories = Vec::new();
        for number in 1..=MAX_PAGES {
            let page = self.page(owner, number)?;
            let last = page.items.len() < PAGE_SIZE;
            repositories.extend(page.items.into_iter().map(|item| RepositoryListing {
                name: item.name,
                description: item.description.unwrap_or_default(),
            }));
            if repositories.len() >= page.total_count {
                return Ok(repositories);
            }
            if last {
                break;
            }
        }
        Err(failed(owner, INCOMPLETE))
    }
}

// GitHub returns further members. Only these typed projections are consumed.
#[derive(Deserialize)]
struct SearchPage {
    total_count: usize,
    incomplete_results: bool,
    items: Vec<SearchItem>,
}

#[derive(Deserialize)]
struct SearchItem {
    name: String,
    description: Option<String>,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;

    use ix_trace_rs::trace;
    use serde_json::json;

    use super::*;

    /// Serves one response for each request and returns the request heads.
    fn serve(responses: Vec<(&'static str, String)>) -> (GitHub, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/search", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            responses
                .into_iter()
                .map(|(status, body)| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let head: Vec<_> = BufReader::new(&stream)
                        .lines()
                        .map(Result::unwrap)
                        .take_while(|line| !line.is_empty())
                        .collect();
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\nlocation: http://127.0.0.1:1/\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                    head.join("\n").to_lowercase()
                })
                .collect()
        });
        let token = GitHubToken::from_environment(|name| match name {
            "IX_GITHUB_TOKEN" => Some(" ".into()),
            "GH_TOKEN" => Some("fixture-token".into()),
            "CR_PAT" => Some("other".into()),
            _ => None,
        })
        .unwrap();
        // The process exits after the test, so the leaked endpoint is bounded.
        (GitHub::with_endpoint(endpoint.leak(), false, token), server)
    }

    fn page(total: usize, names: impl Iterator<Item = usize>) -> String {
        let items: Vec<_> = names
            .map(|number| json!({"name": format!("r{number}"), "description": null, "id": number}))
            .collect();
        json!({"total_count": total, "incomplete_results": false, "items": items}).to_string()
    }

    #[test]
    #[trace("FR-145-AC-1")]
    fn every_page_is_read_with_the_first_nonempty_token() {
        let (github, server) = serve(vec![
            ("200 OK", page(101, 0..100)),
            ("200 OK", page(101, 100..101)),
        ]);
        let repositories = github.repositories("vendor").unwrap();
        assert_eq!(repositories.len(), 101);
        assert!(repositories.iter().all(|item| item.description.is_empty()));
        for (index, request) in server.join().unwrap().iter().enumerate() {
            let line = request.lines().next().unwrap();
            assert_eq!(
                line,
                format!(
                    "get /search?q=topic%3aix-element+org%3avendor&per_page=100&page={} http/1.1",
                    index + 1
                )
            );
            assert_eq!(request.matches("fixture-token").count(), 1);
            assert!(request.contains("authorization: bearer fixture-token"));
        }
    }

    #[test]
    #[trace("FR-145-AC-1")]
    fn incomplete_or_malformed_results_are_refused() {
        for (status, body) in [
            ("302 Found", String::new()),
            ("403 Forbidden", "{}".to_owned()),
            ("200 OK", "{}".to_owned()),
            ("200 OK", page(1001, 0..100)),
            ("200 OK", page(101, 0..50)),
            ("200 OK", page(1, 0..0)),
            (
                "200 OK",
                json!({"total_count": 0, "incomplete_results": true, "items": []}).to_string(),
            ),
        ] {
            let (github, server) = serve(vec![(status, body)]);
            let error = github.repositories("vendor").unwrap_err();
            assert_eq!(error.code(), ElementErrorCode::DiscoveryFailed);
            assert!(!error.to_string().contains("fixture-token"));
            assert_eq!(server.join().unwrap().len(), 1);
        }
        let error = GitHubToken::from_environment(|_| Some(std::ffi::OsString::from("bad\ntoken")))
            .err()
            .unwrap();
        assert!(!error.to_string().contains("bad"));
    }
}
