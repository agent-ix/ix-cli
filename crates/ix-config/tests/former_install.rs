// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Former npm installations and the authority of revision-bound Rust state.
//!
//! Synthetic YAML from the published `@agent-ix/ix@0.10.3` contracts at tag
//! `v0.10.3`, `apps/ix/src/core-plugin.ts` and `packages/local/src/schema.ts`.
//! The boolean inputs model the writer cases in `tests/compatibility/replay.rs`.
//! All roots are disposable. An earlier Rust record is derived from the live
//! store writer so the test changes only its version or binding, never a token.

#![forbid(unsafe_code)]

use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;

#[cfg(unix)]
use ix_config::OwnerFile;
use ix_config::{
    CORE, CoercedSetting, ConfigError, ConfigRoots, ConfigStore, LOCAL, Namespace, STATE_DIRECTORY,
    confirmation_record, telemetry_opt_in,
};
use ix_trace_rs::trace;
use serde_json::{Value, json};

type Test = Result<(), Box<dyn Error>>;

fn empty(_: &str) -> Option<OsString> {
    None
}

fn store(path: &Path) -> Result<ConfigStore<'static>, ConfigError> {
    static SCHEMAS: [Namespace; 2] = [CORE, LOCAL];
    let roots = ConfigRoots::resolve(path, Some(OsStr::new("user")), true, &empty)?;
    ConfigStore::new(roots, &SCHEMAS)
}

fn seed(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    fs::create_dir_all(path.parent().ok_or(std::io::ErrorKind::InvalidInput)?)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    std::io::Write::write_all(&mut options.open(path)?, contents)
}

#[test]
#[trace("FR-075-AC-4", "FR-076-AC-4", "FR-204-AC-4", "FR-204-AC-9")]
fn npm_settings_survive_a_user_edit_without_implicit_approval() -> Test {
    let home = tempfile::tempdir()?;
    let store = store(home.path())?;
    let user = store.roots().user();
    let core = user.join("config.yaml");
    let local = user.join("config.d/local.yaml");
    let installed = b"theme: dark\nauth:\n  hosts:\n    dev:\n      host: api.example.test\n      expiresAt: 1760000000000\ntelemetry: {enabled: true}\nupdateCheck: {enabled: true}\n";
    let prior = b"domain:\n  enableExternal: true\n  external: public.example.test\n";
    seed(&core, installed)?;
    seed(&local, prior)?;
    let snapshot = store.snapshot("core", &empty, &[])?;
    assert_eq!(
        snapshot.get("auth.hosts.dev.host"),
        Some(&json!("api.example.test"))
    );
    assert_eq!(
        snapshot.get("auth.hosts.dev.expiresAt"),
        Some(&json!(1_760_000_000_000_u64))
    );
    assert_eq!(store.doubtful_settings(), CoercedSetting::ALL);
    assert_eq!(fs::read(&core)?, installed);
    assert!(!user.join(STATE_DIRECTORY).exists());
    store.set("core", "theme", "light")?;
    assert_eq!(store.doubtful_settings(), CoercedSetting::ALL);
    let updated = store.snapshot("core", &empty, &[])?;
    assert_eq!(updated.get("auth.hosts"), snapshot.get("auth.hosts"));
    assert_eq!(updated.get("theme"), Some(&json!("light")));
    assert_eq!(fs::read(local)?, prior);
    Ok(())
}

#[test]
#[trace("FR-204-AC-8", "FR-204-AC-9", "FR-087-AC-2")]
fn a_foreign_confirmation_version_never_grants_consent() -> Test {
    let home = tempfile::tempdir()?;
    let store = store(home.path())?;
    let path = store.set("core", "telemetry.enabled", "true")?;
    let record = store
        .roots()
        .user()
        .join(STATE_DIRECTORY)
        .join(confirmation_record(CORE.id()));
    let settings = fs::read(&path)?;
    let modified = path.metadata()?.modified()?;
    let mut proof: Value = serde_json::from_slice(&fs::read(&record)?)?;
    assert_eq!(proof.get("version"), Some(&json!(2)));
    assert!(telemetry_opt_in(&settings, modified, &fs::read(&record)?));
    for version in [1, 3] {
        *proof.get_mut("version").ok_or("missing record version")? = json!(version);
        let earlier = serde_json::to_vec(&proof)?;
        fs::write(&record, &earlier)?;
        assert!(!telemetry_opt_in(&settings, modified, &earlier));
        assert!(
            store
                .doubtful_settings()
                .contains(&CoercedSetting::Telemetry)
        );
        assert_eq!(fs::read(&record)?, earlier);
        assert_eq!(fs::read(&path)?, settings);
    }
    Ok(())
}

#[cfg(unix)]
#[test]
#[trace("FR-183-AC-1", "FR-126-AC-3")]
fn a_linked_state_directory_cannot_supply_approval_or_receive_a_write() -> Test {
    use std::os::unix::fs::symlink;
    let home = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let source = outside.path().join("routing-profile.yaml");
    seed(&source, b"version: 1\n")?;
    symlink(outside.path(), home.path().join("tunnel"))?;
    let authority = OwnerFile::new(home.path().join("tunnel/routing-profile.yaml"));
    assert!(matches!(authority.read(), Err(ConfigError::UnsafeFile(_))));
    let state = OwnerFile::new(home.path().join("tunnel/state.json"));
    let refused = state.update::<ConfigError>(|_| Ok(b"unapproved".to_vec()));
    assert!(matches!(refused, Err(ConfigError::UnsafeFile(_))));
    assert_eq!(fs::read(&source)?, b"version: 1\n");
    assert_eq!(outside.path().read_dir()?.count(), 1);
    Ok(())
}

#[cfg(unix)]
#[test]
#[trace("FR-183-AC-1", "FR-126-AC-3")]
fn a_second_name_is_never_an_independent_owner_record() -> Test {
    let home = tempfile::tempdir()?;
    let original = home.path().join("original");
    let linked = home.path().join("approval");
    seed(&original, b"existing")?;
    fs::hard_link(&original, &linked)?;
    let authority = OwnerFile::new(linked.clone());
    assert!(matches!(
        authority.read(),
        Err(ConfigError::UnsafePermissions(_))
    ));
    assert!(
        authority
            .update::<ConfigError>(|_| Ok(b"new".to_vec()))
            .is_err()
    );
    assert_eq!(fs::read(&original)?, b"existing");
    assert_eq!(fs::read(&linked)?, b"existing");
    Ok(())
}

#[cfg(unix)]
#[test]
#[trace("FR-204-AC-9", "FR-076-AC-2")]
fn redirected_confirmation_cannot_grant_or_replace_settings() -> Test {
    use std::os::unix::fs::symlink;
    let home = tempfile::tempdir()?;
    let store = store(home.path())?;
    let path = store.set("core", "telemetry.enabled", "true")?;
    let state = store.roots().user().join(STATE_DIRECTORY);
    let displaced = home.path().join("displaced");
    fs::rename(&state, &displaced)?;
    symlink(&displaced, &state)?;
    let record = displaced.join(confirmation_record(CORE.id()));
    let before = (fs::read(&path)?, fs::read(&record)?);
    // The first Rust write also populated the update-check schema default.
    assert_eq!(
        store.doubtful_settings(),
        [CoercedSetting::Telemetry, CoercedSetting::UpdateCheck]
    );
    assert!(matches!(
        store.set("core", "theme", "dark"),
        Err(ConfigError::UnsafeFile(_))
    ));
    assert_eq!((fs::read(path)?, fs::read(record)?), before);
    Ok(())
}

#[cfg(unix)]
#[test]
#[trace("FR-075-AC-3", "FR-076-AC-4", "FR-126-AC-3")]
fn a_selected_root_alias_stops_at_its_own_namespace_boundary() -> Test {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir()?;
    let user = home.path().join("user");
    let chosen = home.path().join("chosen");
    let outside = home.path().join("elsewhere");
    fs::create_dir(&chosen)?;
    symlink(&chosen, &user)?;
    let source = outside.join("local.yaml");
    let original = b"domain:\n  external: unexpected.example.test\n";
    seed(&source, original)?;
    symlink(&outside, user.join("config.d"))?;
    let store = store(home.path())?;
    store.set("core", "theme", "light")?;
    assert!(chosen.join("config.yaml").is_file());
    let snapshot = store.snapshot("local", &empty, &[])?;
    assert_eq!(snapshot.get("domain.external"), Some(&Value::Null));
    assert!(matches!(
        store.set("local", "domain.external", "overwritten.example.test"),
        Err(ConfigError::UnsafeFile(_))
    ));
    assert_eq!(fs::read(source)?, original);
    assert_eq!(outside.read_dir()?.count(), 1);
    Ok(())
}

#[cfg(unix)]
#[test]
#[trace("FR-076-AC-1", "FR-126-AC-3")]
fn a_replacement_npm_lock_blocks_commit_and_is_never_released_by_the_old_writer() -> Test {
    let home = tempfile::tempdir()?;
    let path = home.path().join("state.json");
    let lock = home.path().join("state.json.lock");
    let successor = home.path().join("successor");
    seed(&path, b"original")?;
    seed(&successor, b"12345\n")?;
    let writer = OwnerFile::new(path.clone());
    let result = writer.update::<ConfigError>(|_| {
        fs::rename(&successor, &lock).map_err(|_| ConfigError::EditConflict(lock.clone()))?;
        Ok(b"obsolete".to_vec())
    });
    assert!(matches!(result, Err(ConfigError::EditConflict(ref failed)) if *failed == path));
    assert_eq!(fs::read(lock)?, b"12345\n");
    assert_eq!(fs::read(path)?, b"original");
    Ok(())
}
