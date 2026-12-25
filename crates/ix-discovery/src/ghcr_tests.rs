// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Loopback TLS evidence for GitHub/GHCR request and credential boundaries.

#![allow(clippy::unwrap_used)]

use std::cell::Cell;
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Write as _};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use aws_lc_rs::digest::{SHA256, digest};
use ix_trace_rs::trace;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde_json::json;
use ureq::tls::{Certificate, RootCerts, TlsConfig};

use super::{
    AuthorizedCharts, ChartSource, Ghcr, RegistryCredential, RegistryCredentialLookup, latest_tag,
};
use crate::{
    Chart, ChartArtifact, ChartRepository, DeployableRole, DiscoveryError, DiscoveryErrorCode,
    GhcrOrganization, PublicChartSource,
};

const TLS_CA: &[u8] = include_bytes!("../../ix-marketplace/tests/fixtures/loopback-ca.der");
const TLS_CERT: &[u8] = include_bytes!("../../ix-marketplace/tests/fixtures/loopback-server.der");
const TLS_KEY: &[u8] = include_bytes!("../../ix-marketplace/tests/fixtures/loopback-test-key.der");
const APP: &str = r#"{"schemaVersion":2,"config":{"mediaType":"application/vnd.cncf.helm.config.v1+json","size":33},"layers":[{"mediaType":"application/vnd.cncf.helm.chart.content.v1.tar+gzip","size":300}],"annotations":{"org.agent-ix.deployable":"app","org.agent-ix.namespace":" auth ","org.agent-ix.title":"Fixture App","org.agent-ix.category":"infra","org.agent-ix.entry":"primary","org.agent-ix.tags":"core, ix-core, , core","org.opencontainers.image.source":"https://example.test/chart","other":"annotation"}}"#;
const SERVICE: &str = r#"{"schemaVersion":2,"config":{"mediaType":"application/vnd.cncf.helm.config.v1+json"},"layers":[{"mediaType":"application/vnd.cncf.helm.chart.content.v1.tar+gzip"}],"annotations":{"org.agent-ix.deployable":"service","org.agent-ix.namespace":" ","org.agent-ix.entry":"ignored"}}"#;
const IMAGE: &str = r#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","manifests":[],"annotations":{"org.agent-ix.deployable":"app"}}"#;
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Lookup(Cell<usize>);

impl RegistryCredentialLookup for Lookup {
    fn registry_credential(
        &self,
        org: &GhcrOrganization,
    ) -> Result<RegistryCredential, DiscoveryError> {
        assert_eq!(org.as_str(), "fixture");
        self.0.set(self.0.get() + 1);
        RegistryCredential::try_new("fixture-pat".to_owned())
    }
}

struct Reply {
    target: String,
    authorization: Option<&'static str>,
    status: &'static str,
    headers: String,
    body: String,
}

impl Reply {
    fn github(target: impl Into<String>, body: impl Into<String>) -> Self {
        Self::ok(target, "Bearer fixture-pat", body)
    }

    fn ok(target: impl Into<String>, authorization: &'static str, body: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            authorization: Some(authorization),
            status: "200 OK",
            headers: String::new(),
            body: body.into(),
        }
    }
}

#[test]
#[trace("FR-091-AC-1", "FR-091-AC-2")]
fn native_discovery_pages_metadata_and_uses_only_package_bound_tokens() {
    let api = listener();
    let registry = listener();
    let lookup = Lookup::default();
    let native = native(&lookup, &api, &registry);
    let org = GhcrOrganization::try_new("fixture").unwrap();
    let inventory = "/orgs/fixture/packages?package_type=container&per_page=100&page=";
    let mut first = Reply::github(
        format!("{inventory}1"),
        r#"[{"name":"alpha/server","visibility":"public"},{"name":"single-image"}]"#,
    );
    first.headers = "Link: <https://example.test/forged-destination>; rel=\"next\"\r\n".into();
    let github = [
        first,
        Reply::github(
            format!("{inventory}2"),
            r#"[{"name":"beta/server"},{"name":"x/image"}]"#,
        ),
        versions(
            "alpha%2Fserver",
            &json!([
                package_version(APP, &["v2.0.0_build.7", "latest"]),
                package_version(SERVICE, &["1.9.0"]),
            ]),
        ),
        versions(
            "beta%2Fserver",
            &json!([package_version(SERVICE, &["edge", "newest"])]),
        ),
        versions("x%2Fimage", &json!([package_version(IMAGE, &["3.0.0"])])),
    ];
    let registry_replies = [
        token("alpha%2Fserver", "alpha-token"),
        manifest("alpha/server", "Bearer alpha-token", APP),
        token("beta%2Fserver", "beta-token"),
        manifest("beta/server", "Bearer beta-token", SERVICE),
        token("x%2Fimage", "image-token"),
        manifest("x/image", "Bearer image-token", IMAGE),
    ];

    let charts = thread::scope(|scope| {
        let api_fixture = scope.spawn(|| serve(&api, &github));
        let registry_fixture = scope.spawn(|| serve(&registry, &registry_replies));
        let charts = native.discover(&org);
        api_fixture.join().unwrap();
        registry_fixture.join().unwrap();
        charts.unwrap()
    });
    assert_eq!(lookup.0.get(), 1);
    assert_eq!(charts.len(), 2);
    let mut rows = charts.iter();
    let app = rows.next().unwrap();
    assert_eq!(app.pin.repository.as_str(), "alpha/server");
    assert_eq!(app.pin.version.as_str(), "v2.0.0_build.7");
    assert_eq!(app.pin.digest.as_str(), manifest_digest(APP));
    assert_eq!(app.metadata.role, DeployableRole::App);
    assert_eq!(app.metadata.namespace.as_str(), "auth");
    assert_eq!(app.metadata.tags, ["core", "ix-core"]);
    assert_eq!(app.metadata.entry.as_deref(), Some("primary"));
    assert_eq!(app.metadata.title.as_deref(), Some("Fixture App"));
    assert_eq!(app.metadata.category.as_deref(), Some("infra"));
    assert_eq!(
        app.metadata.source.as_deref(),
        Some("https://example.test/chart")
    );
    let service = rows.next().unwrap();
    assert_eq!(service.pin.repository.as_str(), "beta/server");
    assert_eq!(service.pin.version.as_str(), "edge");
    assert_eq!(service.metadata.role, DeployableRole::Service);
    assert_eq!(service.metadata.namespace.as_str(), "apps");
    assert_eq!(service.metadata.entry, None);
}

#[test]
#[trace("FR-091-AC-2")]
fn native_discovery_rejects_redirects_and_redacts_endpoint_failures() {
    let api = listener();
    let other = listener();
    let lookup = Lookup::default();
    let native = native(&lookup, &api, &other);
    let org = GhcrOrganization::try_new("fixture").unwrap();
    for (status, expected) in [
        ("302 Found", DiscoveryErrorCode::FetchFailed),
        ("401 Unauthorized", DiscoveryErrorCode::Authentication),
    ] {
        let replies = [Reply {
            target: "/orgs/fixture/packages?package_type=container&per_page=100&page=1".into(),
            authorization: Some("Bearer fixture-pat"),
            status,
            headers: format!(
                "Location: https://{}/forbidden\r\n",
                other.local_addr().unwrap()
            ),
            body: "fixture-pat".into(),
        }];
        let error = thread::scope(|scope| {
            let fixture = scope.spawn(|| serve(&api, &replies));
            let result = native.discover(&org);
            fixture.join().unwrap();
            result.unwrap_err()
        });
        assert_eq!(error.code(), expected);
        assert!(!format!("{error:?} {error}").contains("fixture-pat"));
        assert_eq!(
            other.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}

#[test]
#[trace("FR-091-AC-1")]
fn digest_mismatch_refuses_the_entire_snapshot() {
    let error = discover_fixture_manifest(APP, SERVICE).unwrap_err();
    assert_eq!(error.code(), DiscoveryErrorCode::InvalidMetadata);
    assert_eq!(
        error.to_string(),
        "the OCI manifest does not match the selected digest"
    );
}

#[test]
#[trace("FR-091-AC-1")]
fn annotated_helm_config_without_a_chart_layer_is_refused() {
    let missing_chart = APP.replace(
        "application/vnd.cncf.helm.chart.content.v1.tar+gzip",
        "application/vnd.cncf.helm.chart.provenance.v1.prov",
    );
    let error = discover_fixture_manifest(&missing_chart, &missing_chart).unwrap_err();
    assert_eq!(error.code(), DiscoveryErrorCode::InvalidMetadata);
    assert_eq!(
        error.to_string(),
        "annotated Helm manifest has no chart content layer"
    );
}

fn discover_fixture_manifest(published: &str, served: &str) -> Result<Vec<Chart>, DiscoveryError> {
    let api = listener();
    let registry = listener();
    let lookup = Lookup::default();
    let native = native(&lookup, &api, &registry);
    let org = GhcrOrganization::try_new("fixture").unwrap();
    let github = [
        Reply::github(
            "/orgs/fixture/packages?package_type=container&per_page=100&page=1",
            r#"[{"name":"alpha/server"}]"#,
        ),
        versions(
            "alpha%2Fserver",
            &json!([package_version(published, &["1.0.0"])]),
        ),
    ];
    let registry_replies = [
        token("alpha%2Fserver", "alpha-token"),
        Reply::ok(
            format!(
                "/v2/fixture/alpha/server/manifests/{}",
                manifest_digest(published)
            ),
            "Bearer alpha-token",
            served,
        ),
    ];
    thread::scope(|scope| {
        let api_fixture = scope.spawn(|| serve(&api, &github));
        let registry_fixture = scope.spawn(|| serve(&registry, &registry_replies));
        let result = native.discover(&org);
        api_fixture.join().unwrap();
        registry_fixture.join().unwrap();
        result
    })
}

#[test]
#[trace("FR-091-AC-1")]
fn invalid_namespace_and_semver_prerelease_order_are_explicit() {
    use super::{Manifest, chart_metadata, decode};

    let invalid = APP.replace(" auth ", "auth/other");
    let manifest: Manifest = decode(invalid.as_bytes()).unwrap();
    assert_eq!(
        chart_metadata(manifest).unwrap_err().code(),
        DiscoveryErrorCode::InvalidMetadata
    );

    let versions = serde_json::from_value(json!([
        package_version(SERVICE, &["v2.0.0-rc.9"]),
        package_version(APP, &["v2.0.0-rc.11"]),
    ]))
    .unwrap();
    let (tag, hash) = latest_tag(versions).unwrap().unwrap();
    assert_eq!(tag.as_str(), "v2.0.0-rc.11");
    assert_eq!(hash.as_str(), manifest_digest(APP));
}

const PACKAGE: &str = "synthetic chart archive bytes";
const PULL: &str = "Bearer anonymous-pull";

fn public_manifest() -> String {
    json!({
        "schemaVersion": 2,
        "config": {"mediaType": "application/vnd.cncf.helm.config.v1+json"},
        "layers": [{
            "mediaType": "application/vnd.cncf.helm.chart.content.v1.tar+gzip",
            "digest": manifest_digest(PACKAGE),
            "size": PACKAGE.len(),
        }],
        "annotations": {"org.agent-ix.deployable": "service"},
    })
    .to_string()
}

fn anonymous_token() -> Reply {
    Reply {
        authorization: None,
        ..Reply::ok(
            "/token?service=ghcr.io&scope=repository%3Afixture%2Fcharts%2Fdemo%3Apull",
            "",
            json!({ "token": "anonymous-pull" }).to_string(),
        )
    }
}

fn blob(status: &'static str, headers: String, body: &str) -> Reply {
    Reply {
        status,
        headers,
        ..Reply::ok(
            format!("/v2/fixture/charts/demo/blobs/{}", manifest_digest(PACKAGE)),
            PULL,
            body,
        )
    }
}

fn public_pin(manifest: &str) -> crate::ChartPin {
    crate::ChartPin {
        organization: GhcrOrganization::try_new("fixture").unwrap(),
        repository: ChartRepository::try_new("charts/demo").unwrap(),
        version: crate::ChartTag::try_new("1.10.0").unwrap(),
        digest: ix_marketplace::ArtifactDigest::try_new(&manifest_digest(manifest)).unwrap(),
    }
}

fn acquire(replies: &[Reply], blobs: &TcpListener) -> Result<ChartArtifact, DiscoveryError> {
    let api = listener();
    let registry = listener();
    let lookup = Lookup::default();
    let native = with_blobs(&lookup, &api, &registry, blobs);
    let result = thread::scope(|scope| {
        let fixture = scope.spawn(|| serve(&registry, replies));
        let result = native.public_artifact(&public_pin(&public_manifest()));
        fixture.join().unwrap();
        result
    });
    assert_eq!(lookup.0.get(), 0);
    result
}

#[test]
#[trace("FR-107-AC-2", "FR-107-AC-5", "FR-114-AC-1")]
fn explicit_public_chart_is_pinned_and_acquired_without_a_credential_lookup() {
    let api = listener();
    let registry = listener();
    let lookup = Lookup::default();
    let native = native(&lookup, &api, &registry);
    let manifest = public_manifest();
    let mut first = Reply::ok(
        "/v2/fixture/charts/demo/tags/list?n=100",
        PULL,
        json!({ "tags": ["1.9.0", "edge"] }).to_string(),
    );
    first.headers = "Link: </forged>; rel=\"next\"\r\n".into();
    let replies = [
        anonymous_token(),
        first,
        Reply::ok(
            "/v2/fixture/charts/demo/tags/list?n=100&last=edge",
            PULL,
            json!({ "tags": ["1.10.0"] }).to_string(),
        ),
        Reply::ok(
            "/v2/fixture/charts/demo/manifests/1.10.0",
            PULL,
            manifest.as_str(),
        ),
    ];
    let pin = public_pin(&manifest);
    let chart = thread::scope(|scope| {
        let fixture = scope.spawn(|| serve(&registry, &replies));
        let chart = native.public_chart(&pin.organization, &pin.repository);
        fixture.join().unwrap();
        chart.unwrap()
    });
    assert_eq!(lookup.0.get(), 0);
    assert_eq!(chart.pin, pin);
    assert_eq!(chart.metadata.role, DeployableRole::Service);

    let blobs = listener();
    let location = format!(
        "Location: https://{}/signed?key=1\r\n",
        blobs.local_addr().unwrap()
    );
    let replies = [
        anonymous_token(),
        self::manifest("charts/demo", PULL, &manifest),
        blob("307 Temporary Redirect", location, ""),
    ];
    let stored = [Reply {
        authorization: None,
        ..Reply::ok("/signed?key=1", "", PACKAGE)
    }];
    let artifact = thread::scope(|scope| {
        let fixture = scope.spawn(|| serve(&blobs, &stored));
        let artifact = acquire(&replies, &blobs);
        fixture.join().unwrap();
        artifact.unwrap()
    });
    assert_eq!(artifact.manifest(), manifest.as_bytes());
    assert_eq!(artifact.package(), PACKAGE.as_bytes());
}

#[test]
#[trace("FR-107-AC-2", "FR-107-AC-5", "FR-114-AC-1")]
fn private_replaced_and_redirected_packages_are_refused_without_a_credential_lookup() {
    let manifest = public_manifest();
    let elsewhere = listener();
    let blobs = listener();
    let private = [Reply {
        status: "401 Unauthorized",
        ..anonymous_token()
    }];
    assert_eq!(
        acquire(&private, &blobs).unwrap_err().code(),
        DiscoveryErrorCode::Authentication
    );
    let foreign = format!(
        "Location: https://{}/signed\r\n",
        elsewhere.local_addr().unwrap()
    );
    for (reply, expected) in [
        (
            blob("200 OK", String::new(), "replaced chart archive bytes!"),
            DiscoveryErrorCode::InvalidMetadata,
        ),
        (
            blob("307 Temporary Redirect", foreign, ""),
            DiscoveryErrorCode::FetchFailed,
        ),
    ] {
        let replies = [
            anonymous_token(),
            self::manifest("charts/demo", PULL, &manifest),
            reply,
        ];
        assert_eq!(acquire(&replies, &blobs).unwrap_err().code(), expected);
    }
    // The fixed blob origin may not redirect again, even to itself.
    let own = format!("https://{}/signed?key=1", blobs.local_addr().unwrap());
    let replies = [
        anonymous_token(),
        self::manifest("charts/demo", PULL, &manifest),
        blob("307 Temporary Redirect", format!("Location: {own}\r\n"), ""),
    ];
    let again = [Reply {
        authorization: None,
        status: "307 Temporary Redirect",
        headers: format!("Location: {own}\r\n"),
        ..Reply::ok("/signed?key=1", "", "")
    }];
    let refused = thread::scope(|scope| {
        let fixture = scope.spawn(|| serve(&blobs, &again));
        let refused = acquire(&replies, &blobs);
        fixture.join().unwrap();
        refused
    });
    assert_eq!(refused.unwrap_err().code(), DiscoveryErrorCode::FetchFailed);
    for unused in [&elsewhere, &blobs] {
        assert_eq!(
            unused.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}

#[test]
#[trace("FR-107-AC-6")]
fn a_private_pin_uses_the_credential_only_after_the_anonymous_refusal() {
    let content = public_manifest();
    let pin = public_pin(&content);
    let read = |replies: &[Reply]| {
        let api = listener();
        let registry = listener();
        let lookup = Lookup::default();
        let charts = AuthorizedCharts::new(native(&lookup, &api, &registry));
        let result = thread::scope(|scope| {
            let fixture = scope.spawn(|| serve(&registry, replies));
            let result = charts.public_artifact(&pin);
            fixture.join().unwrap();
            result
        });
        (result, lookup.0.get())
    };
    let package = || blob("200 OK", String::new(), PACKAGE);

    let (public, lookups) = read(&[
        anonymous_token(),
        manifest("charts/demo", PULL, &content),
        package(),
    ]);
    assert_eq!(public.unwrap().package(), PACKAGE.as_bytes());
    assert_eq!(lookups, 0);

    let refused = Reply {
        status: "403 Forbidden",
        ..anonymous_token()
    };
    let (private, lookups) = read(&[
        refused,
        token("charts%2Fdemo", "anonymous-pull"),
        manifest("charts/demo", PULL, &content),
        package(),
    ]);
    assert_eq!(private.unwrap().package(), PACKAGE.as_bytes());
    assert_eq!(lookups, 1);

    let broken = Reply {
        status: "500 Internal Server Error",
        ..anonymous_token()
    };
    let (failed, lookups) = read(&[broken]);
    assert_eq!(failed.unwrap_err().code(), DiscoveryErrorCode::FetchFailed);
    assert_eq!(lookups, 0);
}

fn package_version(manifest: &str, tags: &[&str]) -> serde_json::Value {
    json!({ "name": manifest_digest(manifest), "metadata": { "container": { "tags": tags } } })
}

fn manifest_digest(bytes: &str) -> String {
    let mut digest_string = "sha256:".to_owned();
    for byte in digest(&SHA256, bytes.as_bytes()).as_ref() {
        write!(digest_string, "{byte:02x}").unwrap();
    }
    digest_string
}

fn versions(package: &str, body: &serde_json::Value) -> Reply {
    Reply::github(
        format!("/orgs/fixture/packages/container/{package}/versions?per_page=100&page=1"),
        body.to_string(),
    )
}

fn token(path: &str, token: &str) -> Reply {
    Reply::ok(
        format!("/token?service=ghcr.io&scope=repository%3Afixture%2F{path}%3Apull"),
        "Basic eDpmaXh0dXJlLXBhdA==",
        json!({ "token": token }).to_string(),
    )
}

fn manifest(repository: &str, auth: &'static str, body: &str) -> Reply {
    Reply::ok(
        format!(
            "/v2/fixture/{repository}/manifests/{}",
            manifest_digest(body)
        ),
        auth,
        body,
    )
}

fn native<'a>(lookup: &'a Lookup, api: &TcpListener, registry: &TcpListener) -> Ghcr<'a> {
    with_blobs(lookup, api, registry, api)
}

fn with_blobs<'a>(
    lookup: &'a Lookup,
    api: &TcpListener,
    registry: &TcpListener,
    blobs: &TcpListener,
) -> Ghcr<'a> {
    let roots = RootCerts::new_with_certs(&[Certificate::from_der(TLS_CA)]);
    Ghcr::with_endpoints(
        lookup,
        TlsConfig::builder().root_certs(roots).build(),
        &format!("https://{}/", api.local_addr().unwrap()),
        &format!("https://{}/", registry.local_addr().unwrap()),
        &format!("https://{}/", blobs.local_addr().unwrap()),
    )
    .unwrap()
}

fn listener() -> TcpListener {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

#[allow(clippy::panic)]
fn serve(listener: &TcpListener, replies: &[Reply]) {
    let config = Arc::new(
        ServerConfig::builder_with_provider(
            Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
        )
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(TLS_CERT.to_vec())],
            PrivatePkcs8KeyDer::from(TLS_KEY.to_vec()).into(),
        )
        .unwrap(),
    );
    for reply in replies {
        let start = Instant::now();
        let socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock && start.elapsed() < TIMEOUT =>
                {
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("missing request {}: {error}", reply.target),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(TIMEOUT)).unwrap();
        socket.set_write_timeout(Some(TIMEOUT)).unwrap();
        let connection = ServerConnection::new(config.clone()).unwrap();
        let mut stream = StreamOwned::new(connection, socket);
        let mut input = BufReader::new(&mut stream);
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        assert_eq!(line.trim_end(), format!("GET {} HTTP/1.1", reply.target));
        let mut authorization = None;
        loop {
            line.clear();
            let bytes = input.read_line(&mut line).unwrap();
            if bytes == 0 || line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("authorization")
            {
                authorization = Some(value.trim().to_owned());
            }
        }
        assert_eq!(authorization.as_deref(), reply.authorization);
        write!(
            stream,
            "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n{}",
            reply.status,
            reply.body.len(),
            reply.headers,
            reply.body
        )
        .unwrap();
        stream.flush().unwrap();
    }
}
