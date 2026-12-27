// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

#![allow(clippy::expect_used)]

use std::cell::Cell;
use std::ffi::OsString;
use std::fs::Permissions;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ix_cli_kit::Outcome;
use ix_marketplace::{
    CatalogCache, CatalogFetcher, CatalogSourceId, GitRevision, HttpsEndpoint, LocalCatalogPath,
    Marketplace, ModuleOrigin, NativeFetcher, PublisherId, SearchMode, SearchRequest,
};
use ix_secrets::{
    AgeStores, BackendMode, CredentialAddress, DeleteStatus, Presence, SecretValue, Session,
    SystemKeyring,
};
use ix_trace_rs::trace;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

use super::*;
use crate::Terminal;
use crate::dispatch::BaseDistribution;
use crate::module_tests::package;
use crate::telemetry::Telemetry;

#[path = "../../tests/support/credential_pty.rs"]
mod credential_pty;

const INDEX: &[u8] = include_bytes!("../../../ix-marketplace/tests/fixtures/alpha.json");
const ELEMENT_INDEX: &[u8] = br#"{"schema_version":1,"publisher":"alpha","entries":[{
    "name":"kit","version":"1.0.0","contributions":["element"],"release":{
    "artifacts":[{"platform":"linux/x86_64",
    "digest":"sha256:0000000000000000000000000000000000000000000000000000000000000000",
    "location":"kit.tar"}],"dependencies":[],
    "contributions":[{"key":{"kind":"element","name":"worker"},"members":[]}]}}]}"#;
const TLS_CA: &[u8] = include_bytes!("../../../ix-marketplace/tests/fixtures/loopback-ca.der");
const TLS_CERT: &[u8] =
    include_bytes!("../../../ix-marketplace/tests/fixtures/loopback-server.der");
const TLS_KEY: &[u8] =
    include_bytes!("../../../ix-marketplace/tests/fixtures/loopback-test-key.der");
const LIMIT: Duration = Duration::from_secs(5);
const TOKEN: &str = "Bearer synthetic-catalog-fixture";
const DRIVER: &str = "IX_CATALOG_TEST_ROUTE";
const DRIVER_NAME: &str = "secrets::catalog::tests::assembled_catalog_fixture_driver";
const REFERENCE: &str = "fixture/token";
const MODULE: &str = "agent-ix/private-tools";

struct Fixture {
    _temp: tempfile::TempDir,
    roots: ConfigRoots,
    listener: TcpListener,
}

impl Fixture {
    fn new() -> io::Result<Self> {
        let temp = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()?;
        let root = temp.path().canonicalize()?;
        let roots = ConfigRoots::resolve(&root, Some(root.as_os_str()), true, &no_env)
            .expect("explicit bounded root");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            _temp: temp,
            roots,
            listener,
        })
    }

    fn endpoint(&self, route: &str) -> HttpsEndpoint {
        HttpsEndpoint::try_new(&format!(
            "https://{}{route}",
            self.listener.local_addr().expect("fixture address")
        ))
        .expect("fixture endpoint")
    }

    fn assert_no_request(&self) {
        assert_eq!(
            self.listener.accept().expect_err("no request").kind(),
            io::ErrorKind::WouldBlock
        );
    }

    fn exchange<T>(
        &self,
        response: &str,
        body: &[u8],
        fetch: impl FnOnce() -> T,
    ) -> io::Result<(T, String)> {
        thread::scope(|scope| {
            let server = scope.spawn(|| serve(&self.listener, response, body));
            Ok((fetch(), server.join().expect("fixture server")?))
        })
    }
}

fn no_env(_: &str) -> Option<OsString> {
    None
}

fn private(
    id: &str,
    publisher: &str,
    endpoint: HttpsEndpoint,
    reference: CatalogCredentialRef,
) -> CatalogSource {
    CatalogSource::new(
        CatalogSourceId::try_new(id).expect("synthetic source ID"),
        PublisherId::try_new(publisher).expect("synthetic publisher"),
        SourceLocation::Private {
            endpoint,
            credential: Some(reference),
        },
    )
}

#[test]
#[trace("FR-083-AC-5")]
fn denied_registrations_leave_the_host_session_uninitialized() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let reference = CatalogCredentialRef::try_new("fixture/token").expect("fixture reference");
    let other_reference =
        CatalogCredentialRef::try_new("fixture/other").expect("different reference");
    let endpoint = fixture.endpoint("/index");
    let source = private("fixture", "alpha", endpoint.clone(), reference.clone());
    let lookup = CatalogCredentials::new(&fixture.roots);
    let refused = |candidate: &CatalogSource, reference: &CatalogCredentialRef| {
        let error = lookup
            .authorization(candidate, reference)
            .err()
            .expect("registration refusal");
        assert_eq!(error.code(), CatalogErrorCode::CredentialUnavailable);
        assert!(!error.to_string().contains(endpoint.as_str()));
        assert!(
            lookup.session.get().is_none(),
            "refusal precedes session initialization"
        );
    };
    refused(&source, &reference);
    registry(fixture.roots.user())
        .add(source.clone())
        .expect("register fixture");
    refused(&source, &other_reference);
    for candidate in [
        private("other", "alpha", endpoint.clone(), reference.clone()),
        private("fixture", "other", endpoint.clone(), reference.clone()),
        private(
            "fixture",
            "alpha",
            fixture.endpoint("/other"),
            reference.clone(),
        ),
        private("fixture", "alpha", endpoint.clone(), other_reference),
    ] {
        refused(&candidate, &reference);
    }
    let other_root = Fixture::new()?;
    let other_lookup = CatalogCredentials::new(&other_root.roots);
    assert!(other_lookup.authorization(&source, &reference).is_err());
    assert!(other_lookup.session.get().is_none());
    fixture.assert_no_request();
    Ok(())
}

/// Counts every credential operation and reports a locked keyring to each read.
#[derive(Clone, Copy)]
struct LockedKeyring<'a>(&'a Cell<u32>);

impl LockedKeyring<'_> {
    fn count(self) {
        self.0.set(self.0.get() + 1);
    }
}

impl Keyring for LockedKeyring<'_> {
    fn probe(&self) -> Result<(), SecretsError> {
        self.count();
        Ok(())
    }

    fn get(&self, _: &CredentialAddress) -> Result<Option<SecretValue>, SecretsError> {
        self.count();
        Err(SecretsErrorCode::KeyringLocked.into())
    }

    fn status(&self, _: &CredentialAddress) -> Result<Presence, SecretsError> {
        self.count();
        Err(SecretsErrorCode::KeyringFailed.into())
    }

    fn set(&self, _: &CredentialAddress, _: &SecretValue) -> Result<(), SecretsError> {
        self.count();
        Err(SecretsErrorCode::KeyringFailed.into())
    }

    fn delete(&self, _: &CredentialAddress) -> Result<DeleteStatus, SecretsError> {
        self.count();
        Err(SecretsErrorCode::KeyringFailed.into())
    }
}

fn locked_credentials<'a>(
    fixture: &'a Fixture,
    operations: &'a Cell<u32>,
) -> CatalogCredentials<'a, LockedKeyring<'a>> {
    let root = fixture.roots.user().to_owned();
    let keyring = LockedKeyring(operations);
    let lookup = CatalogCredentials::with_keyring(&fixture.roots, keyring);
    let session = Session::new(
        BackendMode::Keyring,
        keyring,
        AgeStores::new(root.clone(), None),
        no_env as fn(&str) -> Option<OsString>,
    );
    assert!(lookup.session.set(Ok((root, session))).is_ok());
    lookup
}

fn refusal_reason(result: Result<impl Sized, CatalogError>) -> String {
    let error = result.err().expect("credential refusal");
    assert_eq!(error.code(), CatalogErrorCode::CredentialUnavailable);
    error.context().get("reason").cloned().expect("reason")
}

#[test]
#[trace("FR-083-AC-2")]
fn locked_catalog_backend_refuses_before_network_or_retry() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let source = private(
        "fixture",
        "alpha",
        fixture.endpoint("/index"),
        CatalogCredentialRef::try_new(REFERENCE).expect("fixture reference"),
    );
    registry(fixture.roots.user())
        .add(source.clone())
        .expect("register fixture");
    let operations = Cell::new(0);
    let lookup = locked_credentials(&fixture, &operations);
    let native = NativeFetcher::with_root_certificate(TLS_CA).with_credentials(&lookup);
    let error = native
        .fetch(&source)
        .expect_err("locked credential refuses before network");
    assert!(
        !error
            .to_string()
            .contains(&fixture.listener.local_addr()?.to_string())
    );
    assert_eq!(refusal_reason(Err::<(), _>(error)), "secret_keyring_locked");
    assert_eq!(operations.get(), 2, "one probe and one read");
    fixture.assert_no_request();
    Ok(())
}

#[test]
#[trace("FR-083-AC-5")]
fn unmatched_registrations_perform_no_credential_operation() -> io::Result<()> {
    const DENIED: &str = "secret_catalog_binding_denied";
    let fixture = Fixture::new()?;
    let reference = CatalogCredentialRef::try_new(REFERENCE).expect("fixture reference");
    let other = CatalogCredentialRef::try_new("fixture/other").expect("different reference");
    let endpoint = fixture.endpoint("/index");
    let source = private("fixture", "alpha", endpoint.clone(), reference.clone());
    let operations = Cell::new(0);
    let lookup = locked_credentials(&fixture, &operations);
    let native = NativeFetcher::with_root_certificate(TLS_CA).with_credentials(&lookup);

    assert_eq!(refusal_reason(native.fetch(&source)), DENIED);
    assert_eq!(operations.get(), 0, "no registration");

    let registrations = registry(fixture.roots.user());
    registrations.add(source.clone()).expect("register fixture");
    assert_eq!(
        refusal_reason(native.fetch(&source)),
        "secret_keyring_locked"
    );
    let authorized = operations.get();
    assert_ne!(authorized, 0, "an exact registration reaches the keyring");

    assert_eq!(
        refusal_reason(lookup.authorization(&source, &other)),
        DENIED
    );
    // Each replacement leaves the source from the authorized lookup stale.
    for changed in [
        private("fixture", "other", endpoint.clone(), reference.clone()),
        private(
            "fixture",
            "alpha",
            fixture.endpoint("/other"),
            reference.clone(),
        ),
        private("fixture", "alpha", endpoint.clone(), other),
        CatalogSource::new(
            source.id().clone(),
            source.publisher().clone(),
            SourceLocation::Https { endpoint },
        ),
    ] {
        registrations
            .remove(source.id())
            .expect("remove registration");
        registrations.add(changed).expect("replace registration");
        assert_eq!(refusal_reason(native.fetch(&source)), DENIED);
    }
    registrations.remove(source.id()).expect("unregister");
    assert_eq!(refusal_reason(native.fetch(&source)), DENIED);
    assert_eq!(operations.get(), authorized);
    fixture.assert_no_request();
    Ok(())
}

#[test]
#[trace("FR-083-AC-1")]
fn assembled_masked_provisioning_authorizes_only_the_registered_request() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.roots.user();
    let reference = CatalogCredentialRef::try_new(REFERENCE).expect("fixture reference");
    let endpoint = fixture.endpoint("/index");
    let source = private("fixture", "alpha", endpoint.clone(), reference.clone());
    let registrations = registry(root);
    registrations.add(source.clone()).expect("register fixture");

    let input = format!("{TOKEN}\r");
    let mut set = assembled_command(root, "set", source.id())?;
    let provisioned = credential_pty::prompt(&mut set, Some(input.as_bytes()), TOKEN)?;
    assert!(provisioned.status.success(), "{}", provisioned.terminal);
    assert!(String::from_utf8_lossy(&provisioned.stdout).contains("Stored credential."));

    let (result, request) = fixture.exchange("200 OK\r\n", INDEX, || {
        assembled_command(root, "refresh", source.id())?.output()
    })?;
    let result = result?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stderr, b"");
    assert_authentication(&request);
    fixture.assert_no_request();

    let other_root = Fixture::new()?;
    registry(other_root.roots.user())
        .add(source.clone())
        .expect("same registration in another user root");
    verify_assembled_refusal(
        &fixture,
        other_root.roots.user(),
        source.id(),
        Outcome::Refused,
    )?;

    for changed in [
        private("other", "alpha", endpoint.clone(), reference.clone()),
        private("fixture", "other", endpoint.clone(), reference.clone()),
        private(
            "fixture",
            "alpha",
            fixture.endpoint("/other"),
            reference.clone(),
        ),
        private(
            "fixture",
            "alpha",
            endpoint,
            CatalogCredentialRef::try_new("fixture/other").expect("changed reference"),
        ),
    ] {
        registrations
            .remove(source.id())
            .expect("remove original registration");
        registrations
            .add(changed.clone())
            .expect("register changed tuple");
        verify_assembled_refusal(&fixture, root, changed.id(), Outcome::Refused)?;
        registrations
            .remove(changed.id())
            .expect("remove changed registration");
        registrations
            .add(source.clone())
            .expect("restore original registration");
    }

    registrations
        .remove(source.id())
        .expect("unregister source");
    verify_assembled_refusal(&fixture, root, source.id(), Outcome::Invalid)
}

#[test]
#[trace("FR-116-AC-3", "FR-083-AC-1", "FR-115-AC-2")]
fn an_assembled_install_reads_a_private_catalog_with_its_stored_authorization() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.roots.user();
    let release = tempfile::tempdir()?;
    let program = release.path().join("program");
    std::fs::write(&program, "#!/bin/sh\n")?;
    let manifest = format!(
        r#"
        manifest_version = 1
        id = "{MODULE}"
        version = "1.0.0"
        [compatibility]
        host = "*"
        [[commands]]
        root = "private-tools"
        [[commands.routes]]
        path = []
        help = "Run"
        executable = {{ entrypoint = "bin/demo", mode = "passthrough" }}
        "#
    );
    let published = package::publish(release.path(), &program, &manifest, &[])
        .map_err(|error| io::Error::other(error.to_string()))?;
    let index = std::fs::read(release.path().join("ix-index.json"))?;
    let package = std::fs::read(&published.file)?;
    let reference = CatalogCredentialRef::try_new(REFERENCE).expect("fixture reference");
    let source = private("fixture", "agent-ix", fixture.endpoint("/index"), reference);
    registry(root)
        .add(source.clone())
        .expect("register fixture");

    // Without a stored authorization the install sends no request.
    let refused = assembled_command(root, "install", source.id())?.output()?;
    assert!(!refused.status.success(), "{refused:?}");
    fixture.assert_no_request();

    let input = format!("{TOKEN}\r");
    let mut set = assembled_command(root, "set", source.id())?;
    let provisioned = credential_pty::prompt(&mut set, Some(input.as_bytes()), TOKEN)?;
    assert!(provisioned.status.success(), "{}", provisioned.terminal);

    let mut install = assembled_command(root, "install", source.id())?;
    let (installed, requests) = thread::scope(|scope| {
        let server = scope.spawn(|| {
            // The install reads the current index again before it opens the package.
            [&index, &index, &package]
                .map(|body| serve(&fixture.listener, "200 OK\r\n", body))
                .into_iter()
                .collect::<io::Result<Vec<_>>>()
        });
        let installed =
            credential_pty::answer(&mut install, "Install and trust", Some(b"y"), TOKEN);
        (installed, server.join().expect("fixture server"))
    });
    let installed = installed?;
    assert!(installed.status.success(), "{}", installed.terminal);
    for (request, path) in requests?
        .iter()
        .zip(["/index", "/index", "/private-tools-1.0.0.tar"])
    {
        assert_authenticated_read(request, path);
    }
    fixture.assert_no_request();
    Ok(())
}

#[test]
#[trace("FR-145-AC-6", "FR-083-AC-1", "FR-083-AC-2")]
fn an_assembled_element_listing_reads_a_private_catalog_with_its_stored_authorization()
-> io::Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.roots.user();
    let reference = CatalogCredentialRef::try_new(REFERENCE).expect("fixture reference");
    let source = private("fixture", "alpha", fixture.endpoint("/index"), reference);
    registry(root)
        .add(source.clone())
        .expect("register fixture");
    // A fresh record keeps the root tap off the network.
    let taps = fixture.roots.cache().join("elements");
    std::fs::create_dir_all(&taps)?;
    let cached_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();
    std::fs::write(
        taps.join("github_com_agent-ix.json"),
        format!(r#"{{"cachedAt":{cached_at},"elements":[]}}"#),
    )?;

    let refused = assembled_command(root, "elements", source.id())?.output()?;
    assert_eq!(
        refused.status.code(),
        Some(i32::from(Outcome::Partial.code()))
    );
    let diagnostic = String::from_utf8_lossy(&refused.stderr);
    assert!(
        diagnostic.contains("catalog_credential_unavailable"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains(&fixture.listener.local_addr()?.to_string()));
    fixture.assert_no_request();

    let input = format!("{TOKEN}\r");
    let mut set = assembled_command(root, "set", source.id())?;
    let provisioned = credential_pty::prompt(&mut set, Some(input.as_bytes()), TOKEN)?;
    assert!(provisioned.status.success(), "{}", provisioned.terminal);

    let (listed, request) = fixture.exchange("200 OK\r\n", ELEMENT_INDEX, || {
        assembled_command(root, "elements", source.id())?.output()
    })?;
    assert_authentication(&request);
    let cached = assembled_command(root, "elements", source.id())?.output()?;
    for listed in [listed?, cached] {
        let report = String::from_utf8_lossy(&listed.stdout);
        assert!(listed.status.success(), "{listed:?}");
        assert!(report.contains("alpha/kit:worker"), "{report}");
        assert!(!report.contains(TOKEN));
    }
    fixture.assert_no_request();
    Ok(())
}

fn verify_assembled_refusal(
    fixture: &Fixture,
    root: &Path,
    id: &CatalogSourceId,
    outcome: Outcome,
) -> io::Result<()> {
    let output = assembled_command(root, "refresh", id)?.output()?;
    assert_eq!(output.status.code(), Some(i32::from(outcome.code())));
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(!diagnostic.contains(TOKEN));
    assert!(!diagnostic.contains(&fixture.listener.local_addr()?.to_string()));
    fixture.assert_no_request();
    Ok(())
}

fn assembled_command(root: &Path, action: &str, id: &CatalogSourceId) -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .env_clear()
        .env(DRIVER, action)
        .env("IX_CONFIG_ROOT", root)
        .env("IX_OFFICIAL_CATALOG", "off")
        .env("IX_SECRETS_BACKEND", "age-file")
        .env("IX_AGE_STORE", "isolated")
        .env("IX_CATALOG_TEST_SOURCE", id.as_str())
        .env("TERM", "xterm-256color")
        .env("NO_COLOR", "1")
        .args([
            "--ignored",
            "--exact",
            DRIVER_NAME,
            "--nocapture",
            "--test-threads=1",
        ])
        .stdin(Stdio::null());
    Ok(command)
}

#[test]
#[ignore = "Subprocess entrypoint for the assembled native catalog fixture"]
fn assembled_catalog_fixture_driver() {
    let action = std::env::var(DRIVER).expect("fixture action");
    let source = std::env::var("IX_CATALOG_TEST_SOURCE").expect("fixture source");
    let words: &[&str] = match action.as_str() {
        "set" => &["ix", "secrets", "set", REFERENCE],
        "refresh-human" => &["ix", "marketplace", "refresh", "--source", &source],
        "install" => &["ix", "install", MODULE],
        "install-diagnostic" => &["ix", "install", MODULE, "--diagnostics-format=json"],
        "elements" => &["ix", "elements", "list", "--diagnostics-format=json"],
        "refresh" => &[
            "ix",
            "marketplace",
            "refresh",
            "--source",
            &source,
            "--json",
            "--diagnostics-format=json",
        ],
        _ => std::process::exit(255),
    };
    let args: Vec<_> = words.iter().map(OsString::from).collect();
    let stdout = io::stdout();
    let stderr = io::stderr();
    let terminal = Terminal::process(&stdout, &stderr);
    let base = BaseDistribution::with_catalog_fixture(&args, || {
        NativeFetcher::with_root_certificate(TLS_CA)
    });
    let exit = crate::execute_with_telemetry(
        &args,
        &base,
        &mut stdout.lock(),
        &mut stderr.lock(),
        &terminal,
        // The parent reads the record, so a loaded host must not end the delivery early.
        &Telemetry::process_within(Duration::from_secs(60)),
    );
    let outcome = [
        Outcome::Ok,
        Outcome::Partial,
        Outcome::Invalid,
        Outcome::Refused,
        Outcome::Internal,
    ]
    .into_iter()
    .find(|outcome| exit == (*outcome).into());
    std::process::exit(outcome.map_or(255, |value| i32::from(value.code())));
}

struct CountingLookup(Cell<u32>);

impl CatalogCredentialLookup for CountingLookup {
    fn authorization(
        &self,
        _: &CatalogSource,
        _: &CatalogCredentialRef,
    ) -> Result<CatalogAuthorization, CatalogError> {
        self.0.set(self.0.get() + 1);
        Err(denied())
    }
}

#[test]
#[trace("FR-083-AC-3", "FR-090-AC-2")]
fn assembled_authenticated_refusal_redacts_and_preserves_the_source_snapshot() -> io::Result<()> {
    const RESPONSE: &[u8] = b"synthetic-http-refusal-body";
    let fixture = Fixture::new()?;
    let endpoint = fixture.endpoint("/synthetic-private-locator");
    let reference = CatalogCredentialRef::try_new(REFERENCE).expect("fixture reference");
    let source = private(
        "private-fixture",
        "alpha",
        endpoint.clone(),
        reference.clone(),
    );
    registry(fixture.roots.user())
        .add(source.clone())
        .expect("register source");
    let (declaration, root) =
        management_declaration(&fixture.roots, &reference).expect("admit source");
    let session = Session::new(
        BackendMode::AgeFile,
        SystemKeyring,
        AgeStores::new(root.clone(), Some("isolated".into())),
        no_env as fn(&str) -> Option<OsString>,
    );
    session
        .set(&declaration, &SecretValue::new(TOKEN.to_owned()), &|| false)
        .expect("store synthetic authorization");
    let snapshot = fixture
        .roots
        .cache()
        .join("marketplace/private-fixture.json");
    let telemetry_root = root.join("telemetry-xdg");
    let record = telemetry_root.join("ix/telemetry/operation.json");
    for (mode, warm) in [("refresh", false), ("refresh-human", true)] {
        if warm {
            let mut seed = assembled_command(&root, "refresh", source.id())?;
            let (output, request) = fixture.exchange("200 OK\r\n", INDEX, || seed.output())?;
            assert!(output?.status.success());
            assert_authenticated_read(&request, "/synthetic-private-locator");
        }
        let previous = warm.then(|| std::fs::read(&snapshot)).transpose()?;
        let mut command = assembled_command(&root, mode, source.id())?;
        command
            .env("IX_TELEMETRY", "true")
            .env("XDG_CONFIG_HOME", &telemetry_root);
        let (output, request) =
            fixture.exchange("403 Forbidden\r\n", RESPONSE, || command.output())?;
        let output = output?;
        assert_eq!(
            output.status.code(),
            Some(i32::from(Outcome::Refused.code())),
            "{output:?}"
        );
        assert_authenticated_read(&request, "/synthetic-private-locator");
        fixture.assert_no_request();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if mode == "refresh" {
            assert!(stderr.contains("catalog_fetch_failed"), "{stderr}");
        } else {
            assert!(stderr.contains("non-success status"), "{stderr}");
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let raw_event = std::fs::read_to_string(&record)?;
        let event: serde_json::Value = serde_json::from_str(&raw_event)?;
        assert_eq!(
            event.get("operation").and_then(serde_json::Value::as_str),
            Some("marketplace_refresh")
        );
        assert_eq!(
            event.get("outcome").and_then(serde_json::Value::as_str),
            Some("refused")
        );
        assert!(!raw_event.contains(source.id().as_str()));
        for sentinel in [
            TOKEN,
            endpoint.as_str(),
            "/synthetic-private-locator",
            "alpha",
            str::from_utf8(RESPONSE).expect("fixture body"),
        ] {
            assert!(!stdout.contains(sentinel));
            assert!(!stderr.contains(sentinel));
            assert!(!raw_event.contains(sentinel));
        }
        if let Some(previous) = previous {
            assert_eq!(std::fs::read(&snapshot)?, previous);
        } else {
            assert!(!snapshot.exists());
        }
        std::fs::remove_file(&record)?;
    }
    Ok(())
}

#[test]
#[trace("FR-083-AC-3")]
fn sources_without_a_credential_reference_make_no_lookup() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let lookup = CountingLookup(Cell::new(0));
    let native = NativeFetcher::with_root_certificate(TLS_CA).with_credentials(&lookup);
    let source = |location| {
        CatalogSource::new(
            CatalogSourceId::try_new("fixture").expect("synthetic source ID"),
            PublisherId::try_new("alpha").expect("synthetic publisher"),
            location,
        )
    };
    let endpoint = fixture.endpoint("/index");
    for location in [
        SourceLocation::Official {
            endpoint: endpoint.clone(),
        },
        SourceLocation::Https { endpoint },
    ] {
        let (bytes, request) =
            fixture.exchange("200 OK\r\n", INDEX, || native.fetch(&source(location)))?;
        assert_eq!(bytes.expect("public index"), INDEX);
        assert!(!request.to_ascii_lowercase().contains("authorization:"));
    }

    let file = fixture.roots.user().join("index.json");
    std::fs::write(&file, INDEX)?;
    let local = SourceLocation::Local {
        path: LocalCatalogPath::try_new(&file).expect("absolute fixture path"),
    };
    assert_eq!(native.fetch(&source(local)).expect("local index"), INDEX);

    // Dropping the listener leaves an address that refuses the Git transport.
    let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?;
    let git = SourceLocation::Git {
        repository: HttpsEndpoint::try_new(&format!("https://{closed}/repository"))
            .expect("fixture repository"),
        revision: GitRevision::try_new(&"0".repeat(40)).expect("fixture revision"),
    };
    assert_eq!(
        native
            .fetch(&source(git))
            .expect_err("closed Git endpoint")
            .code(),
        CatalogErrorCode::FetchFailed
    );
    assert_eq!(lookup.0.get(), 0);

    let reference = CatalogCredentialRef::try_new(REFERENCE).expect("fixture reference");
    let private = private("fixture", "alpha", fixture.endpoint("/index"), reference);
    assert!(native.fetch(&private).is_err());
    assert_eq!(lookup.0.get(), 1, "the counter observes a private fetch");
    fixture.assert_no_request();
    Ok(())
}

#[test]
#[trace("FR-083-AC-3")]
fn stored_authorization_stays_on_the_registered_tls_request() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let reference = CatalogCredentialRef::try_new("fixture/token").expect("fixture reference");
    let endpoint = fixture.endpoint("/index");
    let source = private("fixture", "alpha", endpoint.clone(), reference.clone());
    let registrations = registry(fixture.roots.user());
    registrations.add(source.clone()).expect("register fixture");
    let (declaration, root) =
        management_declaration(&fixture.roots, &reference).expect("admit management");
    let session = Session::new(
        BackendMode::AgeFile,
        SystemKeyring,
        AgeStores::new(root.clone(), Some("isolated".into())),
        no_env as fn(&str) -> Option<OsString>,
    );
    session
        .set(&declaration, &SecretValue::new(TOKEN.to_owned()), &|| false)
        .expect("store synthetic authorization");
    let lookup = CatalogCredentials::new(&fixture.roots);
    assert!(lookup.session.set(Ok((root, session))).is_ok());
    let native = NativeFetcher::with_root_certificate(TLS_CA).with_credentials(&lookup);
    let cache_dir = fixture.roots.cache().join("marketplace");
    let cache = CatalogCache::new(&cache_dir);
    let live =
        Marketplace::try_new([source.clone()], cache.clone(), native).expect("private marketplace");
    let (result, request) = fixture.exchange("200 OK\r\n", INDEX, || {
        live.search(SearchRequest {
            query: None,
            source: Some(source.id()),
            mode: SearchMode::Refresh,
            now: 1,
        })
    })?;
    let report = result.expect("approved private read");
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(
        report.rows.first().map(|row| row.publisher.as_str()),
        Some("alpha")
    );
    assert_authentication(&request);
    let snapshot = std::fs::read_to_string(cache_dir.join("fixture.json"))?;
    assert!(!snapshot.contains(TOKEN));
    assert!(!snapshot.contains(endpoint.as_str()));
    assert!(snapshot.contains(reference.as_str()));
    verify_offline_cache(&fixture, &source, cache)?;

    let location = fixture.endpoint("/other");
    let redirect = format!("302 Found\r\nLocation: {}\r\n", location.as_str());
    let native = NativeFetcher::with_root_certificate(TLS_CA).with_credentials(&lookup);
    for response in [redirect.as_str(), "403 Forbidden\r\n"] {
        let (result, request) =
            fixture.exchange(response, TOKEN.as_bytes(), || native.fetch(&source))?;
        let error = result.expect_err("no redirect or retry");
        assert_eq!(error.code(), CatalogErrorCode::FetchFailed);
        let diagnostic = format!("{error} {error:?}");
        assert!(!diagnostic.contains(TOKEN));
        assert!(!diagnostic.contains(&fixture.listener.local_addr()?.to_string()));
        assert_authentication(&request);
        fixture.assert_no_request();
    }

    registrations
        .remove(source.id())
        .expect("unregister fixture");
    assert_eq!(
        native
            .fetch(&source)
            .expect_err("unregistered credential")
            .code(),
        CatalogErrorCode::CredentialUnavailable
    );
    fixture.assert_no_request();
    Ok(())
}

fn verify_offline_cache(
    fixture: &Fixture,
    source: &CatalogSource,
    cache: CatalogCache,
) -> io::Result<()> {
    let lookup = CountingLookup(Cell::new(0));
    let changed = match source.location() {
        SourceLocation::Private {
            credential: Some(credential),
            ..
        } => private(
            source.id().as_str(),
            source.publisher().as_str(),
            fixture.endpoint("/changed"),
            credential.clone(),
        ),
        _ => return Err(io::Error::other("expected private fixture registration")),
    };
    let request = SearchRequest {
        query: None,
        source: Some(source.id()),
        mode: SearchMode::Offline,
        now: 2,
    };
    let offline = Marketplace::try_new(
        [source.clone()],
        cache.clone(),
        NativeFetcher::new().with_credentials(&lookup),
    )
    .expect("cached source");
    let report = offline.search(request).expect("offline read");
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(
        report.rows.first().map(|row| row.publisher.as_str()),
        Some("alpha")
    );
    let mismatch = Marketplace::try_new(
        [changed],
        cache,
        NativeFetcher::new().with_credentials(&lookup),
    )
    .expect("changed source");
    let report = mismatch.search(request).expect("offline miss report");
    assert_eq!(
        report.failures.first().map(|failure| failure.error.code()),
        Some(CatalogErrorCode::OfflineCacheMiss)
    );
    assert_eq!(lookup.0.get(), 0);
    fixture.assert_no_request();
    Ok(())
}

fn assert_authentication(request: &str) {
    assert_authenticated_read(request, "/index");
}

fn assert_authenticated_read(request: &str, path: &str) {
    assert!(request.starts_with(&format!("GET {path} HTTP/1.1\r\n")));
    let headers = request.lines().filter_map(|line| line.split_once(':'));
    let authorization: Vec<_> = headers
        .filter(|(key, _)| key.eq_ignore_ascii_case("authorization"))
        .collect();
    assert_eq!(authorization.len(), 1);
    assert_eq!(
        authorization.first().map(|(_, value)| value.trim()),
        Some(TOKEN)
    );
}

fn serve(listener: &TcpListener, response: &str, body: &[u8]) -> io::Result<String> {
    let deadline = Instant::now() + LIMIT;
    let socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                thread::park_timeout(Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    };
    socket.set_read_timeout(Some(LIMIT))?;
    socket.set_write_timeout(Some(LIMIT))?;
    let config = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(io::Error::other)?
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from(TLS_CERT)],
        PrivatePkcs8KeyDer::from(TLS_KEY).into(),
    )
    .map_err(io::Error::other)?;
    let connection = ServerConnection::new(Arc::new(config)).map_err(io::Error::other)?;
    let mut tls = StreamOwned::new(connection, socket);
    let mut request = Vec::with_capacity(1024);
    while !request.ends_with(b"\r\n\r\n") {
        if request.len() == 24 * 1024 {
            return Err(io::Error::other("fixture request exceeds bound"));
        }
        let mut next = [0];
        tls.read_exact(&mut next)?;
        request.extend(next);
    }
    write!(
        tls,
        "HTTP/1.1 {response}Connection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )?;
    tls.write_all(body)?;
    tls.flush()?;
    String::from_utf8(request).map_err(io::Error::other)
}

/// Returns one fixed index for every source.
struct FixedIndex(&'static [u8]);

impl CatalogFetcher for FixedIndex {
    fn fetch(&self, _: &CatalogSource) -> Result<Vec<u8>, CatalogError> {
        Ok(self.0.to_vec())
    }
}

#[test]
#[trace("FR-202-AC-6")]
fn the_host_takes_assignments_only_from_the_private_agent_ix_index() -> io::Result<()> {
    const ASSIGNED: &[u8] = br#"{"schema_version":1,"publisher":"agent-ix",
        "entries":[{"name":"meter","version":"1.0.0","contributions":["command"]}],
        "assignments":[{"root":"meter","module":"agent-ix/meter","environment":["METER_HOME"]}]}"#;
    let fixture = Fixture::new()?;
    let read = |location: &str| {
        let source = CatalogSource::new(
            CatalogSourceId::try_new("operator").expect("synthetic source ID"),
            PublisherId::try_new("agent-ix").expect("publisher"),
            SourceLocation::Private {
                endpoint: HttpsEndpoint::try_new(location).expect("endpoint"),
                credential: None,
            },
        );
        let cache = catalog_cache(&fixture.roots).expect("cache");
        let report = Marketplace::try_new([source.clone()], cache.clone(), FixedIndex(ASSIGNED))
            .expect("marketplace")
            .search(SearchRequest {
                query: None,
                source: Some(source.id()),
                mode: SearchMode::Refresh,
                now: 1,
            })
            .expect("search");
        (report, cache.assignments(&[source]).expect("assignments"))
    };

    let (report, assignments) =
        read("https://raw.githubusercontent.com/agent-ix/private-catalog/HEAD/ix-index.json");
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    let parties: Vec<_> = report.rows.iter().map(|row| row.party).collect();
    assert_eq!(parties, [ModuleOrigin::FirstParty]);
    let roots: Vec<_> = assignments
        .iter()
        .map(|(_, item)| item.root.as_str())
        .collect();
    assert_eq!(roots, ["meter"]);

    let (report, assignments) =
        read("https://raw.githubusercontent.com/agent-ix/private-catalog/HEAD/other/ix-index.json");
    assert!(report.rows.is_empty());
    let codes: Vec<_> = report
        .failures
        .iter()
        .map(|failure| failure.error.code())
        .collect();
    assert_eq!(codes, [CatalogErrorCode::IndexInvalid]);
    assert!(assignments.is_empty());
    Ok(())
}
