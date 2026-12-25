// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Login transitions with a scripted service, a controlled clock and injected faults.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use clap::ArgAction;
use ix_module::manifest::{ArgumentKind, ModuleManifest};
use ix_secrets::{
    AgeStores, BackendMode, CredentialAddress, DeleteStatus, Keyring, Presence, SecretValue,
    SecretsError, SecretsErrorCode,
};
use ix_trace_rs::trace;
use jiff::Timestamp;
use serde_json::{Value, json};
use tempfile::TempDir;
use url::Url;
use zeroize::Zeroizing;

use crate::command;
use crate::error::AuthError;
use crate::host::{Endpoint, ServiceHost};
use crate::login::login;
use crate::session::{Cleared, Metadata, Sessions, TokenMetadata, UserConfig, credentials};
use crate::transport::{Clock, Reply, Transport, Unanswered};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const HOST: &str = "one.example";
const OTHER: &str = "two.example";
const ACCESS: &str = "synthetic-access";
const REFRESH: &str = "synthetic-refresh";

/// Answers requests in order and records them.
#[derive(Default)]
struct Script {
    replies: RefCell<VecDeque<(u16, Value)>>,
    requests: RefCell<Vec<(String, Value)>>,
}

impl Script {
    fn new(replies: impl IntoIterator<Item = (u16, Value)>) -> Self {
        Self {
            replies: RefCell::new(replies.into_iter().collect()),
            requests: RefCell::default(),
        }
    }

    /// A service that grants a code and then answers each poll in turn.
    fn granting(grant: Value, polls: impl IntoIterator<Item = (u16, Value)>) -> Self {
        Self::new([(200, document()), (200, grant)].into_iter().chain(polls))
    }

    fn answer(&self, address: &Url, body: &str) -> std::result::Result<Reply, Unanswered> {
        let body = serde_json::from_str(body).unwrap_or_default();
        self.requests
            .borrow_mut()
            .push((address.path().to_owned(), body));
        let (status, body) = self.replies.borrow_mut().pop_front().ok_or(Unanswered)?;
        Ok(Reply {
            status,
            body: Zeroizing::new(body.to_string().into_bytes()),
        })
    }

    fn paths(&self) -> Vec<String> {
        let requests = self.requests.borrow();
        requests.iter().map(|(path, _)| path.clone()).collect()
    }
}

impl Transport for Script {
    fn get(&self, address: &Url) -> std::result::Result<Reply, Unanswered> {
        self.answer(address, "")
    }

    fn post(&self, address: &Url, document: &str) -> std::result::Result<Reply, Unanswered> {
        self.answer(address, document)
    }
}

#[derive(Default)]
struct Ticks {
    elapsed: Cell<Duration>,
    waits: RefCell<Vec<u64>>,
}

impl Clock for Ticks {
    fn elapsed(&self) -> Duration {
        self.elapsed.get()
    }

    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
            .saturating_add(Duration::from_secs(1_000_000) + self.elapsed.get())
            .unwrap_or(Timestamp::MAX)
    }

    fn sleep(&self, duration: Duration) {
        self.elapsed.set(self.elapsed.get() + duration);
        self.waits.borrow_mut().push(duration.as_secs());
    }
}

/// Fails one numbered store or configuration write.
#[derive(Clone, Default)]
struct Faults {
    writes: Rc<Cell<usize>>,
    failing: Rc<Cell<Option<usize>>>,
}

impl Faults {
    fn arm(&self, write: Option<usize>) {
        self.writes.set(0);
        self.failing.set(write);
    }

    fn strikes(&self) -> bool {
        let write = self.writes.get();
        self.writes.set(write + 1);
        self.failing.get() == Some(write)
    }
}

#[derive(Clone, Default)]
struct MemoryKeyring {
    entries: Rc<RefCell<BTreeMap<String, String>>>,
    calls: Rc<Cell<usize>>,
    faults: Faults,
}

impl MemoryKeyring {
    fn key(&self, address: &CredentialAddress) -> std::result::Result<String, SecretsError> {
        self.calls.set(self.calls.get() + 1);
        match address {
            CredentialAddress::Legacy(id) => Ok(id.as_str().to_owned()),
            CredentialAddress::Catalog(_) => Err(SecretsErrorCode::IdInvalid.into()),
        }
    }

    fn write(&self) -> std::result::Result<(), SecretsError> {
        if self.faults.strikes() {
            return Err(SecretsErrorCode::KeyringFailed.into());
        }
        Ok(())
    }
}

impl Keyring for MemoryKeyring {
    fn probe(&self) -> std::result::Result<(), SecretsError> {
        Ok(())
    }

    fn get(
        &self,
        address: &CredentialAddress,
    ) -> std::result::Result<Option<SecretValue>, SecretsError> {
        let key = self.key(address)?;
        Ok(self.entries.borrow().get(&key).map(SecretValue::new))
    }

    fn status(&self, address: &CredentialAddress) -> std::result::Result<Presence, SecretsError> {
        let key = self.key(address)?;
        Ok(if self.entries.borrow().contains_key(&key) {
            Presence::Present
        } else {
            Presence::Absent
        })
    }

    fn set(
        &self,
        address: &CredentialAddress,
        value: &SecretValue,
    ) -> std::result::Result<(), SecretsError> {
        let key = self.key(address)?;
        self.write()?;
        self.entries
            .borrow_mut()
            .insert(key, value.expose_secret().to_owned());
        Ok(())
    }

    fn delete(
        &self,
        address: &CredentialAddress,
    ) -> std::result::Result<DeleteStatus, SecretsError> {
        let key = self.key(address)?;
        self.write()?;
        Ok(match self.entries.borrow_mut().remove(&key) {
            Some(_) => DeleteStatus::Deleted,
            None => DeleteStatus::AlreadyAbsent,
        })
    }
}

/// The real configuration file with injected write failures.
struct FaultyConfig(UserConfig, Faults);

impl FaultyConfig {
    fn write(&self) -> std::result::Result<(), AuthError> {
        if self.1.strikes() {
            return Err(std::io::Error::other("injected").into());
        }
        Ok(())
    }
}

impl Metadata for FaultyConfig {
    fn records(&self) -> std::result::Result<BTreeMap<String, TokenMetadata>, AuthError> {
        self.0.records()
    }

    fn put(&self, slug: &str, record: &TokenMetadata) -> std::result::Result<(), AuthError> {
        self.write()?;
        self.0.put(slug, record)
    }

    fn remove(&self, slug: &str, expected: &TokenMetadata) -> std::result::Result<(), AuthError> {
        self.write()?;
        self.0.remove(slug, expected)
    }
}

struct Site {
    directory: TempDir,
    keyring: MemoryKeyring,
    sessions: Sessions<FaultyConfig, MemoryKeyring>,
}

impl Site {
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let keyring = MemoryKeyring::default();
        let config = FaultyConfig(open(directory.path())?, keyring.faults.clone());
        let sessions = Sessions::new(
            config,
            credentials(
                BackendMode::Keyring,
                keyring.clone(),
                AgeStores::new(directory.path().to_owned(), None),
            ),
        );
        Ok(Self {
            directory,
            keyring,
            sessions,
        })
    }

    fn login(&self, host: &str, script: &Script) -> std::result::Result<Timestamp, AuthError> {
        login(
            &Endpoint::parse(host, false)?,
            &self.sessions,
            script,
            &Ticks::default(),
            |_| Ok(()),
        )
    }

    /// Logs in to `host` with tokens that end in `suffix`.
    fn establish(&self, host: &str, suffix: &str) -> Result<()> {
        self.login(host, &Script::granting(grant(), [approved(suffix)]))?;
        Ok(())
    }

    /// Returns whether a complete record exists, with the stored access and refresh tokens.
    fn session(&self, host: &str) -> Result<(Option<bool>, Vec<String>)> {
        let slug = ServiceHost::recorded(host).slug();
        let records = self.sessions.records()?;
        let entries = self.keyring.entries.borrow();
        let tokens = ["access", "refresh"]
            .iter()
            .filter_map(|kind| entries.get(&format!("core.auth-{kind}-token-{slug}")))
            .cloned()
            .collect();
        let complete = records.get(&slug).map(|record| record.expiry().is_some());
        Ok((complete, tokens))
    }

    fn config(&self) -> std::path::PathBuf {
        self.directory.path().join("user/config.yaml")
    }
}

fn open(directory: &Path) -> std::result::Result<UserConfig, AuthError> {
    UserConfig::open(directory, &|name: &str| {
        (name == "IX_CONFIG_ROOT").then(|| OsString::from("user"))
    })
}

fn document() -> Value {
    json!({
        "schema_version": "1",
        "service": {"name": "fixture", "display_name": "Fixture"},
        "issuer": "https://issuer.example",
        "audience": "fixture",
        "scopes_supported": ["openid", "fixture:read"],
        "device_authorization_endpoint": "https://one.example/device/authorize",
        "device_token_endpoint": "https://one.example/device/token",
        "device_request_endpoint": "https://one.example/device/request",
        "approval_uri": "https://approve.example/device?theme=dark",
        "token_refresh_endpoint": "https://issuer.example/refresh",
        "added_later": true,
    })
}

fn grant() -> Value {
    json!({
        "device_code": "synthetic-device-code", "user_code": "WXYZ-1234",
        "verification_uri": "https://issuer.example/device", "expires_in": 60, "interval": 5,
    })
}

fn approved(suffix: &str) -> (u16, Value) {
    let body = json!({
        "access_token": format!("{ACCESS}{suffix}"), "refresh_token": format!("{REFRESH}{suffix}"),
        "token_type": "Bearer", "expires_in": 3600,
    });
    (200, body)
}

fn failed(status: u16, error: &str) -> (u16, Value) {
    (
        status,
        json!({"error": error, "error_description": "service text"}),
    )
}

fn code<T>(result: std::result::Result<T, AuthError>) -> Option<&'static str> {
    result.err().map(|error| error.code())
}

/// The scripted document names only [`HOST`], so another host needs its own endpoints.
fn on_host(mut script: Value, host: &str) -> Value {
    for name in ["device_authorization_endpoint", "device_token_endpoint"] {
        if let Some(Value::String(address)) = script.get_mut(name) {
            *address = address.replace(HOST, host);
        }
    }
    script
}

#[trace("FR-171-AC-1")]
#[test]
fn a_login_sends_the_contract_requests_and_stores_the_session() -> Result<()> {
    let site = Site::new()?;
    let script = Script::granting(
        grant(),
        [
            failed(428, "authorization_pending"),
            (428, Value::Null),
            approved(""),
        ],
    );
    let mut page = None;
    let expiry = login(
        &Endpoint::parse(HOST, false)?,
        &site.sessions,
        &script,
        &Ticks::default(),
        |approval| {
            page = Some((approval.code.clone(), approval.page.to_string()));
            Ok(())
        },
    )?;
    assert_eq!(expiry.as_second(), 1_000_000 + 15 + 3600);
    assert_eq!(
        page,
        Some((
            "WXYZ-1234".to_owned(),
            "https://approve.example/device?theme=dark&user_code=WXYZ-1234".to_owned()
        ))
    );
    let poll = json!({
        "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
        "device_code": "synthetic-device-code", "client_id": "ix-cli",
    });
    let expected = [
        ("/.well-known/agentix-service.json", Value::Null),
        (
            "/device/authorize",
            json!({"client_id": "ix-cli", "audience": "fixture", "scope": "openid fixture:read"}),
        ),
        ("/device/token", poll.clone()),
        ("/device/token", poll.clone()),
        ("/device/token", poll),
    ]
    .map(|(path, body)| (path.to_owned(), body));
    assert_eq!(*script.requests.borrow(), expected);
    assert_eq!(
        site.session(HOST)?,
        (Some(true), vec![ACCESS.to_owned(), REFRESH.to_owned()])
    );
    let stored = fs::read_to_string(site.config())?;
    assert!(stored.contains("openid fixture:read"), "{stored}");
    for secret in [ACCESS, REFRESH, "synthetic-device-code"] {
        assert!(!stored.contains(secret), "{stored}");
    }
    Ok(())
}

#[trace("FR-171-AC-2", "FR-171-AC-7", "FR-172-AC-3")]
#[test]
fn a_failed_login_keeps_the_previous_session() -> Result<()> {
    let site = Site::new()?;
    site.establish(HOST, "")?;
    let before = (site.session(HOST)?, fs::read(site.config())?);
    for (expected, script) in [
        ("discovery_failed", Script::new([])),
        ("discovery_failed", Script::new([(302, json!({}))])),
        (
            "authorize_failed",
            Script::new([(200, document()), failed(400, "invalid_client")]),
        ),
        (
            "authorize_failed",
            Script::new([(200, document()), (200, json!({"user_code": "A"}))]),
        ),
        (
            "access_denied",
            Script::granting(grant(), [failed(403, "access_denied")]),
        ),
        (
            "expired_token",
            Script::granting(grant(), [failed(400, "expired_token")]),
        ),
        (
            "token_failed",
            Script::granting(grant(), [failed(500, "server_error")]),
        ),
        (
            "token_failed",
            Script::granting(grant(), [(200, json!({"access_token": ""}))]),
        ),
        ("token_failed", Script::granting(grant(), [])),
    ] {
        let result = site.login(HOST, &script);
        if let Err(error) = &result {
            assert!(!error.to_string().contains("service text"), "{error}");
        }
        assert_eq!(code(result), Some(expected));
        assert_eq!((site.session(HOST)?, fs::read(site.config())?), before);
    }
    Ok(())
}

#[trace("FR-171-AC-4")]
#[test]
fn unusable_service_documents_stop_before_authorization() -> Result<()> {
    let site = Site::new()?;
    let mut cases = [
        "schema_version",
        "issuer",
        "audience",
        "scopes_supported",
        "device_authorization_endpoint",
        "device_token_endpoint",
        "device_request_endpoint",
        "approval_uri",
        "token_refresh_endpoint",
    ]
    .map(|name| (name, Value::Null))
    .to_vec();
    cases.extend([
        ("service", json!({})),
        ("audience", json!(" ")),
        ("audience", json!("two\nlines")),
        (
            "device_authorization_endpoint",
            json!("https://two.example/device/authorize"),
        ),
        (
            "device_token_endpoint",
            json!("https://one.example:8443/device/token"),
        ),
        (
            "device_token_endpoint",
            json!("http://one.example/device/token"),
        ),
        (
            "device_token_endpoint",
            json!("https://user@one.example/device/token"),
        ),
        ("device_token_endpoint", json!("/device/token")),
        ("approval_uri", json!("http://approve.example/device")),
        ("approval_uri", json!("file:///device")),
        ("approval_uri", json!("javascript:alert(1)")),
    ]);
    for (name, value) in cases {
        let mut document = document();
        let fields = document.as_object_mut().ok_or("document")?;
        if value.is_null() {
            fields.remove(name);
        } else {
            fields.insert(name.to_owned(), value.clone());
        }
        let script = Script::new([(200, document)]);
        assert_eq!(
            code(site.login(HOST, &script)),
            Some("discovery_invalid"),
            "{name} {value}"
        );
        assert_eq!(script.paths(), ["/.well-known/agentix-service.json"]);
    }
    Ok(())
}

#[trace("FR-171-AC-5")]
#[test]
fn polls_wait_the_interval_and_stop_with_the_code_lifetime() -> Result<()> {
    let pending = || failed(428, "authorization_pending");
    let slow = || failed(429, "slow_down");
    let granted = |interval: Option<u64>, lifetime: Option<u64>| {
        json!({
            "device_code": "synthetic-device-code", "user_code": "A",
            "interval": interval, "expires_in": lifetime,
        })
    };
    for (grant, polls, waits, result) in [
        (
            granted(Some(2), Some(60)),
            vec![pending(), slow(), slow(), approved("")],
            vec![2, 2, 7, 12],
            None,
        ),
        (granted(None, Some(60)), vec![approved("")], vec![5], None),
        (
            granted(Some(0), Some(60)),
            vec![approved("")],
            vec![1],
            None,
        ),
        (
            granted(Some(5), Some(12)),
            vec![pending(), pending(), approved("")],
            vec![5, 5, 2],
            Some("expired_token"),
        ),
        (
            granted(Some(u64::MAX), None),
            vec![approved("")],
            vec![3600],
            Some("expired_token"),
        ),
        (
            granted(Some(4000), Some(u64::MAX)),
            vec![approved("")],
            vec![3600],
            Some("expired_token"),
        ),
    ] {
        let site = Site::new()?;
        let script = Script::granting(grant.clone(), polls);
        let clock = Ticks::default();
        let outcome = login(
            &Endpoint::parse(HOST, false)?,
            &site.sessions,
            &script,
            &clock,
            |_| Ok(()),
        );
        assert_eq!(code(outcome), result, "{grant}");
        assert_eq!(*clock.waits.borrow(), waits, "{grant}");
        let expired = usize::from(result.is_some());
        assert_eq!(script.paths().len(), 2 + waits.len() - expired, "{grant}");
    }
    Ok(())
}

#[trace("FR-172-AC-3")]
#[test]
fn an_interrupted_write_never_leaves_a_mismatched_complete_session() -> Result<()> {
    let refreshless = (200, json!({"access_token": "new", "expires_in": 60}));
    for (reply, tokens) in [
        (
            approved("-new"),
            vec![format!("{ACCESS}-new"), format!("{REFRESH}-new")],
        ),
        (refreshless, vec!["new".to_owned()]),
    ] {
        for write in 0..4 {
            let site = Site::new()?;
            site.establish(HOST, "")?;
            let previous = site.session(HOST)?;
            let script = || Script::granting(grant(), [reply.clone()]);

            site.keyring.faults.arm(Some(write));
            assert!(site.login(HOST, &script()).is_err(), "write {write}");
            let interrupted = site.session(HOST)?;
            if write == 0 {
                assert_eq!(interrupted, previous);
            } else {
                assert_eq!(interrupted.0, Some(false), "write {write}");
            }

            site.keyring.faults.arm(None);
            site.login(HOST, &script())?;
            assert_eq!(site.keyring.faults.writes.get(), 4);
            assert_eq!(site.session(HOST)?, (Some(true), tokens.clone()));
        }
    }
    Ok(())
}

#[trace("FR-172-AC-1", "FR-172-AC-4")]
#[test]
fn clearing_one_host_isolates_the_other_and_recovers_from_each_failure() -> Result<()> {
    let other = Script::new([(200, on_host(document(), OTHER)), (200, grant())]);
    other.replies.borrow_mut().push_back(approved("-2"));
    let host = ServiceHost::recorded(HOST);
    let site = Site::new()?;
    site.login(OTHER, &other)?;
    let untouched = site.session(OTHER)?;
    for write in 0..4 {
        site.establish(HOST, "")?;
        site.keyring.faults.arm(Some(write));
        assert!(site.sessions.clear_host(&host).is_err(), "write {write}");
        assert_eq!(site.session(HOST)?.0, Some(write == 0), "write {write}");
        assert_eq!(site.session(OTHER)?, untouched);

        site.keyring.faults.arm(None);
        assert_eq!(site.sessions.clear_host(&host)?, Cleared::Removed);
        assert_eq!(site.session(HOST)?, (None, vec![]));
        assert_eq!(site.session(OTHER)?, untouched);
    }
    Ok(())
}

#[trace("FR-172-AC-4")]
#[test]
fn clearing_every_host_continues_after_a_failed_deletion() -> Result<()> {
    let site = Site::new()?;
    let other = Script::new([
        (200, on_host(document(), OTHER)),
        (200, grant()),
        approved("-2"),
    ]);
    site.login(OTHER, &other)?;
    site.establish(HOST, "")?;
    let results = |site: &Site| -> Result<Vec<_>> {
        Ok(site
            .sessions
            .clear_all()?
            .into_iter()
            .map(|(host, result)| (host, result.ok()))
            .collect())
    };
    // The first host's record is marked before its access token is deleted.
    site.keyring.faults.arm(Some(1));
    assert_eq!(
        results(&site)?,
        [
            (HOST.to_owned(), None),
            (OTHER.to_owned(), Some(Cleared::Removed))
        ]
    );
    assert_eq!(site.session(HOST)?.0, Some(false));
    assert_eq!(site.session(OTHER)?, (None, vec![]));
    site.keyring.faults.arm(None);
    assert_eq!(results(&site)?, [(HOST.to_owned(), Some(Cleared::Removed))]);
    assert_eq!(results(&site)?, Vec::new());
    Ok(())
}

#[trace("FR-172-AC-4", "FR-172-AC-5", "FR-172-AC-9")]
#[test]
fn clearing_covers_absent_sessions_orphaned_and_missing_tokens() -> Result<()> {
    let host = ServiceHost::recorded(HOST);
    let site = Site::new()?;
    assert_eq!(site.sessions.clear_host(&host)?, Cleared::Absent);
    assert!(!site.config().exists());

    site.establish(HOST, "")?;
    let slug = host.slug();
    let config = open(site.directory.path())?;
    let stored = config.records()?;
    let record = stored.get(&slug).ok_or("the session has a record")?;
    let conflict = config.remove(&slug, &TokenMetadata::incomplete(Some(HOST.to_owned())));
    assert_eq!(
        conflict.err().map(|error| error.code()),
        Some("config_conflict")
    );
    assert_eq!(config.records()?, stored);
    config.remove(&slug, record)?;
    assert_eq!(site.session(HOST)?.1.len(), 2);
    assert_eq!(site.sessions.clear_host(&host)?, Cleared::Removed);
    assert_eq!(site.session(HOST)?, (None, vec![]));

    site.establish(HOST, "")?;
    site.keyring.entries.borrow_mut().clear();
    assert_eq!(site.sessions.clear_host(&host)?, Cleared::TokensMissing);
    assert_eq!(site.session(HOST)?, (None, vec![]));
    Ok(())
}

#[trace("FR-172-AC-7")]
#[test]
fn a_record_of_another_host_survives_a_colliding_key() -> Result<()> {
    let site = Site::new()?;
    let host = ServiceHost::recorded(HOST);
    let config = open(site.directory.path())?;
    let foreign =
        serde_json::from_value(json!({"expiresAt": 1, "host": "https://three.example/x"}))?;
    config.put(&host.slug(), &foreign)?;
    let before = fs::read(site.config())?;
    let script = Script::default();
    assert_eq!(code(site.login(HOST, &script)), Some("host_conflict"));
    assert_eq!(script.paths(), [""; 0]);
    assert_eq!(site.sessions.clear_host(&host)?, Cleared::Absent);
    assert_eq!(site.keyring.calls.get(), 0);
    assert_eq!(fs::read(site.config())?, before);

    let typed = serde_json::from_value(json!({"expiresAt": 1, "host": "HTTPS://One.Example/x"}))?;
    config.put(&host.slug(), &typed)?;
    site.establish(HOST, "")
}

#[trace("FR-172-AC-6", "FR-172-AC-8")]
#[test]
fn only_a_valid_user_configuration_supplies_sessions() -> Result<()> {
    let site = Site::new()?;
    let project = site.directory.path().join(".ix");
    fs::create_dir(&project)?;
    fs::write(
        project.join("config.yaml"),
        "secretsBackend: invalid\nauth:\n  hosts:\n    planted:\n      expiresAt: 1\n",
    )?;
    let config = open(site.directory.path())?;
    assert!(config.records()?.is_empty());
    let environment = |name: &str| (name == "IX_SECRETS_BACKEND").then(|| "invalid".into());
    assert!(config.credentials(&|_: &str| None).is_ok());
    assert_eq!(
        code(config.credentials(&environment)),
        Some("config_invalid")
    );

    site.establish(HOST, "")?;
    for invalid in ["unknown: 1\n", "auth: [\n", ""] {
        fs::write(site.config(), invalid)?;
        let script = Script::default();
        assert_eq!(code(site.sessions.records()), Some("config_invalid"));
        assert_eq!(code(site.login(HOST, &script)), Some("config_invalid"));
        assert_eq!(script.paths(), [""; 0]);
        let host = ServiceHost::recorded(HOST);
        assert_eq!(
            code(site.sessions.clear_host(&host)),
            Some("config_invalid")
        );
        assert_eq!(fs::read_to_string(site.config())?, invalid);
    }
    Ok(())
}

#[trace("FR-172-AC-2")]
#[test]
fn expiry_marks_a_session_at_its_exact_end() {
    let second = |second| Timestamp::from_second(second).unwrap_or_default();
    for (expiry, now, shown) in [
        (Some(second(60)), 59, "expires 1970-01-01T00:01:00Z"),
        (Some(second(60)), 60, "expired 1970-01-01T00:01:00Z"),
        (None, 0, "incomplete, not authenticated"),
    ] {
        assert_eq!(command::describe(expiry, second(now)), shown);
    }
}

#[trace("FR-170-AC-2")]
#[test]
fn entrypoints_accept_exactly_the_declared_arguments() -> Result<()> {
    let manifest = ModuleManifest::parse(include_str!("../module/ix-module.toml"))?;
    assert_eq!(manifest.version.to_string(), env!("CARGO_PKG_VERSION"));
    let commands = [
        ("login", command::login_arguments()),
        ("logout", command::host_option()),
        ("whoami", command::host_option()),
    ];
    assert_eq!(manifest.commands.len(), commands.len());
    for (declared, (root, accepted)) in manifest.commands.iter().zip(commands) {
        assert_eq!(declared.root, root);
        let route = declared.routes.first().ok_or("no route")?;
        let declared: Vec<_> = route
            .arguments
            .iter()
            .map(|argument| (argument.name.as_str(), argument.kind, argument.required))
            .collect();
        let accepted: Vec<_> = accepted
            .get_arguments()
            .map(|argument| {
                let kind = match argument.get_action() {
                    _ if argument.is_positional() => ArgumentKind::Positional,
                    ArgAction::SetTrue => ArgumentKind::Flag,
                    _ => ArgumentKind::Option,
                };
                (argument.get_id().as_str(), kind, argument.is_required_set())
            })
            .collect();
        assert_eq!(declared, accepted, "{root}");
    }
    Ok(())
}
