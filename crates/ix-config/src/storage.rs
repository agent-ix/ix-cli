// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Legacy-compatible namespace locking, reads and atomic publication (FR-076).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ix_trace_rs::implements;
use serde_json::Value;
use tempfile::{Builder, NamedTempFile};

use crate::schema::Document;
use crate::snapshot::{set_path, unregistered};
use crate::{
    ConfigError, ConfigRoots, ConfigSnapshot, Environment, FlagOverride, Namespace, Origin,
};

/// Maximum number of bytes read from one namespace file.
pub const MAX_CONFIG_FILE_BYTES: u64 = 1024 * 1024;
const LOCK_DEADLINE: Duration = Duration::from_secs(5);
const LOCK_RETRY: Duration = Duration::from_millis(50);
const STALE_AGE: Duration = Duration::from_secs(30);
const MANAGED: &str = "# Managed by ix — `ix config edit` to modify safely.\n";

/// Store bound to a selected set of roots and namespace owners.
pub struct ConfigStore<'a> {
    roots: ConfigRoots,
    namespaces: &'a [Namespace],
}

impl<'a> ConfigStore<'a> {
    /// Bind storage to a registry. Duplicate namespace ownership is rejected.
    ///
    /// # Errors
    /// Returns an error if the namespace IDs are not unique.
    pub fn new(roots: ConfigRoots, namespaces: &'a [Namespace]) -> Result<Self, ConfigError> {
        let mut ids = std::collections::BTreeSet::new();
        if !namespaces.iter().all(|entry| ids.insert(entry.id())) {
            return Err(ConfigError::InvalidDeclaration("duplicate namespace ID"));
        }
        Ok(Self { roots, namespaces })
    }

    /// Roots shared by commands in this invocation.
    #[must_use]
    pub const fn roots(&self) -> &ConfigRoots {
        &self.roots
    }

    /// All admitted schemas in the invocation registry.
    #[must_use]
    pub const fn namespaces(&self) -> &[Namespace] {
        self.namespaces
    }

    /// Find the owner of a caller-supplied namespace name.
    ///
    /// # Errors
    /// Returns a typed error if the namespace is unregistered.
    pub fn namespace(&self, name: &str) -> Result<Namespace, ConfigError> {
        self.namespaces
            .iter()
            .find(|entry| entry.id().as_str() == name)
            .copied()
            .ok_or_else(|| {
                ConfigError::UnknownNamespace(
                    self.namespaces
                        .iter()
                        .map(|entry| entry.id().as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                )
            })
    }

    /// Read this invocation's resolved settings for a registered namespace.
    ///
    /// # Errors
    /// Returns an error for an unregistered namespace or inconsistent schema.
    pub fn snapshot(
        &self,
        name: &str,
        env: &impl Environment,
        flags: &[FlagOverride<'_>],
    ) -> Result<ConfigSnapshot, ConfigError> {
        let namespace = self.namespace(name)?;
        ConfigSnapshot::resolve(
            namespace,
            self.roots.user_file(namespace.id()),
            self.roots.project_file(namespace.id()),
            env,
            flags,
        )
    }

    /// Discover unowned files by name and retain each enabled layer's result.
    #[implements("FR-077-AC-3")]
    pub fn unregistered_files(
        &self,
    ) -> impl Iterator<Item = (Origin, Result<Vec<PathBuf>, ConfigError>)> + '_ {
        std::iter::once((self.roots.user(), Origin::User))
            .chain(self.roots.project().map(|root| (root, Origin::Project)))
            .map(|(root, origin)| (origin, unregistered(root, self.namespaces)))
    }

    /// Atomically update one field in the persistent user layer.
    ///
    /// # Errors
    /// Returns an error for unknown or invalid fields, unsafe or malformed files,
    /// a busy lock or unsuccessful publication. The prior file remains intact.
    #[implements(
        "FR-076-AC-1",
        "FR-076-AC-2",
        "FR-076-AC-4",
        "FR-051-AC-2",
        "FR-047-AC-3"
    )]
    pub fn set(&self, namespace: &str, key: &str, raw: &str) -> Result<PathBuf, ConfigError> {
        let namespace = self.namespace(namespace)?;
        let file = self.roots.user_file(namespace.id());
        let parts = key.split('.').collect::<Vec<_>>();
        let value = namespace.parse_edit(&parts, raw)?;
        ensure_parent(&file)?;
        let _lock = WriterLock::acquire(&file)?;
        let mut document = match read_document(&file)? {
            ConfigFile::Absent | ConfigFile::Empty => Document::new(),
            ConfigFile::Map(document) => document,
        };
        namespace.validate(document.clone())?;
        set_path(&mut document, &parts, value);
        let validated = namespace.validate(document)?;
        publish(&file, &encode(&file, &validated)?)?;
        Ok(file)
    }

    /// Check one entry of a map field in the persistent user layer, and optionally remove it.
    ///
    /// The comparison and the removal share one writer lock. `None` requires the entry to be
    /// absent and never writes.
    ///
    /// # Errors
    /// Returns an edit conflict when the locked entry differs from `expected`, and otherwise the
    /// same failures as [`ConfigStore::set`]. The prior file remains intact.
    #[implements("FR-126-AC-2", "FR-128-AC-1")]
    pub fn check_entry(
        &self,
        namespace: &str,
        map: &str,
        name: &str,
        expected: Option<&Value>,
        remove: bool,
    ) -> Result<(), ConfigError> {
        let namespace = self.namespace(namespace)?;
        let file = self.roots.user_file(namespace.id());
        ensure_parent(&file)?;
        let _lock = WriterLock::acquire(&file)?;
        let mut document = match read_document(&file)? {
            ConfigFile::Absent | ConfigFile::Empty => Document::new(),
            ConfigFile::Map(document) => document,
        };
        // Compare the value after schema defaults, the form in which callers observed it.
        let validated = namespace.validate(document.clone())?;
        if entries(&validated, map).and_then(|entries| entries.get(name)) != expected {
            return Err(ConfigError::EditConflict(file));
        }
        if expected.is_none() || !remove {
            return Ok(());
        }
        let mut current = Some(&mut document);
        for part in map.split('.') {
            current = current
                .and_then(|document| document.get_mut(part))
                .and_then(Value::as_object_mut);
        }
        if let Some(entries) = current {
            entries.remove(name);
        }
        namespace.validate(document.clone())?;
        publish(&file, &encode(&file, &document)?)
    }

    /// Run an explicit whole-file editing transaction.
    ///
    /// The callback sees a private staging path. Other writers can run while the
    /// callback is open. Commit requires the same user file bytes observed before
    /// the callback and a valid staged document.
    ///
    /// # Errors
    /// Returns a typed error for editor failure, invalid YAML or schema, a busy
    /// lock, a concurrent change or unsuccessful publication.
    #[implements("FR-076-AC-2", "FR-076-AC-3", "FR-051-AC-2", "FR-047-AC-3")]
    pub fn edit(
        &self,
        namespace: &str,
        editor: impl FnOnce(&Path) -> Result<(), ConfigError>,
    ) -> Result<PathBuf, ConfigError> {
        let namespace = self.namespace(namespace)?;
        let file = self.roots.user_file(namespace.id());
        ensure_parent(&file)?;
        let parent = file
            .parent()
            .ok_or(ConfigError::RootUnavailable("namespace"))?;
        let mut builder = Builder::new();
        builder.prefix(".ix-config-edit-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let workspace = builder
            .tempdir_in(parent)
            .map_err(|error| ConfigError::io("stage", &file, error))?;
        let filename = file
            .file_name()
            .ok_or(ConfigError::RootUnavailable("namespace"))?;
        let staged = workspace.path().join(filename);
        let original = {
            let _lock = WriterLock::acquire(&file)?;
            let original = read_bytes(&file)?;
            match &original {
                Some(bytes) => publish(&staged, bytes)?,
                None => publish(
                    &staged,
                    &encode(&file, &namespace.validate(Document::new())?)?,
                )?,
            }
            original
        };
        editor(&staged)?;
        let edited = read_bytes(&staged)?.ok_or(ConfigError::EditorFailed)?;
        let _lock = WriterLock::acquire(&file)?;
        if read_bytes(&file)? != original {
            return Err(ConfigError::EditConflict(file));
        }
        let document =
            decode(&file, &edited)?.ok_or_else(|| ConfigError::InvalidYaml(file.clone()))?;
        namespace.validate(document)?;
        publish(&file, &edited)?;
        Ok(file)
    }
}

/// Owner-only state document with the namespace lock, read and atomic publication rules.
pub struct OwnerFile(PathBuf);

impl OwnerFile {
    /// Select a document path. Nothing is read or created.
    #[must_use]
    pub const fn new(path: PathBuf) -> Self {
        Self(path)
    }

    /// Read the current bytes, or `None` when no document exists.
    ///
    /// # Errors
    /// Refuses a link, a special file, non-owner access, an oversized file or a read failure.
    pub fn read(&self) -> Result<Option<Vec<u8>>, ConfigError> {
        read_bytes(&self.0)
    }

    /// Replace the document under its writer lock.
    ///
    /// The callback receives the locked current bytes and returns the new contents. The
    /// replacement and its directory entry are synchronized before this returns.
    ///
    /// # Errors
    /// Returns the callback error, or a lock, read or publication failure. The earlier document
    /// remains in place unless only the directory synchronization failed.
    #[implements("FR-126-AC-3")]
    pub fn update<E: From<ConfigError>>(
        &self,
        change: impl FnOnce(Option<Vec<u8>>) -> Result<Vec<u8>, E>,
    ) -> Result<(), E> {
        ensure_parent(&self.0)?;
        let _lock = WriterLock::acquire(&self.0)?;
        let contents = change(self.read()?)?;
        if u64::try_from(contents.len()).map_or(true, |length| length > MAX_CONFIG_FILE_BYTES) {
            return Err(ConfigError::FileTooLarge(self.0.clone()).into());
        }
        publish(&self.0, &contents)?;
        sync_parent(&self.0)?;
        Ok(())
    }
}

#[cfg(unix)]
fn sync_parent(path: &Path) -> Result<(), ConfigError> {
    let parent = path
        .parent()
        .ok_or(ConfigError::RootUnavailable("namespace"))?;
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| ConfigError::io("synchronize", path, error))
}

#[cfg(not(unix))]
fn sync_parent(_path: &Path) -> Result<(), ConfigError> {
    Ok(())
}

pub(crate) enum ConfigFile {
    Absent,
    Empty,
    Map(Document),
}

pub(crate) fn read_document(path: &Path) -> Result<ConfigFile, ConfigError> {
    Ok(match read_bytes(path)? {
        None => ConfigFile::Absent,
        Some(bytes) => match decode(path, &bytes)? {
            None => ConfigFile::Empty,
            Some(document) => ConfigFile::Map(document),
        },
    })
}

fn entries<'a>(document: &'a Document, map: &str) -> Option<&'a Document> {
    map.split('.').try_fold(document, |document, part| {
        document.get(part).and_then(Value::as_object)
    })
}

fn decode(path: &Path, bytes: &[u8]) -> Result<Option<Document>, ConfigError> {
    let invalid = |_| ConfigError::InvalidYaml(path.into());
    yaml_serde::from_slice::<Option<yaml_serde::Mapping>>(bytes)
        .map_err(invalid)?
        .map(|mapping| yaml_serde::from_value(yaml_serde::Value::Mapping(mapping)))
        .transpose()
        .map_err(invalid)
}

fn encode(path: &Path, document: &Document) -> Result<Vec<u8>, ConfigError> {
    let yaml = yaml_serde::to_string(document)
        .map_err(|_| ConfigError::InvalidDeclaration("YAML serialization"))?;
    let contents = format!("{MANAGED}{yaml}").into_bytes();
    if u64::try_from(contents.len()).map_or(true, |length| length > MAX_CONFIG_FILE_BYTES) {
        return Err(ConfigError::FileTooLarge(path.into()));
    }
    Ok(contents)
}

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, ConfigError> {
    let Some(file) = open_regular(path)? else {
        return Ok(None);
    };
    let metadata = file
        .metadata()
        .map_err(|error| ConfigError::io("inspect", path, error))?;
    if !metadata.is_file() {
        return Err(ConfigError::UnsafeFile(path.into()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(ConfigError::UnsafePermissions(path.into()));
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| ConfigError::io("read", path, error))?;
    if u64::try_from(bytes.len()).map_or(true, |length| length > MAX_CONFIG_FILE_BYTES) {
        return Err(ConfigError::FileTooLarge(path.into()));
    }
    Ok(Some(bytes))
}

#[cfg(unix)]
fn open_regular(path: &Path) -> Result<Option<File>, ConfigError> {
    use rustix::fs::{Mode, OFlags, open};
    use rustix::io::Errno;

    match open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(file) => Ok(Some(File::from(file))),
        Err(Errno::NOENT) => Ok(None),
        Err(Errno::LOOP) => Err(ConfigError::UnsafeFile(path.into())),
        Err(error) => Err(ConfigError::io("open", path, error.into())),
    }
}

#[cfg(not(unix))]
fn open_regular(path: &Path) -> Result<Option<File>, ConfigError> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => File::open(path)
            .map(Some)
            .map_err(|error| ConfigError::io("open", path, error)),
        Ok(_) => Err(ConfigError::UnsafeFile(path.into())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ConfigError::io("open", path, error)),
    }
}

fn ensure_parent(path: &Path) -> Result<(), ConfigError> {
    let parent = path
        .parent()
        .ok_or(ConfigError::RootUnavailable("namespace"))?;
    let mut options = fs::DirBuilder::new();
    options.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        options.mode(0o700);
    }
    options
        .create(parent)
        .map_err(|error| ConfigError::io("create parent directory for", path, error))
}

fn temp_file(path: &Path) -> Result<NamedTempFile, ConfigError> {
    let parent = path
        .parent()
        .ok_or(ConfigError::RootUnavailable("namespace"))?;
    Builder::new()
        .prefix(".ix-config-")
        .suffix(".yaml")
        .tempfile_in(parent)
        .map_err(|error| ConfigError::io("stage", path, error))
}

fn publish(path: &Path, contents: &[u8]) -> Result<(), ConfigError> {
    publish_with(path, contents, |staged, destination| {
        staged
            .persist(destination)
            .map(drop)
            .map_err(|error| error.error)
    })
}

#[implements("FR-076-AC-2")]
fn publish_with(
    path: &Path,
    contents: &[u8],
    replace: impl FnOnce(NamedTempFile, &Path) -> io::Result<()>,
) -> Result<(), ConfigError> {
    let mut staged = temp_file(path)?;
    staged
        .write_all(contents)
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|error| ConfigError::io("write", path, error))?;
    replace(staged, path).map_err(|error| ConfigError::io("replace", path, error))
}

struct WriterLock(PathBuf);

impl WriterLock {
    fn acquire(file: &Path) -> Result<Self, ConfigError> {
        let mut lock = file.as_os_str().to_owned();
        lock.push(".lock");
        let path = PathBuf::from(lock);
        let start = Instant::now();
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        loop {
            match options.open(&path) {
                Ok(mut file) => {
                    let acquired = Self(path);
                    writeln!(file, "{}", std::process::id())
                        .map_err(|error| ConfigError::io("write lock for", &acquired.0, error))?;
                    return Ok(acquired);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    if start.elapsed() >= LOCK_DEADLINE {
                        return Err(ConfigError::LockTimeout(path));
                    }
                    if !reclaim_stale(&path) {
                        std::thread::sleep(LOCK_RETRY);
                    }
                }
                Err(error) => return Err(ConfigError::io("lock", file, error)),
            }
        }
    }
}

impl Drop for WriterLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn reclaim_stale(path: &Path) -> bool {
    let Ok(metadata) = path.symlink_metadata() else {
        return false;
    };
    let old_enough = metadata
        .modified()
        .ok()
        .and_then(|time| time.elapsed().ok())
        .is_some_and(|elapsed| elapsed >= STALE_AGE);
    if !metadata.is_file() || !old_enough {
        return false;
    }
    let Ok(Some(file)) = open_regular(path) else {
        return false;
    };
    // Serialize reclaimers on the observed inode while keeping the npm lock format.
    if file.try_lock().is_err()
        || !file
            .metadata()
            .is_ok_and(|file| same_lock(&metadata, &file))
    {
        return false;
    }
    let mut bytes = String::new();
    let owner = (&file)
        .take(64)
        .read_to_string(&mut bytes)
        .ok()
        .and_then(|_| bytes.trim().parse::<i32>().ok())
        .filter(|pid| *pid > 0);
    if owner.is_some_and(process_exists) {
        return false;
    }
    let Ok(current) = path.symlink_metadata() else {
        return false;
    };
    same_lock(&metadata, &current) && fs::remove_file(path).is_ok()
}

#[cfg(unix)]
fn same_lock(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    before.dev() == after.dev() && before.ino() == after.ino()
}

#[cfg(not(unix))]
fn same_lock(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    before.created().ok() == after.created().ok() && before.modified().ok() == after.modified().ok()
}

#[cfg(unix)]
fn process_exists(pid: i32) -> bool {
    use rustix::io::Errno;
    use rustix::process::{Pid, test_kill_process};
    Pid::from_raw(pid).is_some_and(|pid| test_kill_process(pid) != Err(Errno::SRCH))
}

#[cfg(not(unix))]
fn process_exists(_pid: i32) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::io;

    use ix_trace_rs::trace;

    use super::{ConfigError, publish_with};

    #[trace("FR-076-AC-2")]
    #[test]
    fn failed_replacement_keeps_the_authoritative_yaml() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let destination = directory.path().join("config.yaml");
        let original = b"# previous version\ntheme: light\n";
        let replacement = b"theme: dark\n";
        fs::write(&destination, original)?;
        let result = publish_with(&destination, replacement, |staged, path| {
            assert_eq!(path, destination);
            assert_eq!(staged.path().parent(), destination.parent());
            assert_eq!(fs::read(staged.path())?, replacement);
            assert_eq!(fs::read(path)?, original);
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert!(
            matches!(result, Err(ConfigError::Io { operation: "replace", source, .. })
            if source.kind() == io::ErrorKind::PermissionDenied)
        );
        assert_eq!(fs::read(&destination)?, original);
        assert_eq!(directory.path().read_dir()?.count(), 1);
        Ok(())
    }
}
