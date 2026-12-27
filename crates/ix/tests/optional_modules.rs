// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The packaged login and flow modules in the built host (FR-170 through FR-173).
//!
//! `cargo test -p ix` builds the module executables as examples. Credentials stay in a
//! disposable age store, so these tests need Linux and never reach an operating-system
//! keyring.
#![cfg(target_os = "linux")]
#![allow(clippy::panic, clippy::unwrap_used)]

#[path = "support/approval.rs"]
mod approval;
#[path = "support/login_service.rs"]
mod login_service;
#[path = "support/package.rs"]
mod package;

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::{self, Permissions};
use std::io::Write as _;
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ix_config::{CORE, ConfigRoots, ConfigStore, Namespace};
use ix_marketplace::CatalogSources;
use ix_marketplace::lifecycle::ReceiptId;
use ix_secrets::{
    AgeStores, BackendMode, CredentialSource, Declaration, DeleteStatus, LegacyId, Session,
    SystemKeyring,
};
use ix_trace_rs::trace;
use serde_json::{Map, Value, json};
use tempfile::TempDir;

use approval::{answer, watch};
use login_service::{Behavior, LoginService};

const IX: &str = env!("CARGO_BIN_EXE_ix");
const AUTH: &str = "agent-ix/auth";
const FLOW: &str = "agent-ix/flow";
const ROOTS: [(&str, &str); 4] = [
    ("login", AUTH),
    ("logout", AUTH),
    ("whoami", AUTH),
    ("flow", FLOW),
];
const SETTINGS: [Namespace; 1] = [CORE];

/// A private state root, a working directory and a local catalog.
struct Site {
    /// Beside the examples, so that a module directory can link them.
    build: TempDir,
    /// On tmpfs, which the age store supports. The temporary directory can be on another filesystem.
    root: TempDir,
}

impl Site {
    fn new() -> Self {
        let site = Self {
            build: tempfile::tempdir_in(Path::new(IX).parent().unwrap()).unwrap(),
            root: tempfile::Builder::new()
                .permissions(Permissions::from_mode(0o700))
                .tempdir_in("/dev/shm")
                .unwrap(),
        };
        for name in ["state", "work", "home", "bin"] {
            fs::create_dir(site.path(name)).unwrap();
            fs::set_permissions(site.path(name), Permissions::from_mode(0o700)).unwrap();
        }
        fs::create_dir(site.build.path().join("catalog")).unwrap();
        site
    }

    /// A site with both modules validated, packaged and installed from their directories.
    ///
    /// Only the distribution source or a linked directory may claim the reserved roots.
    fn installed() -> Self {
        let site = Self::new();
        let auth = site.module(
            "ix-auth",
            &["ix-auth-login", "ix-auth-logout", "ix-auth-whoami"],
        );
        let flow = site.flow();
        for module in [&auth, &flow] {
            let module = module.to_str().unwrap();
            for action in ["validate", "test"] {
                success(&site.run(&["module", action, module]));
            }
            let catalog = site.catalog();
            let package = ["module", "package", module, "--output-dir"];
            success(&site.run(&[&package[..], &[catalog.to_str().unwrap()]].concat()));
        }
        for module in [auth, flow] {
            success(&answer(
                site.command(&["link", module.to_str().unwrap()]),
                "y",
            ));
        }
        site
    }

    /// Assembles a module directory from a crate's manifest and its built executables.
    fn module(&self, package: &str, executables: &[&str]) -> PathBuf {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .with_file_name(package)
            .join("module");
        let module = self.build.path().join(package);
        fs::create_dir_all(module.join("bin")).unwrap();
        for file in ["ix-module.toml", "ix-module-test.toml"] {
            fs::copy(source.join(file), module.join(file)).unwrap();
        }
        for name in executables {
            strip(
                &example(&format!("packaged-{name}")),
                &module.join("bin").join(name),
            );
        }
        module
    }

    /// Assembles a flow module that contains a fixture in place of the `ix-flow` program.
    fn flow(&self) -> PathBuf {
        let module = self.build.path().join("flow");
        fs::create_dir_all(module.join("bin")).unwrap();
        strip(&example("module-fixture"), &module.join("bin/ix-flow"));
        let manifest = recorder(FLOW, &["flow"]).replace("bin/demo", "bin/ix-flow");
        fs::write(module.join("ix-module.toml"), manifest).unwrap();
        fs::write(
            module.join("ix-module-test.toml"),
            r#"
            [[cases]]
            name = "the program starts"
            command = ["flow"]
            arguments = ["exit", "0"]
            expect = { exit = 0 }
            "#,
        )
        .unwrap();
        module
    }

    /// Registers a catalog of modules that record their environment.
    fn register_catalog_with(&self, modules: &[(&str, &str)]) {
        for (id, root) in modules {
            let manifest = recorder(id, &[root]);
            package::publish(&self.catalog(), &example("module-fixture"), &manifest, &[]).unwrap();
        }
        self.register_catalog();
    }

    fn register_catalog(&self) {
        let catalog = self.catalog().canonicalize().unwrap();
        CatalogSources::new(self.path("state/marketplace"))
            .add(package::source(&catalog).unwrap())
            .unwrap();
    }

    fn catalog(&self) -> PathBuf {
        self.build.path().join("catalog")
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Path of a program in the only `PATH` directory.
    fn program(&self, name: &str) -> PathBuf {
        self.path("bin").join(name)
    }

    fn command<S: AsRef<OsStr>>(&self, args: &[S]) -> Command {
        let mut command = Command::new(IX);
        command
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("NO_COLOR", "1")
            .env("IX_SECRETS_BACKEND", "age-file")
            .env("IX_AGE_STORE", "isolated")
            .env("IX_OFFICIAL_CATALOG", "off")
            .current_dir(self.path("work"))
            .stdin(Stdio::null())
            .arg("--config-root")
            .arg(self.path("state"))
            .args(args);
        command
    }

    fn run<S: AsRef<OsStr>>(&self, args: &[S]) -> Output {
        self.command(args).output().unwrap()
    }

    fn login(&self, service: &LoginService) -> Command {
        self.command(&["login", &format!("http://{}", service.host()), "--insecure"])
    }

    fn receipts(&self) -> Vec<(String, ReceiptId)> {
        let output = self.run(&["modules", "--json"]);
        success(&output);
        let listed: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
        listed
            .iter()
            .map(|row| {
                let module = row.pointer("/artifact/module").and_then(Value::as_str);
                let receipt = row.get("receipt").unwrap().clone();
                (
                    module.unwrap().to_owned(),
                    serde_json::from_value(receipt).unwrap(),
                )
            })
            .collect()
    }

    /// The names of the variables that the fixture program at `root` receives.
    fn received(&self, root: &str, set: &[&str]) -> BTreeSet<String> {
        let record = self.path(root);
        let mut command = self.command(&[root, "record", record.to_str().unwrap()]);
        for name in set {
            command.env(name, "synthetic");
        }
        success(&command.output().unwrap());
        let bytes = fs::read(record).unwrap();
        text(bytes.strip_prefix(b"\n").unwrap())
            .split_terminator('\0')
            .map(str::to_owned)
            .collect()
    }

    /// Returns the session records by host key.
    fn records(&self) -> Map<String, Value> {
        let state = self.path("state");
        let none = |_: &str| None;
        let roots = ConfigRoots::resolve(&state, Some(state.as_os_str()), true, &none).unwrap();
        let snapshot = ConfigStore::new(roots, &SETTINGS)
            .unwrap()
            .snapshot("core", &none, &[])
            .unwrap();
        let hosts = snapshot.get("auth.hosts").and_then(Value::as_object);
        hosts.unwrap().clone()
    }

    /// Returns the recorded hosts, their records and where each access token is stored.
    fn sessions(&self) -> Vec<(String, Value, CredentialSource)> {
        let credentials = self.credentials();
        self.records()
            .iter()
            .map(|(slug, record)| {
                let declaration = token("access", slug);
                let host = record.get("host").and_then(Value::as_str).unwrap();
                (
                    host.to_owned(),
                    record.clone(),
                    credentials.which(&declaration).unwrap(),
                )
            })
            .collect()
    }

    /// Opens the store that the commands use.
    fn credentials(&self) -> Session<SystemKeyring, fn(&str) -> Option<OsString>> {
        let state = self.path("state").canonicalize().unwrap();
        let stores = AgeStores::new(state, Some("isolated".into()));
        Session::new(BackendMode::AgeFile, SystemKeyring, stores, |_| None)
    }

    /// Runs `action` while every read of the credential store fails.
    fn with_unreadable_credentials(&self, action: impl FnOnce()) {
        let store = self.path("state/rust-state/age");
        fs::set_permissions(&store, Permissions::from_mode(0o777)).unwrap();
        action();
        fs::set_permissions(&store, Permissions::from_mode(0o700)).unwrap();
    }

    fn config(&self) -> PathBuf {
        self.path("state/config.yaml")
    }
}

/// A manifest whose fixture program records its environment at each root.
fn recorder(id: &str, roots: &[&str]) -> String {
    let mut manifest = format!(
        r#"
        manifest_version = 1
        id = "{id}"
        version = "1.0.0"
        [compatibility]
        host = "*"
        "#
    );
    for root in roots {
        write!(
            manifest,
            r#"
            [[commands]]
            root = "{root}"
            [[commands.routes]]
            path = []
            help = "Record the environment"
            executable = {{ entrypoint = "bin/demo", mode = "passthrough" }}
            "#
        )
        .unwrap();
    }
    manifest
}

/// Copies an executable without its debug information, which alone exceeds the package limit.
fn strip(source: &Path, destination: &Path) {
    let stripped = Command::new("strip")
        .arg("-o")
        .arg(destination)
        .arg(source)
        .status();
    assert!(stripped.unwrap().success());
}

fn token(kind: &str, slug: &str) -> Declaration {
    let id = LegacyId::try_new(&format!("core.auth-{kind}-token-{slug}")).unwrap();
    Declaration::legacy(id, None).unwrap()
}

/// A second registration cannot withdraw an installed copy, even with identical bytes.
fn foreign_withdrawal(site: &Site, mut catalog: Value, mut decision: Value) {
    let directory = site.build.path().join("other-source");
    fs::create_dir(&directory).unwrap();
    *decision.get_mut("status").unwrap() = json!("blocked");
    catalog
        .as_object_mut()
        .unwrap()
        .insert("withdrawals".into(), json!([decision]));
    let index = directory.join("ix-index.json");
    fs::write(&index, catalog.to_string()).unwrap();
    success(&site.run(&[
        "marketplace",
        "add",
        "alternate",
        "--kind",
        "local",
        "--location",
        index.to_str().unwrap(),
        "--publisher",
        "agent-ix",
    ]));
    success(&site.run(&["marketplace", "refresh", "--source", "alternate"]));
    let unchanged = site.run(&["probe", "exit", "7"]);
    assert_eq!(unchanged.status.code(), Some(7), "{unchanged:?}");
    assert!(unchanged.stderr.is_empty(), "{unchanged:?}");
    success(&site.run(&["marketplace", "remove", "alternate"]));
}

#[test]
#[cfg_attr(
    not(feature = "catalog-writer"),
    ignore = "needs an approved catalog writer to install from a catalog and record its withdrawals"
)]
#[trace(
    "FR-203-AC-1",
    "FR-203-AC-2",
    "FR-203-AC-3",
    "FR-203-AC-4",
    "FR-203-AC-5",
    "FR-203-AC-6",
    "FR-203-AC-8",
    "FR-060-AC-10"
)]
fn withdrawal_changes_command_admission_without_replacing_the_installed_binary() {
    let site = Site::new();
    let manifest = recorder("agent-ix/probe", &["probe"]);
    let package =
        package::publish(&site.catalog(), &example("module-fixture"), &manifest, &[]).unwrap();
    site.register_catalog();
    success(&answer(site.command(&["install", "agent-ix/probe"]), "y"));
    let index = site.catalog().join("ix-index.json");
    let catalog: Value = serde_json::from_slice(&fs::read(&index).unwrap()).unwrap();
    let refresh = |decisions| refresh_probe(&site, &catalog, decisions);
    let decision = |status: &str, revision: u64| {
        json!({
            "module":"agent-ix/probe", "version":"1.0.0", "digests":[package.digest],
            "status":status, "revision":revision, "reason":"Incorrect totals", "replacement":"1.1.0"
        })
    };
    foreign_withdrawal(&site, catalog.clone(), decision("blocked", 1));
    assert_eq!(
        refresh(json!([decision("advisory", 1)])),
        Vec::<Value>::new()
    );
    let advisory = site.run(&["probe", "exit", "7"]);
    assert_eq!(advisory.status.code(), Some(7), "{advisory:?}");
    assert_eq!(advisory.stdout, Vec::<u8>::new());
    let notice = text(&advisory.stderr);
    assert!(
        notice.contains("Incorrect totals") && notice.contains("1.1.0"),
        "{notice}"
    );

    let marker = site.path("work/started");
    let run = || site.run(&["probe", "record", marker.to_str().unwrap()]);
    let unsafe_fix = json!({
        "module":"agent-ix/probe", "version":"1.1.0", "digests":[format!("sha256:{}", "a".repeat(64))],
        "status":"blocked", "revision":1, "reason":"Incorrect totals"
    });
    assert_eq!(
        refresh(json!([decision("blocked", 2), unsafe_fix])),
        Vec::<Value>::new()
    );
    assert_eq!(refresh(json!([])), Vec::<Value>::new());
    let cached = site.run(&["search", "probe", "--offline", "--json"]);
    success(&cached);
    assert_eq!(
        serde_json::from_slice::<Value>(&cached.stdout).unwrap(),
        json!([])
    );
    let blocked = run();
    assert_eq!(
        blocked.status.code(),
        Some(i32::from(ix_cli_kit::Outcome::Refused.code())),
        "{blocked:?}"
    );
    assert!(!marker.exists(), "the blocked program ran");
    assert_eq!(blocked.stdout, Vec::<u8>::new());
    let denial = text(&blocked.stderr)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        denial.contains("Incorrect totals") && denial.contains("No fixed version is available"),
        "{denial}"
    );
    assert!(!denial.contains("1.1.0"), "{denial}");

    assert_eq!(refresh(json!([decision("lifted", 3)])).len(), 1);
    let restored = run();
    success(&restored);
    assert!(marker.is_file());
    assert!(!text(&restored.stderr).contains("Incorrect totals"));

    let receipts = site.receipts();
    let (_, receipt) = receipts.first().unwrap();
    success(&answer(
        site.command(&["uninstall", &receipt.to_string()]),
        "y",
    ));
    assert_eq!(site.receipts(), []);
    success(&answer(site.command(&["install", "agent-ix/probe"]), "y"));
    assert_eq!(
        refresh(json!([decision("blocked", 4)])),
        Vec::<Value>::new()
    );
    success(&site.run(&["marketplace", "remove", "fixture"]));
    fs::remove_file(&marker).unwrap();
    fs::remove_file(index).unwrap();
    let offline = run();
    assert_eq!(
        offline.status.code(),
        Some(i32::from(ix_cli_kit::Outcome::Refused.code())),
        "{offline:?}"
    );
    assert!(
        text(&offline.stderr).contains("Incorrect totals"),
        "{offline:?}"
    );
    assert!(!marker.exists(), "a removed source cleared the block");
}

fn refresh_probe(site: &Site, catalog: &Value, decisions: Value) -> Vec<Value> {
    let mut document = catalog.clone();
    document
        .as_object_mut()
        .unwrap()
        .insert("withdrawals".into(), decisions);
    fs::write(site.catalog().join("ix-index.json"), document.to_string()).unwrap();
    let output = site.run(&["search", "probe", "--refresh", "--json"]);
    success(&output);
    serde_json::from_slice(&output.stdout).unwrap()
}

fn example(name: &str) -> PathBuf {
    let example = Path::new(IX).with_file_name("examples").join(name);
    assert!(
        example.exists(),
        "run `cargo test -p ix` without a test name to build {}",
        example.display()
    );
    example
}

fn success(output: &Output) {
    assert!(output.status.success(), "{output:?}");
}

fn text(bytes: &[u8]) -> &str {
    str::from_utf8(bytes).unwrap()
}

/// Requires a baseline failure that reports `code` and writes no result.
fn failure(output: &Output, code: &str) {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(output.stdout, b"", "{output:?}");
    let expected = format!("error: {code}: ");
    assert!(text(&output.stderr).contains(&expected), "{output:?}");
}

/// Install a module from a catalog, with approval in a build that asks for it.
///
/// The default build refuses every catalog install before it asks.
fn catalog_install(site: &Site, id: &str) -> Output {
    let command = site.command(&["install", id]);
    if cfg!(feature = "catalog-writer") {
        answer(command, "y")
    } else {
        watch(command)
    }
}

/// Requires the refusal of a catalog module that claims a reserved root.
///
/// The default build refuses every catalog install before it reads the manifest.
fn refused_catalog_install(output: &Output) {
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let reason = if cfg!(feature = "catalog-writer") {
        "manifest does not admit this artifact"
    } else {
        "cannot be preserved by rust-v0.1.0"
    };
    assert!(text(&output.stderr).contains(reason), "{output:?}");
}

fn unavailable(site: &Site, root: &str, module: &str) {
    let output = site.run(&["--diagnostics-format=json", root, "service.example"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(output.stdout, b"");
    let record: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(record.get("kind"), Some(&json!("provider_unavailable")));
    let remedy = format!("ix install {module}");
    assert_eq!(record.get("remedy"), Some(&json!(remedy)));
}

fn listed_roots(site: &Site) -> Vec<&'static str> {
    let help = site.run(&["--help"]);
    success(&help);
    let help = text(&help.stdout);
    ROOTS
        .into_iter()
        .map(|(root, _)| root)
        .filter(|root| {
            help.lines()
                .any(|line| line.split_whitespace().any(|word| word == *root))
        })
        .collect()
}

#[test]
#[trace("FR-170-AC-1", "FR-056-AC-3", "FR-056-AC-4")]
fn the_base_distribution_offers_no_optional_command() {
    let site = Site::new();
    for (root, module) in ROOTS {
        unavailable(&site, root, module);
    }
    assert_eq!(listed_roots(&site), [""; 0]);
    assert_eq!(fs::read_dir(site.path("state")).unwrap().count(), 0);
}

#[test]
#[cfg_attr(
    not(feature = "catalog-writer"),
    ignore = "needs an approved catalog writer to install a module from an operator source"
)]
#[trace("FR-202-AC-1", "FR-202-AC-3")]
fn the_catalog_publisher_alone_does_not_confer_distribution_trust() {
    let site = Site::new();
    site.register_catalog_with(&[("agent-ix/probe", "probe"), (AUTH, "login")]);
    let path = site.catalog().join("ix-index.json");
    let mut index: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for entry in index
        .get_mut("entries")
        .and_then(Value::as_array_mut)
        .unwrap()
    {
        entry.as_object_mut().unwrap().insert(
            "review".into(),
            json!({"reviewer":"Morgan","date":"2026-11-11"}),
        );
    }
    fs::write(&path, index.to_string()).unwrap();
    let output = answer(site.command(&["install", "agent-ix/probe"]), "y");
    success(&output);
    let prompt = text(&output.stderr).split_whitespace().collect::<String>();
    for word in [
        "agent-ix/probe",
        "fixture",
        "community",
        "Morgan",
        "notanAgentIXsource",
    ] {
        assert!(prompt.contains(word), "{prompt}");
    }
    let denied = answer(site.command(&["install", AUTH]), "y");
    assert!(!denied.status.success(), "{denied:?}");
    let receipts = site.receipts();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts.first().unwrap().0, "agent-ix/probe");
    let listed = site.run(&["modules", "--json"]);
    success(&listed);
    let rows: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(rows.pointer("/0/publisher"), Some(&json!("agent-ix")));
    assert_eq!(rows.pointer("/0/artifact/source"), Some(&json!("fixture")));
    assert_eq!(rows.pointer("/0/party"), Some(&json!("community")));
    assert_eq!(rows.pointer("/0/review/reviewer"), Some(&json!("Morgan")));
}

#[test]
#[trace("FR-170-AC-2", "FR-200-AC-1")]
fn only_the_assigned_module_may_declare_an_optional_root() {
    let site = Site::new();
    for (name, id, root, path) in [
        ("other", "agent-ix/other", "login", "[]"),
        ("wrong-board", "agent-ix/wrong-board", "board", "[]"),
        ("wrong-relay", "agent-ix/wrong-relay", "relay", "[]"),
        ("foreign", "agent-ix/flow", "whoami", "[]"),
        ("nested", "agent-ix/auth", "login", "[\"device\"]"),
    ] {
        let manifest = format!(
            r#"
            manifest_version = 1
            id = "{id}"
            version = "1.0.0"
            [compatibility]
            host = "*"
            [[commands]]
            root = "{root}"
            [[commands.routes]]
            path = {path}
            help = "Claim a reserved root"
            executable = {{ entrypoint = "bin/demo", mode = "passthrough" }}
            "#
        );
        let module = site.build.path().join(name);
        fs::create_dir_all(module.join("bin")).unwrap();
        fs::write(module.join("ix-module.toml"), &manifest).unwrap();
        fs::hard_link(example("module-fixture"), module.join("bin/demo")).unwrap();
        let module = module.to_str().unwrap();
        let output = site.run(&["--diagnostics-format=json", "module", "validate", module]);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let record: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(record.get("kind"), Some(&json!("admission_rejected")));
        assert_eq!(record.get("reason"), Some(&json!("reserved_route")));
        let linked = answer(site.command(&["link", module]), "y");
        assert_eq!(linked.status.code(), Some(2), "{linked:?}");

        let published =
            package::publish(&site.catalog(), &example("module-fixture"), &manifest, &[]);
        published.unwrap();
    }
    site.register_catalog();
    for id in [
        "agent-ix/other",
        FLOW,
        AUTH,
        "agent-ix/wrong-board",
        "agent-ix/wrong-relay",
    ] {
        refused_catalog_install(&catalog_install(&site, id));
    }
    assert_eq!(site.receipts(), []);
    for (root, module) in ROOTS {
        unavailable(&site, root, module);
    }
}

#[test]
#[trace("FR-170-AC-2", "FR-171-AC-1", "FR-172-AC-1", "FR-056-AC-3")]
fn two_hosts_log_in_and_one_logs_out() {
    let site = Site::installed();
    assert_eq!(listed_roots(&site), ROOTS.map(|(root, _)| root));
    let (one, two) = (LoginService::start("one"), LoginService::start("two"));

    let empty = site.run(&["whoami"]);
    success(&empty);
    assert!(text(&empty.stdout).contains("Not logged in. Run `ix login <host>`"));
    let empty = site.run(&["logout"]);
    success(&empty);
    assert!(text(&empty.stdout).contains("Nothing to do."));
    assert!(!site.config().exists());

    for (service, name) in [(&one, "one"), (&two, "two")] {
        let output = site.login(service).output().unwrap();
        success(&output);
        assert!(text(&output.stdout).contains(&service.host()), "{output:?}");
        assert!(text(&output.stdout).contains("expires "), "{output:?}");
        let page = format!(
            "Open http://{}/approve?user_code=WXYZ-1234\nConfirm the code WXYZ-1234\n",
            service.host()
        );
        assert_eq!(text(&output.stderr), page);
        let config = fs::read(site.config()).unwrap();
        for secret in ["access-", "refresh-", "device-code-"] {
            for bytes in [&output.stdout, &output.stderr, &config] {
                assert!(!text(bytes).contains(&format!("{secret}{name}")));
            }
        }
        let requests = service.requests();
        let paths: Vec<_> = requests.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/.well-known/agentix-service.json",
                "/device/authorize",
                "/device/token",
                "/device/token"
            ]
        );
        let sent = requests.get(1).map(|(_, body)| body);
        assert_eq!(
            sent,
            Some(&json!({"client_id": "ix-cli", "audience": name, "scope": "openid fixture:read"}))
        );
    }

    let whoami = site.run(&["whoami"]);
    success(&whoami);
    for (service, audience) in [(&one, "audience one"), (&two, "audience two")] {
        assert!(text(&whoami.stdout).contains(&service.host()));
        assert!(text(&whoami.stdout).contains(audience));
    }
    let kept: Vec<_> = site
        .sessions()
        .into_iter()
        .filter(|(host, ..)| *host == two.host())
        .collect();
    assert_eq!(kept.len(), 1);
    assert_ne!(kept.first().unwrap().2, CredentialSource::Unset);

    let logout = site.run(&["logout", "--host", &one.host()]);
    success(&logout);
    assert!(text(&logout.stdout).contains(&one.host()), "{logout:?}");
    assert_eq!(site.sessions(), kept);
    let absent = site.run(&["whoami", "--host", &one.host()]);
    success(&absent);
    assert!(text(&absent.stdout).contains("Not logged in"), "{absent:?}");
    let present = site.run(&["whoami", &format!("--host=HTTP://{}/x", two.host())]);
    assert!(text(&present.stdout).contains(&two.host()), "{present:?}");

    success(&site.run(&["logout"]));
    assert_eq!(site.sessions(), []);
    assert_eq!((one.requests(), two.requests()), (vec![], vec![]));
}

#[test]
#[trace(
    "FR-171-AC-2",
    "FR-171-AC-3",
    "FR-171-AC-4",
    "FR-171-AC-7",
    "FR-172-AC-2",
    "FR-172-AC-4",
    "FR-172-AC-6",
    "FR-172-AC-8"
)]
fn refused_logins_and_logouts_leave_sessions_in_place() {
    let site = Site::installed();
    let (service, elsewhere) = (LoginService::start("one"), LoginService::start("two"));
    service.behave(Behavior::ApproveExpired);
    success(&site.login(&service).output().unwrap());
    let before = (site.sessions(), fs::read(site.config()).unwrap());
    let whoami = site.run(&["whoami"]);
    success(&whoami);
    assert!(text(&whoami.stdout).contains("expired "), "{whoami:?}");
    service.requests();

    for (behavior, code, requests) in [
        (Behavior::Deny, "access_denied", 3),
        (
            Behavior::Redirect(elsewhere.address()),
            "discovery_failed",
            1,
        ),
        (Behavior::Oversized, "discovery_failed", 1),
    ] {
        service.behave(behavior);
        let output = site.login(&service).output().unwrap();
        failure_after_page(&output, code);
        assert!(!text(&output.stderr).contains("service-detail"));
        assert_eq!(service.requests().len(), requests, "{behavior:?}");
    }
    assert_eq!(elsewhere.requests(), []);

    service.behave(Behavior::Approve);
    let plain = format!("http://{}", service.host());
    failure(&site.run(&["login", &plain]), "host_insecure");
    let named = format!("http://user@{}", service.host());
    failure(&site.run(&["login", &named, "--insecure"]), "host_invalid");
    let unknown = site.run(&["login", &plain, "--insecure", "--unknown"]);
    assert_eq!(unknown.status.code(), Some(3), "{unknown:?}");

    let shared = |mut command: Command| {
        let output = command.env_remove("IX_AGE_STORE").output().unwrap();
        failure(&output, "secret_shared_age_read_only");
    };
    shared(site.login(&service));
    shared(site.command(&["logout"]));

    let project = site.path("work/.ix");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("config.yaml"), "secretsBackend: keyring\n").unwrap();
    let whoami = site.run(&["whoami"]);
    success(&whoami);
    assert!(text(&whoami.stdout).contains(&service.host()));
    assert_eq!(service.requests(), []);
    assert_eq!((site.sessions(), fs::read(site.config()).unwrap()), before);

    fs::write(site.config(), "unknown: 1\n").unwrap();
    failure(&site.login(&service).output().unwrap(), "config_invalid");
    for args in [&["whoami"][..], &["logout"]] {
        failure(&site.run(args), "config_invalid");
    }
    assert_eq!(service.requests(), []);
    assert_eq!(fs::read(site.config()).unwrap(), b"unknown: 1\n");
}

/// As [`failure`], for a login that may have shown its approval page first.
fn failure_after_page(output: &Output, code: &str) {
    failure(output, code);
    let errors = text(&output.stderr).matches("error: ").count();
    assert_eq!(errors, 1, "{output:?}");
}

#[test]
#[trace("FR-170-AC-3")]
fn only_login_routes_receive_the_login_settings() {
    const SET: [&str; 12] = [
        "BROWSER",
        "DBUS_SESSION_BUS_ADDRESS",
        "DISPLAY",
        "IX_AGE_STORE",
        "IX_NO_BROWSER",
        "IX_SECRETS_BACKEND",
        "NO_BROWSER",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "XDG_CURRENT_DESKTOP",
        "XDG_DATA_DIRS",
        "UNLISTED",
    ];
    let site = Site::new();
    let modules = [
        ("auth", &["login", "logout", "whoami"][..]),
        ("flow", &["flow"]),
        ("other", &["other"]),
    ];
    for (name, roots) in modules {
        link_recorder(&site, &format!("agent-ix/{name}"), roots);
    }
    let (unlisted, listed) = SET.split_last().unwrap();
    let received = |root: &str| site.received(root, &SET);
    let common = received("other");
    assert!(common.contains("PATH"), "{common:?}");
    assert_eq!(received("flow"), common);
    for name in SET {
        assert!(!common.contains(name), "{name}");
    }
    for root in ["login", "logout", "whoami"] {
        let received = received(root);
        let additional: Vec<_> = received.difference(&common).collect();
        assert_eq!(additional, listed, "{root}");
        assert!(!received.contains(*unlisted), "{root}");
        assert!(received.is_superset(&common), "{root}");
    }
}

fn link_recorder(site: &Site, id: &str, roots: &[&str]) {
    let directory = site.build.path().join(id.replace('/', "-"));
    fs::create_dir_all(directory.join("bin")).unwrap();
    fs::copy(example("module-fixture"), directory.join("bin/demo")).unwrap();
    fs::write(directory.join("ix-module.toml"), recorder(id, roots)).unwrap();
    success(&answer(
        site.command(&["link", directory.to_str().unwrap()]),
        "y",
    ));
}

const TEAM_TOOLS: [(&str, &str); 2] = [("agent-ix/board", "board"), ("agent-ix/relay", "relay")];

#[test]
#[trace("FR-200-AC-2", "FR-200-AC-3", "FR-200-AC-8", "FR-201-AC-2")]
fn team_tools_require_an_assigned_source_and_forward_native_arguments() {
    let site = Site::new();
    site.register_catalog_with(&TEAM_TOOLS);
    for (id, root) in TEAM_TOOLS {
        unavailable(&site, root, id);
        let help = site.run(&["--help"]);
        success(&help);
        assert!(
            !text(&help.stdout)
                .split_whitespace()
                .any(|word| word == root)
        );
        refused_catalog_install(&catalog_install(&site, id));
        assert_eq!(site.receipts(), []);

        let linked = Site::new();
        link_recorder(&linked, id, &[root]);
        let record = linked.path("args");
        let mut command = linked.command(&[root, "record", record.to_str().unwrap()]);
        let bytes = b"\xffnative";
        command.args([
            OsString::from("--"),
            OsString::new(),
            OsString::from_vec(bytes.to_vec()),
        ]);
        success(&command.output().unwrap());
        assert!(
            fs::read(record)
                .unwrap()
                .starts_with(b"--\0\0\xffnative\0\n")
        );
        assert_eq!(linked.run(&[root, "exit", "7"]).status.code(), Some(7));
    }
}

#[test]
#[trace("FR-201-AC-1", "FR-201-AC-2")]
fn board_and_relay_forward_only_their_own_settings() {
    let relay = [
        "HERDR_ENV",
        "HERDR_PANE_ID",
        "HERDR_SERVER",
        "HERDR_SOCKET_PATH",
        "IX_RELAY_URL",
        "AGENT_MSG_ROLE",
        "CODEX_HOME",
        "CODEX_THREAD_ID",
        "CLAUDE_CODE_MESSAGING_SOCKET",
        "DBUS_SESSION_BUS_ADDRESS",
        "LINEAR_API_KEY",
        "IX_BOARD_CACHE_PATH",
        "SSH_AUTH_SOCK",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
    ];
    let board = [
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "HOSTNAME",
        "IX_PROMETHEUS_URL",
        "IX_BUILD_METRICS_URL",
        "TEAM_RETRO_HOME",
    ];
    let withheld = ["IX_GHCR_TOKEN", "LINEAR_UNLISTED", "CARGO_REGISTRY_TOKEN"];
    let set = [&relay[..], &board, &withheld].concat();
    let site = Site::new();
    link_recorder(&site, "acme/board", &["other"]);
    let common = site.received("other", &set);
    for name in &set {
        assert!(!common.contains(*name), "{name}");
    }
    for (id, root) in TEAM_TOOLS {
        link_recorder(&site, id, &[root]);
        let received = site.received(root, &set);
        let mut expected = relay.to_vec();
        if root == "board" {
            expected.extend(board);
        }
        expected.sort_unstable();
        let additional: Vec<_> = received.difference(&common).map(String::as_str).collect();
        assert_eq!(additional, expected, "{root}");
    }
}

#[test]
#[trace("FR-201-AC-1", "FR-201-AC-2")]
fn flow_receives_only_the_settings_of_its_program() {
    const LISTED: [&str; 3] = ["IX_FLOW_CONFIG_ROOT", "IX_FLOW_NODE", "IX_FLOW_STATE_DIR"];
    const WITHHELD: [&str; 3] = ["GITHUB_TOKEN", "IX_FLOW_BINARY", "IX_FLOW_VERSION"];
    let set = [&LISTED[..], &WITHHELD].concat();
    let site = Site::new();
    link_recorder(&site, "acme/flow", &["other"]);
    let common = site.received("other", &set);
    for name in &set {
        assert!(!common.contains(*name), "{name}");
    }
    link_recorder(&site, FLOW, &["flow"]);
    let received = site.received("flow", &set);
    let additional: Vec<_> = received.difference(&common).collect();
    assert_eq!(additional, LISTED);
}

#[test]
#[trace("FR-201-AC-1", "FR-201-AC-2")]
fn signet_receives_only_the_settings_of_its_program() {
    const LISTED: [&str; 3] = ["SIGNET_HOME", "SIGNET_KEYGEN", "SIGNET_VERIFIER_POLICY"];
    const WITHHELD: [&str; 2] = ["SIGNET_UNLISTED", "SSH_AUTH_SOCK"];
    let set = [&LISTED[..], &WITHHELD].concat();
    let site = Site::new();
    link_recorder(&site, "acme/signet", &["other"]);
    let common = site.received("other", &set);
    for name in &set {
        assert!(!common.contains(*name), "{name}");
    }
    link_recorder(&site, "agent-ix/signet", &["signet"]);
    let received = site.received("signet", &set);
    let additional: Vec<_> = received.difference(&common).collect();
    assert_eq!(additional, LISTED);
}

#[test]
#[trace("FR-201-AC-1", "FR-201-AC-2")]
fn assurance_receives_the_settings_of_its_programs_and_no_token() {
    /// Every own setting, and one name for each prefix and each other list.
    const LISTED: [&str; 32] = [
        "ASSURANCE_PROTECTED_TOKENS",
        "DISPLAY",
        "EA_GITLAB_RELEASE_RECEIVER_CONFIG",
        "EA_SELFTEST_CACHE_DIR",
        "GITHUB_OUTPUT",
        "GITSIGN_FULCIO_URL",
        "GIT_SSH_COMMAND",
        "HTTPS_PROXY",
        "IX_FLOW_STATE_DIR",
        "IX_HOME",
        "REVIEW_GATE_BASE_SHA",
        "REVIEW_GATE_PULL_REQUEST",
        "REVIEW_GATE_REPOSITORY",
        "SIGSTORE_CONNECTOR_ID",
        "SIGSTORE_FULCIO_ROOT",
        "SIGSTORE_FULCIO_URL",
        "SIGSTORE_OIDC_CLIENT_ID",
        "SIGSTORE_OIDC_CLIENT_SECRET_FILE",
        "SIGSTORE_OIDC_ISSUER",
        "SIGSTORE_OIDC_REDIRECT_URL",
        "SIGSTORE_REKOR_PUBLIC_KEY",
        "SIGSTORE_REKOR_URL",
        "SIGSTORE_REKOR_VERSION",
        "SIGSTORE_ROOT_FILE",
        "SIGSTORE_TIMESTAMP_CERT_CHAIN",
        "SIGSTORE_TIMESTAMP_SERVER_URL",
        "SIGSTORE_TOKEN_PROVIDER",
        "SSH_ASKPASS",
        "SSH_ASKPASS_REQUIRE",
        "SSH_AUTH_SOCK",
        "SSL_CERT_DIR",
        "SSL_CERT_FILE",
    ];
    const WITHHELD: [&str; 8] = [
        "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
        "ACTIONS_ID_TOKEN_REQUEST_URL",
        "EA_UNLISTED",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "IX_FLOW_BIN",
        "SIGSTORE_ID_TOKEN",
        "STORE_TOKEN",
    ];
    let set = [&LISTED[..], &WITHHELD].concat();
    let site = Site::new();
    link_recorder(&site, "acme/assurance", &["other"]);
    let common = site.received("other", &set);
    for name in &set {
        assert!(!common.contains(*name), "{name}");
    }
    link_recorder(&site, "agent-ix/assurance", &["assurance"]);
    let received = site.received("assurance", &set);
    let additional: Vec<_> = received.difference(&common).collect();
    assert_eq!(additional, LISTED);
}

#[test]
#[trace("FR-201-AC-1", "FR-201-AC-2")]
fn tool_modules_receive_their_settings_only_from_a_first_party_or_linked_source() {
    /// Settings of both tools: every program, and one name for each other kind and prefix.
    const SHARED: [&str; 19] = [
        "CARGO_TARGET_DIR",
        "CI",
        "CVC5_BIN",
        "EDITOR",
        "FILAMENT_ANALYZE_BIN",
        "FSL_DRIVER_BIN",
        "GITHUB_JOB",
        "GIT_SSH_COMMAND",
        "HTTPS_PROXY",
        "IX_FILAMENT_MODULES_PATH",
        "IX_HOME",
        "IX_SCHEMA_PATH",
        "QUOIN_MODULE_PATHS",
        "QUIRE_DRIVER_BIN",
        "QUOIN_ORG",
        "QUOIN_SEMANTIC_ROOT",
        "SSH_AUTH_SOCK",
        "Z3_BIN",
        "no_proxy",
    ];
    const WITHHELD: [&str; 5] = [
        "CARGO_REGISTRY_TOKEN",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "IX_GHCR_TOKEN",
        "QUOIN_UNLISTED",
    ];
    const QUIRE_ONLY: &str = "QUIRE_SELFTEST_CACHE_DIR";
    let site = Site::new();
    let set = [&SHARED[..], &WITHHELD, &[QUIRE_ONLY]].concat();
    // The programs are the same in the operator's catalog and in the linked directory.
    site.register_catalog_with(&[("agent-ix/quire", "quire"), ("agent-ix/quoin", "quoin")]);
    link_recorder(&site, "agent-ix/other", &["other"]);
    let common = site.received("other", &set);
    for name in &set {
        assert!(!common.contains(*name), "{name}");
    }

    for root in ["quire", "quoin"] {
        let id = format!("agent-ix/{root}");
        // An operator can register any source as `agent-ix`. The default build
        // installs nothing from it.
        let installed = catalog_install(&site, &id);
        if cfg!(feature = "catalog-writer") {
            success(&installed);
            assert_eq!(site.received(root, &set), common, "{root}");
        } else {
            refused_catalog_install(&installed);
        }
        link_recorder(&site, &id, &[root]);
        let received = site.received(root, &set);
        let additional: Vec<_> = received.difference(&common).map(String::as_str).collect();
        let mut expected = SHARED.to_vec();
        if root == "quire" {
            expected.push(QUIRE_ONLY);
        }
        expected.sort_unstable();
        assert_eq!(additional, expected, "{root}");
    }

    // Another publisher cannot reach the settings through the root or the name.
    let other = Site::new();
    link_recorder(&other, "acme/quire", &["quire"]);
    let received = other.received("quire", &set);
    for name in &set {
        assert!(!received.contains(*name), "{name}");
    }
}

#[test]
#[trace("FR-172-AC-2", "FR-172-AC-5", "FR-172-AC-9")]
fn session_reports_read_no_credentials_and_missing_tokens_warn() {
    let site = Site::installed();
    let service = LoginService::start("one");
    success(&site.login(&service).output().unwrap());
    let host = service.host();
    let unreadable = |args: &[&str]| {
        let output = site.run(args);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(
            text(&output.stderr).contains("error: secret_"),
            "{output:?}"
        );
    };
    site.with_unreadable_credentials(|| {
        let whoami = site.run(&["whoami"]);
        success(&whoami);
        assert!(text(&whoami.stdout).contains(&host), "{whoami:?}");
        success(&site.run(&["whoami", "--host", "absent.example"]));
        // The same store fails a command that reads it.
        unreadable(&["logout"]);
    });

    let credentials = site.credentials();
    let records = site.records();
    let slug = records.keys().next().unwrap();
    for kind in ["access", "refresh"] {
        let deleted = credentials.delete(&token(kind, slug), &|| false).unwrap();
        assert_eq!(deleted, DeleteStatus::Deleted);
    }
    let logout = site.run(&["logout"]);
    success(&logout);
    assert!(text(&logout.stdout).contains(&host), "{logout:?}");
    assert!(
        text(&logout.stderr).contains("warning: tokens_missing: "),
        "{logout:?}"
    );
    assert_eq!(site.sessions(), []);

    site.with_unreadable_credentials(|| {
        for args in [&["whoami"][..], &["logout"]] {
            let output = site.run(args);
            success(&output);
            assert!(text(&output.stdout).contains("Not logged in"), "{output:?}");
        }
        unreadable(&["logout", "--host", &host]);
    });
}

#[test]
#[trace("FR-170-AC-3", "FR-171-AC-6")]
fn a_login_starts_the_desktop_browser_once_unless_disabled() {
    let site = Site::installed();
    let service = LoginService::start("one");
    symlink(example("module-fixture"), site.program("xdg-open")).unwrap();
    let opened = site.path("home/opened");
    let mut flagged = site.login(&service);
    flagged.arg("--no-browser").env("DISPLAY", ":99");
    let mut disabled = site.login(&service);
    disabled.env("DISPLAY", ":99").env("IX_NO_BROWSER", "1");
    let mut standard = site.login(&service);
    standard.env("DISPLAY", ":99").env("NO_BROWSER", "true");
    for mut command in [site.login(&service), flagged, disabled, standard] {
        service.behave(Behavior::Approve);
        success(&command.output().unwrap());
        assert!(!opened.exists(), "{command:?}");
    }

    service.behave(Behavior::Approve);
    let output = site.login(&service).env("DISPLAY", ":99").output().unwrap();
    success(&output);
    let started = Instant::now();
    // The browser creates the file before it writes the line.
    while !fs::read(&opened).is_ok_and(|page| page.ends_with(b"\n"))
        && started.elapsed() < Duration::from_secs(20)
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    let page = format!("http://{}/approve?user_code=WXYZ-1234\n", service.host());
    assert!(text(&output.stderr).contains(&page));
    assert_eq!(fs::read_to_string(opened).unwrap(), page);
}

#[test]
#[trace(
    "FR-170-AC-3",
    "FR-173-AC-1",
    "FR-173-AC-2",
    "FR-173-AC-3",
    "FR-173-AC-4",
    "FR-056-AC-4"
)]
fn flow_runs_the_program_of_its_module() {
    let site = Site::installed();
    let runs = || {
        let output = site.run(&["flow", "exit", "7"]);
        assert_eq!(output.status.code(), Some(7), "{output:?}");
    };
    assert!(!site.program("ix-flow").exists());
    runs();
    for other in [site.program("ix-flow"), site.path("work/ix-flow")] {
        fs::write(&other, "#!/bin/sh\nexit 9\n").unwrap();
        fs::set_permissions(other, Permissions::from_mode(0o755)).unwrap();
    }
    runs();
    fs::remove_file(site.path("work/ix-flow")).unwrap();
    for directory in ["work", "home"] {
        assert_eq!(fs::read_dir(site.path(directory)).unwrap().count(), 0);
    }

    let help = site.run(&["flow", "--help"]);
    success(&help);
    assert!(text(&help.stdout).contains("Record the environment"));
    // The fixture writes a record to the path in its second argument.
    let forwarded = site.run(&["flow", "record", "--help"]);
    success(&forwarded);
    assert_eq!(forwarded.stdout, b"");
    assert!(site.path("work/--help").exists());

    let arguments: Vec<OsString> = [
        &b"--config-root"[..],
        b"",
        b"--",
        b"--help",
        b"-h",
        b"two words",
        b"\xff\xfe",
        b"--diagnostics-format=json",
    ]
    .map(|bytes| OsString::from_vec(bytes.to_vec()))
    .into();
    let record = site.path("record");
    let mut args = vec!["flow".into(), "record".into(), record.clone().into()];
    args.extend(arguments.iter().cloned());
    let output = site.command(&args).env("DISPLAY", ":99").output().unwrap();
    success(&output);
    let recorded = fs::read(record).unwrap();
    let mut expected = Vec::new();
    for argument in arguments {
        expected.extend(argument.into_vec());
        expected.push(0);
    }
    expected.push(b'\n');
    let environment = recorded.strip_prefix(&expected[..]).unwrap();
    let names: Vec<_> = environment
        .split(|byte| *byte == 0)
        .map(|name| str::from_utf8(name).unwrap())
        .collect();
    assert!(names.contains(&"PATH"), "{names:?}");
    for withheld in ["DISPLAY", "IX_SECRETS_BACKEND", "IX_AGE_STORE"] {
        assert!(!names.contains(&withheld), "{names:?}");
    }

    let mut child = site
        .command(&["flow", "relay"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"standard input")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    success(&output);
    let directory = site.path("work").canonicalize().unwrap();
    assert_eq!(
        text(&output.stdout),
        format!("{}\nstandard input", directory.display())
    );

    for (status, expected) in [(0, 0), (1, 1), (7, 7), (255, 255), (5, 4)] {
        let output = site.run(&["flow", "exit", &status.to_string()]);
        assert_eq!(output.status.code(), Some(expected), "{output:?}");
    }
    let aborted = site.run(&["flow", "abort"]).status;
    assert_eq!(aborted.code(), Some(128 + 6), "{:?}", aborted.signal());
}

#[test]
#[trace("FR-170-AC-4")]
fn removing_the_login_module_keeps_sessions_and_the_flow_module() {
    let site = Site::installed();
    let service = LoginService::start("one");
    success(&site.login(&service).output().unwrap());
    let sessions = site.sessions();
    let receipts = site.receipts();
    let (_, receipt) = receipts.iter().find(|(module, _)| module == AUTH).unwrap();
    let output = answer(site.command(&["uninstall", &receipt.to_string()]), "y");
    success(&output);

    for (root, module) in ROOTS.into_iter().filter(|(_, module)| *module == AUTH) {
        unavailable(&site, root, module);
    }
    assert_eq!(site.sessions(), sessions);
    let flow = site.run(&["flow", "exit", "7"]);
    assert_eq!(flow.status.code(), Some(7), "{flow:?}");
}
