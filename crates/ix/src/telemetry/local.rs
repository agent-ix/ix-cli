// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Effective-owner checks and atomic local publication (FR-087, FR-089).

#[cfg_attr(target_os = "linux", path = "local/linux.rs")]
#[cfg_attr(target_os = "macos", path = "local/macos.rs")]
mod platform;

use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use ix_config::{
    CORE, MAX_CONFIG_FILE_BYTES, STATE_DIRECTORY, confirmation_record, telemetry_opt_in,
};
use ix_telemetry::{ExportError, Exporter, OperationEvent};
use ix_trace_rs::implements;
use rustix::fd::OwnedFd;
use rustix::fs::{self, AtFlags, FileType, FlockOperation, Mode, OFlags, Stat};
use rustix::io::Errno;
use rustix::process::geteuid;

use super::Window;

const USER_DIRECTORY: Mode = Mode::from_bits_truncate(0o700);
const USER_FILE: Mode = Mode::from_bits_truncate(0o600);
const SAFE_OPEN: OFlags = OFlags::NOFOLLOW
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);
const DIRECTORY: OFlags = SAFE_OPEN.union(OFlags::DIRECTORY).union(OFlags::RDONLY);
const PUBLISHED: &str = "operation.json";
const PENDING: &str = "operation.pending";
const LOCK: &str = "operation.lock";
const MAX_EVENT_BYTES: usize = 256;

pub(super) fn exporter(
    root: Option<PathBuf>,
    window: Window,
) -> Result<Box<dyn Exporter>, ExportError> {
    Ok(Box::new(LocalExporter::new(
        root.ok_or(ExportError::Unavailable)?,
        window,
    )))
}

#[implements("FR-087-AC-2", "FR-087-AC-4", "FR-204-AC-4", "FR-204-AC-8")]
pub(crate) fn file_opt_in(path: &Path) -> bool {
    let read = || {
        let root = root(path, false)?;
        let settings_name = "config.yaml".as_ref();
        let (settings, settings_before) =
            verified_file(&root, settings_name, OFlags::RDONLY, false)?.ok_or(Errno::NOENT)?;
        let settings = File::from(settings);
        let modified = settings
            .metadata()
            .and_then(|metadata| metadata.modified())
            .map_err(|_| Errno::IO)?;
        let state = open_directory(&root, STATE_DIRECTORY.as_ref(), false)?;
        let record_name = confirmation_record(CORE.id());
        let record_name = record_name.as_ref();
        let (record, record_before) =
            verified_file(&state, record_name, OFlags::RDONLY, true)?.ok_or(Errno::NOENT)?;
        let record = File::from(record);
        let settings_bytes = contents(&settings)?;
        let record_bytes = contents(&record)?;
        Ok::<_, Errno>(
            unchanged(&state, record_name, &record, &record_before)?
                && unchanged(&root, settings_name, &settings, &settings_before)?
                && telemetry_opt_in(&settings_bytes, modified, &record_bytes),
        )
    };
    read().unwrap_or(false)
}

fn unchanged(
    parent: &OwnedFd,
    name: &OsStr,
    file: &File,
    before: &Stat,
) -> rustix::io::Result<bool> {
    let named = fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let opened = fs::fstat(file)?;
    Ok(same_revision(before, &named) && same_revision(before, &opened))
}

fn same_revision(before: &Stat, after: &Stat) -> bool {
    before.st_dev == after.st_dev
        && before.st_ino == after.st_ino
        && before.st_nlink == after.st_nlink
        && before.st_uid == after.st_uid
        && before.st_gid == after.st_gid
        && before.st_mode == after.st_mode
        && before.st_size == after.st_size
        && before.st_mtime == after.st_mtime
        && before.st_mtime_nsec == after.st_mtime_nsec
        && before.st_ctime == after.st_ctime
        && before.st_ctime_nsec == after.st_ctime_nsec
}

fn contents(file: &File) -> rustix::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Errno::IO)?;
    if u64::try_from(bytes.len()).is_ok_and(|size| size <= MAX_CONFIG_FILE_BYTES) {
        Ok(bytes)
    } else {
        Err(Errno::FBIG)
    }
}

pub(super) struct LocalExporter {
    root: PathBuf,
    window: Window,
}

impl LocalExporter {
    pub(super) fn new(root: PathBuf, window: Window) -> Self {
        Self { root, window }
    }

    #[implements("FR-089-AC-3", "FR-089-AC-5", "FR-089-AC-6")]
    pub(super) fn publish(
        &self,
        event: &OperationEvent,
        before_rename: impl FnOnce() -> Result<(), ExportError>,
    ) -> Result<(), ExportError> {
        let bytes = serde_json::to_vec(event).map_err(|_| ExportError::WriteFailed)?;
        if bytes.len() > MAX_EVENT_BYTES {
            return Err(ExportError::WriteFailed);
        }
        self.window.check()?;
        let root = root(&self.root, true).map_err(|_| ExportError::Unavailable)?;
        let directory = open_directory(&root, "telemetry".as_ref(), true)
            .map_err(|_| ExportError::Unavailable)?;
        let metadata = fs::fstat(&directory).map_err(|_| ExportError::Unavailable)?;
        if metadata.st_uid != geteuid().as_raw() || metadata.st_mode & 0o7777 != 0o700 {
            return Err(ExportError::Unavailable);
        }
        let _lock = lock(&directory)?;
        existing_file(&directory, PUBLISHED, OFlags::RDONLY, true)
            .map_err(|_| ExportError::Unavailable)?;
        if existing_file(&directory, PENDING, OFlags::RDONLY, true)
            .map_err(|_| ExportError::Unavailable)?
            .is_some()
        {
            fs::unlinkat(&directory, PENDING, AtFlags::empty())
                .map_err(|_| ExportError::WriteFailed)?;
        }
        self.window.check()?;
        let mut staging =
            File::from(create_file(&directory, PENDING).map_err(|_| ExportError::WriteFailed)?);
        let result = staging.write_all(&bytes).and_then(|()| staging.sync_data());
        drop(staging);
        let publish = || {
            result.map_err(|_| ExportError::WriteFailed)?;
            before_rename()?;
            self.window.check()?;
            fs::renameat(&directory, PENDING, &directory, PUBLISHED)
                .map_err(|_| ExportError::WriteFailed)
        };
        let result = publish();
        if result.is_err() {
            let _ = fs::unlinkat(&directory, PENDING, AtFlags::empty());
        }
        result
    }
}

impl Exporter for LocalExporter {
    #[implements("FR-089-AC-3", "FR-089-AC-4")]
    fn export(&self, event: &OperationEvent) -> Result<(), ExportError> {
        self.publish(event, || Ok(()))
    }
}

fn root(path: &Path, create: bool) -> rustix::io::Result<OwnedFd> {
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) || parts.clone().next().is_none() {
        return Err(Errno::INVAL);
    }
    let mut current = fs::open("/", DIRECTORY, Mode::empty())?;
    verify_directory(&current)?;
    for component in parts {
        let Component::Normal(name) = component else {
            return Err(Errno::INVAL);
        };
        current = open_directory(&current, name, create)?;
    }
    let stat = fs::fstat(&current)?;
    if stat.st_uid != geteuid().as_raw() || stat.st_mode & 0o022 != 0 {
        return Err(Errno::ACCESS);
    }
    Ok(current)
}

fn open_directory(parent: &OwnedFd, name: &OsStr, create: bool) -> rustix::io::Result<OwnedFd> {
    let child = match fs::openat(parent, name, DIRECTORY, Mode::empty()) {
        Err(Errno::NOENT) if create => {
            match fs::mkdirat(parent, name, USER_DIRECTORY) {
                Ok(()) | Err(Errno::EXIST) => (),
                Err(error) => return Err(error),
            }
            fs::openat(parent, name, DIRECTORY, Mode::empty())?
        }
        result => result?,
    };
    verify_directory(&child)?;
    Ok(child)
}

fn verify_directory(fd: &OwnedFd) -> rustix::io::Result<()> {
    let stat = fs::fstat(fd)?;
    if (stat.st_uid != 0 && stat.st_uid != geteuid().as_raw())
        || (stat.st_mode & 0o022 != 0 && stat.st_mode & 0o1000 == 0)
    {
        return Err(Errno::ACCESS);
    }
    platform::verify_directory(fd)
}

fn verify_file(stat: &Stat, exact_mode: bool) -> rustix::io::Result<()> {
    let mode = stat.st_mode & 0o7777;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || stat.st_nlink != 1
        || stat.st_uid != geteuid().as_raw()
        || mode & !0o600 != 0
        || (exact_mode && mode != 0o600)
    {
        return Err(Errno::ACCESS);
    }
    Ok(())
}

fn existing_file(
    parent: &OwnedFd,
    name: &str,
    access: OFlags,
    exact_mode: bool,
) -> rustix::io::Result<Option<OwnedFd>> {
    let Some((file, _)) = verified_file(parent, name.as_ref(), access, exact_mode)? else {
        return Ok(None);
    };
    verify_file(&fs::fstat(&file)?, exact_mode)?;
    Ok(Some(file))
}

fn verified_file(
    parent: &OwnedFd,
    name: &OsStr,
    access: OFlags,
    exact_mode: bool,
) -> rustix::io::Result<Option<(OwnedFd, Stat)>> {
    match fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => verify_file(&stat, exact_mode)?,
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error),
    }
    let fd = fs::openat(parent, name, SAFE_OPEN | access, Mode::empty())?;
    let stat = fs::fstat(&fd)?;
    verify_file(&stat, exact_mode)?;
    platform::verify_file(&fd)?;
    Ok(Some((fd, stat)))
}

fn create_file(parent: &OwnedFd, name: &str) -> rustix::io::Result<OwnedFd> {
    let fd = fs::openat(
        parent,
        name,
        SAFE_OPEN | OFlags::RDWR | OFlags::CREATE | OFlags::EXCL,
        USER_FILE,
    )?;
    let result = (|| {
        platform::verify_file(&fd)?;
        verify_file(&fs::fstat(&fd)?, false)?;
        fs::fchmod(&fd, USER_FILE)?;
        verify_file(&fs::fstat(&fd)?, true)
    })();
    if result.is_err()
        && let (Ok(open), Ok(named)) = (
            fs::fstat(&fd),
            fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW),
        )
        && open.st_dev == named.st_dev
        && open.st_ino == named.st_ino
    {
        let _ = fs::unlinkat(parent, name, AtFlags::empty());
    }
    result?;
    Ok(fd)
}

/// Writer authority over the telemetry directory.
///
/// A child process copies the descriptor until it starts its own program. Unlocking
/// releases every copy, so a finished writer never blocks the next one.
struct WriterLock(OwnedFd);

impl Drop for WriterLock {
    #[implements("FR-089-AC-3")]
    fn drop(&mut self) {
        let _ = fs::flock(&self.0, FlockOperation::Unlock);
    }
}

fn lock(parent: &OwnedFd) -> Result<WriterLock, ExportError> {
    let fd = match existing_file(parent, LOCK, OFlags::RDWR, true) {
        Ok(Some(fd)) => fd,
        Ok(None) => match create_file(parent, LOCK) {
            Ok(fd) => fd,
            Err(Errno::EXIST) => return Err(ExportError::Busy),
            Err(_) => return Err(ExportError::Unavailable),
        },
        Err(_) => return Err(ExportError::Unavailable),
    };
    fs::flock(&fd, FlockOperation::NonBlockingLockExclusive).map_err(|error| {
        if error == Errno::WOULDBLOCK {
            ExportError::Busy
        } else {
            ExportError::Unavailable
        }
    })?;
    Ok(WriterLock(fd))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use ix_cli_kit::Outcome;
    use ix_telemetry::{Consent, Measurement, Operation};
    use ix_trace_rs::trace;

    use super::*;

    fn observation(operation: Operation) -> OperationEvent {
        Measurement::start(operation, Consent::Enabled)
            .expect("consented measurement")
            .finish(Outcome::Ok)
            .admit(Consent::Enabled)
            .expect("authorized export")
    }

    #[test]
    #[trace("FR-087-AC-4")]
    fn alternate_owner_fails_metadata_admission() -> std::io::Result<()> {
        let file = tempfile::NamedTempFile::new_in("/tmp")?;
        let mut metadata = fs::fstat(file.as_file())?;
        assert_eq!(verify_file(&metadata, false), Ok(()));
        metadata.st_uid = u32::from(geteuid().as_raw() == 0);
        assert_eq!(verify_file(&metadata, false), Err(Errno::ACCESS));
        Ok(())
    }

    #[test]
    #[trace("FR-087-AC-2", "FR-204-AC-8")]
    fn a_change_while_reading_protected_settings_invalidates_the_observation() -> std::io::Result<()>
    {
        let temporary = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let root_path = temporary.path().canonicalize()?;
        let directory = root(&root_path, false)?;
        let name = "config.yaml";
        let mut writer = File::from(create_file(&directory, name)?);
        writer.write_all(b"telemetry: { enabled: true }\n")?;
        let modified = writer.metadata()?.modified()?;
        let (opened, before) = verified_file(&directory, name.as_ref(), OFlags::RDONLY, false)?
            .expect("protected settings fixture");
        let opened = File::from(opened);
        assert!(unchanged(&directory, name.as_ref(), &opened, &before)?);

        writer.write_all(b"# edit after the reader opened the file\n")?;
        writer.set_modified(modified)?;
        assert_eq!(opened.metadata()?.modified()?, modified);
        assert!(!unchanged(&directory, name.as_ref(), &opened, &before)?);
        Ok(())
    }

    #[test]
    #[trace("FR-089-AC-3")]
    fn a_finished_writer_releases_copies_of_its_lock() -> std::io::Result<()> {
        let temporary = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let directory = root(&temporary.path().canonicalize()?, false)?;
        let first = lock(&directory).expect("first writer");
        let inherited = first.0.try_clone()?;
        assert!(matches!(lock(&directory), Err(ExportError::Busy)));
        drop(first);
        assert!(lock(&directory).is_ok());
        drop(inherited);
        Ok(())
    }

    #[test]
    #[trace("FR-089-AC-3")]
    fn contending_and_failed_writers_preserve_the_published_snapshot() -> std::io::Result<()> {
        let temporary = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let root = temporary.path().canonicalize()?.join("ix");
        let sink = LocalExporter::new(
            root.clone(),
            Window::until(Instant::now() + Duration::from_secs(5)),
        );
        sink.export(&observation(Operation::Config))
            .expect("initial event");
        let record = root.join("telemetry/operation.json");
        let snapshot = std::fs::read(&record)?;
        assert_eq!(
            sink.publish(&observation(Operation::Secrets), || Err(
                ExportError::WriteFailed
            )),
            Err(ExportError::WriteFailed)
        );
        assert_eq!(std::fs::read(&record)?, snapshot);

        thread::scope(|scope| {
            let (started, notified) = mpsc::channel();
            let (release, unlocked) = mpsc::channel();
            let first = scope.spawn(|| {
                sink.publish(&observation(Operation::MarketplaceIndex), move || {
                    started.send(()).map_err(|_| ExportError::WriteFailed)?;
                    unlocked.recv().map_err(|_| ExportError::WriteFailed)
                })
            });
            notified
                .recv_timeout(Duration::from_secs(3))
                .expect("writer holds lock before publication");
            let contention = sink.export(&observation(Operation::Secrets));
            let observed = std::fs::read(&record);
            release.send(()).expect("release first writer");
            first
                .join()
                .expect("writer thread")
                .expect("publish first event");
            assert_eq!(contention, Err(ExportError::Busy));
            assert_eq!(observed.expect("read prior complete record"), snapshot);
        });
        let event: serde_json::Value = serde_json::from_slice(&std::fs::read(&record)?)?;
        assert_eq!(
            event.get("operation").and_then(serde_json::Value::as_str),
            Some("marketplace_index")
        );
        assert!(!root.join("telemetry/operation.pending").exists());
        Ok(())
    }
}

#[cfg(test)]
#[path = "local/creation_tests.rs"]
mod creation_tests;
