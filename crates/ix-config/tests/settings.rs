// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Verify IX configuration resolution and transactions through the library API.

#![allow(clippy::expect_used, reason = "failed fixture IO fails the test")]

use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use ix_config::{
    CLUSTERS, CORE, ClusterPorts, CoercedSetting, ConfigError, ConfigRoots, ConfigStore, ErrorCode,
    Field, FieldKind, FileState, FlagOverride, LOCAL, LocalIngress, Namespace, NamespaceId, Origin,
    OwnerFile,
};
use ix_trace_rs::trace;
use serde_json::json;
use tempfile::TempDir;

const SCHEMAS: [Namespace; 2] = [CORE, LOCAL];

#[path = "support/private_fs.rs"]
mod private_fs;

struct Fixture(TempDir);

impl Fixture {
    fn new() -> std::io::Result<Self> {
        Ok(Self(tempfile::tempdir()?))
    }

    fn path(&self, suffix: &str) -> PathBuf {
        self.0.path().join(suffix)
    }

    fn store(&self, no_project: bool) -> Result<ConfigStore<'static>, ConfigError> {
        ConfigStore::new(self.roots(no_project)?, &SCHEMAS)
    }

    fn roots(&self, no_project: bool) -> Result<ConfigRoots, ConfigError> {
        ConfigRoots::resolve(
            self.0.path(),
            Some(OsStr::new("user")),
            no_project,
            &empty_env,
        )
    }

    fn yaml(&self, location: &str, yaml: &str) -> std::io::Result<PathBuf> {
        let path = self.path(location);
        write_private(&path, yaml)?;
        Ok(path)
    }
}

fn empty_env(_name: &str) -> Option<OsString> {
    None
}

fn write_private(path: &Path, yaml: &str) -> std::io::Result<()> {
    private_fs::write(path, yaml.as_bytes(), false)
}

#[cfg(unix)]
#[trace("FR-075-AC-3", "FR-077-AC-3")]
#[test]
fn group_writable_settings_directory_reports_the_chmod_remedy() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Fixture::new()?;
    let settings = "concurrency:\n  dockerPull: 9\n";
    let file = fixture.yaml("user/config.d/local.yaml", settings)?;
    let directory = fixture.path("user/config.d");
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o775))?;
    let store = fixture.store(true)?;

    let error = store
        .snapshot("local", &empty_env, &[])
        .err()
        .expect("an unsafe directory must not silently yield defaults");
    assert!(matches!(
        &error,
        ConfigError::UnsafeDirectoryPermissions(path) if path == &directory
    ));
    assert_eq!(error.code(), ErrorCode::UnsafePermissions);
    let message = error.to_string();
    assert!(message.contains(directory.to_str().expect("fixture directory")));
    assert!(message.contains("chmod 755"));
    assert!(message.contains("chmod 700"));
    let report = store.diagnostic_snapshot("local", &empty_env, &[])?;
    assert!(matches!(
        report.files().first().map(|file| &file.state),
        Some(FileState::Invalid(ConfigError::UnsafeDirectoryPermissions(path)))
            if path == &directory
    ));
    assert_eq!(
        fs::metadata(&directory)?.permissions().mode() & 0o777,
        0o775
    );
    assert_eq!(fs::read_to_string(&file)?, settings);

    fs::set_permissions(&directory, fs::Permissions::from_mode(0o755))?;
    let repaired = store.snapshot("local", &empty_env, &[])?;
    assert_eq!(repaired.get("concurrency.dockerPull"), Some(&json!(9)));
    assert_eq!(
        repaired.origins("concurrency.dockerPull"),
        BTreeSet::from([Origin::User])
    );
    Ok(())
}

#[trace("FR-075-AC-1")]
#[test]
fn selects_native_roots_without_creating_them() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let env = |name: &str| match name {
        "IX_CONFIG_ROOT" => Some(OsString::from("alternate")),
        "XDG_CONFIG_HOME" => Some(OsString::from("xdg-config")),
        "XDG_CACHE_HOME" => Some(OsString::from("xdg-cache")),
        "HOME" | "USERPROFILE" => Some(OsString::from("home")),
        _ => None,
    };
    let cwd = fixture.0.path();
    let flag = ConfigRoots::resolve(cwd, Some(OsStr::new("selected")), false, &env)?;
    assert_eq!(flag.user(), fixture.path("selected"));
    assert_eq!(flag.user_origin(), &Origin::Flag);
    assert_eq!(flag.cache(), fixture.path("selected/cache"));
    assert_eq!(flag.project(), Some(fixture.path(".ix").as_path()));
    let env_root = ConfigRoots::resolve(cwd, None, true, &env)?;
    assert_eq!(env_root.user(), fixture.path("alternate"));
    assert_eq!(
        env_root.user_origin(),
        &Origin::Environment("IX_CONFIG_ROOT")
    );
    assert_eq!(env_root.cache(), fixture.path("alternate/cache"));
    assert_eq!(env_root.project(), None);
    let xdg = ConfigRoots::resolve(cwd, None, true, &|name: &str| {
        if name == "IX_CONFIG_ROOT" {
            Some(OsString::new())
        } else {
            env(name)
        }
    })?;
    assert_eq!(xdg.user(), fixture.path("xdg-config/ix"));
    assert_eq!(xdg.cache(), fixture.path("xdg-cache/ix"));
    let home = ConfigRoots::resolve(cwd, None, true, &|name: &str| {
        matches!(name, "HOME" | "USERPROFILE").then(|| OsString::from("home"))
    })?;
    assert_eq!(home.user(), fixture.path("home/.config/ix"));
    assert_eq!(home.cache(), fixture.path("home/.cache/ix"));
    assert!(cwd.read_dir()?.next().is_none());
    Ok(())
}

#[trace("FR-075-AC-2", "FR-051-AC-1", "FR-047-AC-3")]
#[test]
fn merges_nested_layers_and_identifies_each_winner() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    fixture.yaml(
        "user/config.yaml",
        "logLevel: warn\nupdateCheck:\n  intervalHours: 48\n",
    )?;
    fixture.yaml(
        ".ix/config.yaml",
        "logLevel: error\nupdateCheck:\n  enabled: false\n",
    )?;
    let env = |name: &str| match name {
        "IX_LOG_LEVEL" => Some(OsString::new()),
        "IX_UPDATE_CHECK_INTERVAL_HOURS" => Some(OsString::from("72")),
        _ => None,
    };
    let store = fixture.store(false)?;
    let resolved = store.snapshot(
        "core",
        &env,
        &[FlagOverride {
            key: "theme",
            value: json!("dark"),
        }],
    )?;
    for (key, value, origin) in [
        ("logLevel", json!("error"), Origin::Project),
        ("updateCheck.enabled", json!(false), Origin::Project),
        (
            "updateCheck.intervalHours",
            json!(72),
            Origin::Environment("IX_UPDATE_CHECK_INTERVAL_HOURS"),
        ),
        ("auth.serviceUrl", json!("https://auth.ix"), Origin::Default),
        ("theme", json!("dark"), Origin::Flag),
    ] {
        assert_eq!(resolved.get(key), Some(&value));
        assert_eq!(resolved.origins(key), BTreeSet::from([origin]));
    }
    assert_eq!(
        resolved.origins("updateCheck"),
        BTreeSet::from([
            Origin::Project,
            Origin::Environment("IX_UPDATE_CHECK_INTERVAL_HOURS"),
        ])
    );
    fixture.yaml(".ix/config.yaml", "[invalid\n")?;
    let no_project = fixture.store(true)?.snapshot("core", &env, &[])?;
    assert_eq!(no_project.get("logLevel"), Some(&json!("warn")));
    assert_eq!(
        no_project.origins("logLevel"),
        BTreeSet::from([Origin::User])
    );
    assert_eq!(no_project.files().len(), 1);
    Ok(())
}

#[trace("FR-075-AC-3", "FR-075-AC-5")]
#[test]
fn reports_bad_files_with_fallback_and_keeps_other_namespaces_usable() -> Result<(), Box<dyn Error>>
{
    let fixture = Fixture::new()?;
    fixture.yaml("user/config.yaml", "logLevel: warn\n")?;
    fixture.yaml(".ix/config.yaml", "logLevel: [INVALID-CONTENTS\n")?;
    fixture.yaml(
        "user/config.d/local.yaml",
        "concurrency:\n  dockerPull: 11\n",
    )?;
    let store = fixture.store(false)?;
    let snapshot = store.snapshot("core", &empty_env, &[])?;
    assert_eq!(snapshot.get("logLevel"), Some(&json!("warn")));
    assert!(snapshot.files().iter().any(|file| file.origin == Origin::Project
        && matches!(&file.state, FileState::Invalid(error) if error.code() == ErrorCode::InvalidYaml
            && !error.to_string().contains("INVALID-CONTENTS"))));
    fixture.yaml(".ix/config.yaml", "github-token: SECRET-SENTINEL\n")?;
    let snapshot = store.snapshot("core", &empty_env, &[])?;
    assert_eq!(snapshot.get("logLevel"), Some(&json!("info")));
    assert!(snapshot.get("github-token").is_none());
    let incident = snapshot
        .incident()
        .ok_or("expected failed merged schema validation")?;
    assert_eq!(incident.error.code(), ErrorCode::InvalidField);
    assert_eq!(incident.origins, BTreeSet::from([Origin::Project]));
    assert!(!incident.error.to_string().contains("SECRET-SENTINEL"));
    assert_eq!(
        store
            .snapshot("local", &empty_env, &[])?
            .get("concurrency.dockerPull"),
        Some(&json!(11))
    );
    Ok(())
}

#[trace("FR-075-AC-4", "FR-075-AC-5")]
#[test]
fn honors_baseline_types_defaults_and_local_ingress_precedence() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    fixture.yaml("user/config.yaml", "auth:\n  expiresAt: '2026-12-24T10:30:00Z'\n  hosts:\n    auth-ix:\n      expiresAt: 42\n      host: auth.ix\n")?;
    fixture.yaml(
        "user/config.d/local.yaml",
        "domain:\n  hosts: [file.ix]\ntunnel:\n  autoStart: 'false'\n",
    )?;
    let store = fixture.store(true)?;
    let env = |name: &str| match name {
        "IX_TELEMETRY" => Some(OsString::from("false")),
        "IX_INTERNAL_BASE_DOMAINS" => Some(OsString::from("one.ix, two.ix")),
        "IX_INTERNAL_BASE_DOMAIN" => Some(OsString::from("single.ix")),
        "IX_POOL_DOCKER_PULL" => Some(OsString::from("7")),
        "IX_GITHUB_TOKEN" | "IX_CF_TUNNEL_TOKEN" => Some(OsString::from("SECRET-SENTINEL")),
        _ => None,
    };
    let core = store.snapshot("core", &env, &[])?;
    assert_eq!(core.get("telemetry.enabled"), Some(&json!(false)));
    assert_eq!(
        core.get("auth.expiresAt"),
        Some(&json!("2026-12-24T10:30:00Z"))
    );
    assert_eq!(core.get("auth.hosts.auth-ix.expiresAt"), Some(&json!(42)));
    assert!(core.get("github-token").is_none());
    let local = store.snapshot("local", &env, &[])?;
    assert_eq!(local.get("cluster.defaultTags"), Some(&json!(["ix-core"])));
    assert_eq!(local.get("concurrency.dockerPull"), Some(&json!(7)));
    assert_eq!(local.get("tunnel.autoStart"), Some(&json!(false)));
    assert_eq!(local.get("domain.hosts"), Some(&json!(["file.ix"])));
    assert_eq!(LocalIngress::resolve(&local, &env)?.hosts, ["single.ix"]);
    let invalid = LocalIngress::resolve(&local, &|name: &str| {
        (name == "IX_INTERNAL_BASE_DOMAIN").then(|| OsString::from("invalid"))
    })
    .expect_err("reject an invalid singular environment binding");
    assert_eq!(invalid.code(), ErrorCode::InvalidField);
    Ok(())
}

#[trace("FR-076-AC-1", "FR-051-AC-2", "FR-047-AC-3")]
#[test]
fn serializes_read_modify_write_with_the_npm_writer_lock() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let file = fixture.yaml("user/config.yaml", "logLevel: warn\n")?;
    let lock = fixture.yaml(
        "user/config.yaml.lock",
        &format!("{}\n", std::process::id()),
    )?;
    let store = fixture.store(true)?;
    let (started_tx, started_rx) = mpsc::channel();
    std::thread::scope(|scope| -> Result<(), Box<dyn Error>> {
        let first = scope.spawn(|| {
            started_tx.send(()).expect("connected test channel");
            store.set("core", "theme", "dark")
        });
        let second = scope.spawn(|| store.set("core", "updateCheck.intervalHours", "12"));
        started_rx.recv()?;
        assert_eq!(fs::read_to_string(&file)?, "logLevel: warn\n");
        assert_eq!(
            fs::read_to_string(&lock)?,
            format!("{}\n", std::process::id())
        );
        write_private(&file, "logLevel: error\n")?;
        fs::remove_file(&lock)?;
        first.join().expect("writer joined")?;
        second.join().expect("writer joined")?;
        Ok(())
    })?;
    assert!(!lock.exists());
    let snapshot = store.snapshot("core", &empty_env, &[])?;
    assert_eq!(snapshot.get("theme"), Some(&json!("dark")));
    assert_eq!(snapshot.get("updateCheck.intervalHours"), Some(&json!(12)));
    assert_eq!(snapshot.get("logLevel"), Some(&json!("error")));
    Ok(())
}

#[trace("FR-076-AC-2", "FR-076-AC-3", "FR-051-AC-2", "FR-047-AC-3")]
#[test]
fn protects_prior_bytes_and_allows_explicit_repair() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let original = "unknownKey: sentinel\n";
    let original_path = fixture.yaml("user/config.yaml", original)?;
    let store = fixture.store(false)?;
    let error = store
        .set("core", "theme", "dark")
        .expect_err("strict schema must reject unknown key");
    assert_eq!(error.code(), ErrorCode::InvalidField);
    assert!(error.to_string().contains("unknownKey"));
    assert!(!error.to_string().contains("sentinel"));
    assert_eq!(fs::read_to_string(&original_path)?, original);

    for (content, fail, expected) in [
        ("theme: dark\n", true, ErrorCode::EditorFailed),
        ("theme: [\n", false, ErrorCode::InvalidYaml),
        ("theme: invalid\n", false, ErrorCode::InvalidField),
    ] {
        let result = store.edit("core", |stage| {
            assert_ne!(stage, original_path);
            fs::write(stage, content).expect("write the staged fixture");
            if fail {
                return Err(ConfigError::EditorFailed);
            }
            Ok(())
        });
        assert_eq!(
            result
                .expect_err("editor failure must refuse publication")
                .code(),
            expected
        );
        assert_eq!(fs::read_to_string(&original_path)?, original);
    }
    let repaired = "# retained comment\ntheme: dark\n";
    store.edit("core", |stage| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = stage
                .parent()
                .expect("staged file parent")
                .metadata()
                .expect("inspect editor staging directory")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        fs::write(stage, repaired).expect("write repair to stage");
        Ok(())
    })?;
    assert_eq!(fs::read_to_string(&original_path)?, repaired);
    let conflict = store
        .edit("core", |stage| {
            store.set("core", "theme", "light")?;
            fs::write(stage, "theme: auto\n").expect("write conflicting fixture");
            Ok(())
        })
        .expect_err("another committed version must block the staged edit");
    assert_eq!(conflict.code(), ErrorCode::EditConflict);
    assert_eq!(
        store.snapshot("core", &empty_env, &[])?.get("theme"),
        Some(&json!("light"))
    );
    let mut left = fixture
        .path("user")
        .read_dir()?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<Vec<_>, _>>()?;
    left.sort();
    assert_eq!(left, ["config.yaml", "rust-state"]);
    Ok(())
}

#[trace("FR-075-AC-6", "FR-087-AC-7")]
#[test]
fn exact_booleans_store_only_what_was_typed() -> Result<(), Box<dyn Error>> {
    for (namespace, parent, name, file, sibling, bound) in [
        (
            "core",
            "telemetry",
            "enabled",
            "user/config.yaml",
            ("theme", "dark"),
            Some("IX_TELEMETRY"),
        ),
        (
            "core",
            "updateCheck",
            "enabled",
            "user/config.yaml",
            ("theme", "dark"),
            Some("IX_UPDATE_CHECK"),
        ),
        (
            "local",
            "domain",
            "enableExternal",
            "user/config.d/local.yaml",
            ("domain.external", "public.invalid"),
            None,
        ),
    ] {
        let fixture = Fixture::new()?;
        let store = fixture.store(true)?;
        let key = format!("{parent}.{name}");
        let resolved = |env: Option<&'static str>| -> Result<_, ConfigError> {
            let env = |name: &str| env.filter(|_| bound == Some(name)).map(OsString::from);
            Ok(store.snapshot(namespace, &env, &[])?.get(&key).cloned())
        };
        let stored = |value: bool| -> Result<_, std::io::Error> {
            Ok(fs::read_to_string(fixture.path(file))?.contains(&format!("  {name}: {value}\n")))
        };
        for expected in [false, true] {
            store.set(namespace, &key, &expected.to_string())?;
            assert!(stored(expected)?, "{key} {expected}");
            assert_eq!(resolved(None)?, Some(json!(expected)));
        }
        for expected in [false, true] {
            store.set(namespace, parent, &json!({ name: expected }).to_string())?;
            assert!(stored(expected)?, "{parent} {expected}");
        }

        let before = fs::read(fixture.path(file))?;
        let nested = [json!("true"), json!("false"), json!(1)]
            .map(|value| (parent, json!({ name: value }).to_string()));
        for (key, raw) in ["0", "1", "no", "off", "TRUE", " true", ""]
            .map(|raw| (key.as_str(), raw.to_owned()))
            .into_iter()
            .chain(nested)
        {
            let error = store
                .set(namespace, key, &raw)
                .expect_err("only a boolean is accepted");
            assert_eq!(error.code(), ErrorCode::InvalidField, "{key} {raw}");
            assert_eq!(fs::read(fixture.path(file))?, before, "{key} {raw}");
        }
        if bound.is_some() {
            for (value, expected) in [("true", true), ("false", false), ("0", false), ("1", false)]
            {
                assert_eq!(resolved(Some(value))?, Some(json!(expected)), "{value}");
            }
        }

        for value in ["'true'", "'false'", "1"] {
            fixture.yaml(file, &format!("{parent}:\n  {name}: {value}\n"))?;
            assert_eq!(resolved(None)?, Some(json!(false)), "{key} {value}");
            store.set(namespace, sibling.0, sibling.1)?;
            assert!(stored(false)?, "{key} {value}");
        }
    }
    Ok(())
}

#[trace("FR-184-AC-1", "FR-184-AC-2")]
#[test]
fn cluster_ports_are_set_by_name_and_an_invalid_file_supplies_none() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let schemas = [CLUSTERS];
    let store = ConfigStore::new(fixture.roots(true)?, &schemas)?;
    let ports = |cluster: &str| {
        store
            .snapshot("clusters", &empty_env, &[])
            .and_then(|snapshot| ClusterPorts::resolve(snapshot, cluster))
    };
    assert_eq!(ports("trial")?, ClusterPorts::default());
    let file = store.set("clusters", "trial.httpPort", "8080")?;
    store.set("clusters", "trial.httpsPort", "auto")?;
    assert_eq!(file, fixture.path("user/config.d/clusters.yaml"));
    assert_eq!(
        ports("trial")?,
        ClusterPorts {
            http: Some("8080".to_owned()),
            https: Some("auto".to_owned()),
        }
    );
    assert_eq!(ports("platform")?, ClusterPorts::default());
    let before = fs::read(&file)?;
    for refused in ["0", "65536", "http", ""] {
        let error = store
            .set("clusters", "trial.httpPort", refused)
            .expect_err("only a port is accepted");
        assert_eq!(error.code(), ErrorCode::InvalidField, "{refused}");
        assert_eq!(fs::read(&file)?, before);
    }
    // One invalid entry refuses the whole file, also for another cluster.
    fixture.yaml("user/config.d/clusters.yaml", "trial:\n  httpPort: 0\n")?;
    assert!(ports("platform").is_err());
    Ok(())
}

#[trace("FR-076-AC-2", "FR-076-AC-4")]
#[test]
fn persists_user_settings_and_preserves_other_files_and_admitted_fields()
-> Result<(), Box<dyn Error>> {
    const EXTRA_FIELDS: &[Field] = &[Field::new("name", FieldKind::Text, Some(r#""default""#))];
    let fixture = Fixture::new()?;
    fixture.yaml(".ix/config.d/local.yaml", "concurrency:\n  dockerPull: 9\n")?;
    let private = fixture.yaml("user/config.d/private.yaml", "cannot: be [parsed\n")?;
    let owner = Namespace::new(
        NamespaceId::new("extra")?,
        EXTRA_FIELDS,
        Some(&FieldKind::Text),
    );
    let schemas = [CORE, LOCAL, owner];
    let store = ConfigStore::new(fixture.roots(false)?, &schemas)?;
    fixture.yaml("user/config.d/extra.yaml", "name: old\nextra: preserved\n")?;
    let changed = store.set("extra", "name", "new")?;
    assert_eq!(changed, fixture.path("user/config.d/extra.yaml"));
    assert_eq!(
        store.snapshot("extra", &empty_env, &[])?.get("extra"),
        Some(&json!("preserved"))
    );
    let changed = store.set("local", "cluster.defaultTags", r#"["ix-data"]"#)?;
    assert_eq!(changed, fixture.path("user/config.d/local.yaml"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&changed)?.permissions().mode() & 0o777, 0o600);
    }
    let before = fs::read_to_string(&changed)?;
    assert!(!before.contains("dockerPull: 9"));
    assert_eq!(fs::read_to_string(&private)?, "cannot: be [parsed\n");
    let discovered = store
        .unregistered_files()
        .map(|(origin, paths)| Ok((origin, paths?)))
        .collect::<Result<Vec<_>, ConfigError>>()?;
    assert_eq!(
        discovered,
        [(Origin::User, vec![private]), (Origin::Project, Vec::new())]
    );
    assert_eq!(
        store
            .set("local", "concurrency.dockerPull", "bad")
            .expect_err("invalid numeric value")
            .code(),
        ErrorCode::InvalidField
    );
    assert_eq!(fs::read_to_string(&changed)?, before);
    Ok(())
}

#[trace("FR-075-AC-3", "FR-077-AC-3")]
#[test]
fn empty_and_duplicate_yaml_inputs_fall_back_and_remain_diagnosable() -> Result<(), Box<dyn Error>>
{
    let fixture = Fixture::new()?;
    let store = fixture.store(true)?;
    for content in ["", "logLevel: debug\nlogLevel: error\n"] {
        fixture.yaml("user/config.yaml", content)?;
        let snapshot = store.snapshot("core", &empty_env, &[])?;
        assert_eq!(snapshot.get("logLevel"), Some(&json!("info")));
        assert!(snapshot.files().iter().any(|layer| matches!(&layer.state,
            FileState::Invalid(error) if error.code() == ErrorCode::InvalidYaml)));
    }
    Ok(())
}

#[cfg(unix)]
#[trace("FR-076-AC-1", "FR-047-AC-3")]
#[test]
fn reclaims_an_old_lock_after_the_owner_has_exited() -> Result<(), Box<dyn Error>> {
    use std::fs::FileTimes;
    use std::time::{Duration, SystemTime};

    let fixture = Fixture::new()?;
    let lock = fixture.yaml("user/config.yaml.lock", &format!("{}\n", i32::MAX))?;
    let modified = SystemTime::now()
        .checked_sub(Duration::from_secs(31))
        .ok_or("time underflow")?;
    File::open(&lock)?.set_times(FileTimes::new().set_modified(modified))?;
    let store = fixture.store(true)?;
    store.set("core", "logLevel", "debug")?;
    assert!(!lock.exists());
    assert_eq!(
        store.snapshot("core", &empty_env, &[])?.get("logLevel"),
        Some(&json!("debug"))
    );
    Ok(())
}

#[trace("FR-075-AC-2", "FR-075-AC-4")]
#[test]
fn record_defaults_apply_only_when_the_field_is_absent() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let store = fixture.store(false)?;
    let key = "auth.clientAudienceAllowlist";

    let default = store.snapshot("local", &empty_env, &[])?;
    assert_eq!(
        default.get(key),
        Some(&json!({"filament-ui": ["filament"], "ix-cli": ["filament"]}))
    );
    assert_eq!(default.origins(key), BTreeSet::from([Origin::Default]));

    fixture.yaml(
        "user/config.d/local.yaml",
        "auth:\n  clientAudienceAllowlist: {}\n",
    )?;
    let empty = store.snapshot("local", &empty_env, &[])?;
    assert_eq!(empty.get(key), Some(&json!({})));
    assert_eq!(empty.origins(key), BTreeSet::from([Origin::User]));

    fixture.yaml(
        "user/config.d/local.yaml",
        "auth:\n  clientAudienceAllowlist:\n    custom: [user-audience]\n",
    )?;
    fixture.yaml(
        ".ix/config.d/local.yaml",
        "auth:\n  clientAudienceAllowlist:\n    dashboard: [project-audience]\n",
    )?;
    let merged = store.snapshot("local", &empty_env, &[])?;
    assert_eq!(
        merged.get(key),
        Some(&json!({"custom": ["user-audience"], "dashboard": ["project-audience"]}))
    );
    assert_eq!(
        merged.origins("auth.clientAudienceAllowlist.custom"),
        BTreeSet::from([Origin::User])
    );
    assert_eq!(
        merged.origins("auth.clientAudienceAllowlist.dashboard"),
        BTreeSet::from([Origin::Project])
    );
    Ok(())
}

#[trace("FR-076-AC-3")]
#[test]
fn an_empty_or_null_edit_preserves_the_original_mapping() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let original = "# preserve these bytes\ntheme: dark\n";
    let path = fixture.yaml("user/config.yaml", original)?;
    let store = fixture.store(true)?;
    for value in ["", "null\n", "~\n"] {
        let error = store
            .edit("core", |staged| {
                fs::write(staged, value).expect("write a non-mapping editor result");
                Ok(())
            })
            .expect_err("an empty or null staged document cannot commit");
        assert_eq!(error.code(), ErrorCode::InvalidYaml);
        assert_eq!(fs::read_to_string(&path)?, original);
    }
    Ok(())
}

#[test]
#[trace("FR-126-AC-2", "FR-128-AC-1")]
fn a_map_entry_is_removed_only_at_its_expected_value() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let store = fixture.store(true)?;
    let path = fixture.yaml(
        "user/config.d/local.yaml",
        "tunnel:\n  autoStart: true\n  exposed:\n    docs: {}\n    blog:\n      hostname: blog.test.dev\n",
    )?;
    let check = |name: &str, expected: Option<&serde_json::Value>, remove: bool| {
        store.check_entry("local", "tunnel.exposed", name, expected, remove)
    };
    let before = fs::read_to_string(&path)?;
    let (docs, other) = (json!({"hostname": null}), json!({"hostname": "x.test.dev"}));
    for (name, expected) in [
        ("docs", Some(&other)),
        ("docs", None),
        ("gone", Some(&docs)),
    ] {
        assert_eq!(
            check(name, expected, true).err().map(|error| error.code()),
            Some(ErrorCode::EditConflict),
            "{name}"
        );
    }
    check("docs", Some(&docs), false)?;
    check("gone", None, true)?;
    assert_eq!(fs::read_to_string(&path)?, before);
    check("docs", Some(&docs), true)?;
    let snapshot = store.snapshot("local", &empty_env, &[])?;
    assert_eq!(
        snapshot.get("tunnel.exposed"),
        Some(&json!({"blog": {"hostname": "blog.test.dev"}}))
    );
    assert_eq!(snapshot.get("tunnel.autoStart"), Some(&json!(true)));
    Ok(())
}

#[cfg(unix)]
#[test]
#[trace("FR-126-AC-3")]
fn an_owner_file_is_replaced_as_a_whole_or_kept() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt as _;
    let fixture = Fixture::new()?;
    let path = fixture.path("user/state/record.json");
    let file = OwnerFile::new(path.clone());
    assert_eq!(file.read()?, None);
    assert!(!path.exists());
    file.update::<ConfigError>(|current| {
        assert_eq!(current, None);
        Ok(b"first".to_vec())
    })?;
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    let refused = file.update(|current| {
        assert_eq!(current.as_deref(), Some(b"first".as_slice()));
        Err(ConfigError::EditConflict(path.clone()))
    });
    assert!(refused.is_err());
    assert_eq!(file.read()?.as_deref(), Some(b"first".as_slice()));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
    assert!(file.read().is_err());
    Ok(())
}

/// Writes a file as another program does, at a later modification time.
fn other_program_writes(path: &Path, yaml: &str) -> std::io::Result<()> {
    let earlier = path
        .metadata()
        .and_then(|metadata| metadata.modified())
        .ok();
    write_private(path, yaml)?;
    let file = File::options().write(true).open(path)?;
    match earlier {
        Some(earlier) => file.set_modified(earlier + Duration::from_secs(2)),
        None => Ok(()),
    }
}

#[trace("FR-204-AC-4", "FR-204-AC-8", "FR-204-AC-9")]
#[test]
fn a_stored_true_is_doubtful_until_a_rust_edit_states_it() -> Result<(), Box<dyn Error>> {
    use CoercedSetting::{ExternalDomain, Telemetry, UpdateCheck};

    const NPM_CORE: &str = "telemetry:\n  enabled: true\nupdateCheck:\n  enabled: true\n";
    let fixture = Fixture::new()?;
    let store = fixture.store(true)?;
    let core = fixture.yaml("user/config.yaml", NPM_CORE)?;
    fixture.yaml(
        "user/config.d/local.yaml",
        "domain:\n  enableExternal: true\n",
    )?;
    assert_eq!(
        store.doubtful_settings(),
        [Telemetry, UpdateCheck, ExternalDomain]
    );
    assert!(!fixture.path("user/rust-state").exists());

    // An edit of another setting keeps the values and confirms nothing.
    store.set("core", "theme", "dark")?;
    store.set("core", "updateCheck", r#"{"intervalHours":12}"#)?;
    store.edit("core", |stage| {
        let edited = fs::read_to_string(stage).expect("staged settings") + "# comment\n";
        fs::write(stage, edited).expect("write the staged settings");
        Ok(())
    })?;
    store.set("local", "domain.external", "public.invalid")?;
    assert_eq!(
        store.doubtful_settings(),
        [Telemetry, UpdateCheck, ExternalDomain]
    );
    let snapshot = store.snapshot("local", &empty_env, &[])?;
    assert_eq!(snapshot.get("domain.enableExternal"), Some(&json!(true)));

    // Either value settles a setting, and later edits of other settings keep that.
    store.set("core", "telemetry.enabled", "true")?;
    store.set("core", "updateCheck.enabled", "false")?;
    store.set("local", "domain", r#"{"enableExternal":true}"#)?;
    store.set("core", "theme", "light")?;
    store.edit("core", |stage| {
        let edited = fs::read_to_string(stage).expect("staged settings") + "# comment\n";
        fs::write(stage, edited).expect("write the staged settings");
        Ok(())
    })?;
    assert_eq!(store.doubtful_settings(), []);

    // The npm serializer keeps settings but drops the Rust comment on replacement.
    let modified = core.metadata()?.modified()?;
    let replacement = fixture.yaml(
        "user/config.yaml.tmp",
        "# Managed by ix — `ix config edit` to modify safely.\n\
         theme: light\ntelemetry:\n  enabled: true\nupdateCheck:\n  enabled: false\n",
    )?;
    File::options()
        .write(true)
        .open(&replacement)?
        .set_modified(modified)?;
    fs::rename(replacement, &core)?;
    assert_eq!(core.metadata()?.modified()?, modified);
    assert_eq!(store.doubtful_settings(), [Telemetry]);
    store.set("core", "theme", "dark")?;
    assert_eq!(store.doubtful_settings(), [Telemetry]);
    Ok(())
}

#[trace("FR-204-AC-9")]
#[test]
fn a_true_that_rust_adds_is_confirmed() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let store = fixture.store(true)?;
    // The schema default is stored with the first setting.
    let core = store.set("core", "theme", "dark")?;
    assert!(fs::read_to_string(&core)?.contains("enabled: true"));
    assert_eq!(store.doubtful_settings(), []);

    store.edit("core", |stage| {
        fs::write(stage, "telemetry:\n  enabled: true\n").expect("write the staged settings");
        Ok(())
    })?;
    assert_eq!(store.doubtful_settings(), []);

    // The earlier values of an undecodable file are unknown.
    other_program_writes(&core, "telemetry: [\n")?;
    assert_eq!(store.doubtful_settings(), []);
    store.edit("core", |stage| {
        fs::write(stage, "telemetry:\n  enabled: true\n").expect("write the staged settings");
        Ok(())
    })?;
    assert_eq!(store.doubtful_settings(), [CoercedSetting::Telemetry]);
    Ok(())
}

#[trace("FR-204-AC-9", "FR-128-AC-1")]
#[test]
fn removing_a_map_entry_keeps_and_adds_no_confirmation() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let store = fixture.store(true)?;
    let yaml = "domain:\n  enableExternal: true\ntunnel:\n  exposed:\n    docs: {}\n    blog: {}\n";
    let path = fixture.yaml("user/config.d/local.yaml", yaml)?;
    let entry = json!({"hostname": null});
    let remove = |name| store.check_entry("local", "tunnel.exposed", name, Some(&entry), true);
    remove("docs")?;
    assert_eq!(store.doubtful_settings(), [CoercedSetting::ExternalDomain]);
    store.set("local", "domain.enableExternal", "true")?;
    remove("blog")?;
    assert_eq!(store.doubtful_settings(), []);
    let stored = fs::read_to_string(&path)?;
    other_program_writes(&path, &stored)?;
    assert_eq!(store.doubtful_settings(), [CoercedSetting::ExternalDomain]);
    Ok(())
}

#[trace("FR-076-AC-2")]
#[test]
fn an_unwritable_confirmation_record_keeps_the_earlier_file() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let store = fixture.store(true)?;
    let original = "telemetry:\n  enabled: false\n";
    let core = fixture.yaml("user/config.yaml", original)?;
    fixture.yaml("user/rust-state", "not a directory\n")?;
    store
        .set("core", "telemetry.enabled", "true")
        .expect_err("the confirmation cannot be recorded");
    assert_eq!(fs::read_to_string(&core)?, original);
    Ok(())
}
