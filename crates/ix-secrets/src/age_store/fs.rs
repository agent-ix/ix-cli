// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Handle-relative filesystem access for credential directories and files.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path};
use std::thread;
use std::time::{Duration, Instant};

use ix_trace_rs::implements;
use rustix::fd::OwnedFd;
use rustix::fs::{self, AtFlags, Dir, FileType, FlockOperation, IFlags, Mode, OFlags, RenameFlags};
use rustix::io::Errno;
use rustix::process::geteuid;

use crate::{SecretsError, SecretsErrorCode as Code};

pub(super) const MAX_NAMESPACES: usize = 1024;
const DIR_MODE: Mode = Mode::from_bits_truncate(0o700);
const FILE_MODE: Mode = Mode::from_bits_truncate(0o600);
const NOFOLLOW: OFlags = OFlags::NOFOLLOW.union(OFlags::CLOEXEC);
const FS_CASEFOLD_FL: u32 = 0x4000_0000;
const EXT_SUPER_MAGIC: u32 = 0xef53;
const F2FS_SUPER_MAGIC: u32 = 0xf2f5_2010;
const XFS_SUPER_MAGIC: u32 = 0x5846_5342;
const BTRFS_SUPER_MAGIC: u32 = 0x9123_683e;
const TMPFS_MAGIC: u32 = 0x0102_1994;
const OVERLAYFS_SUPER_MAGIC: u32 = 0x794c_7630;

#[implements("FR-080-AC-6")]
pub(super) fn root(path: &Path, create: bool) -> Result<Option<OwnedFd>, SecretsError> {
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) || parts.clone().next().is_none() {
        return Err(Code::AgeAlias.into());
    }
    let mut prior_is_state = false;
    for part in parts.clone() {
        let Component::Normal(name) = part else {
            return Err(Code::AgeAlias.into());
        };
        if prior_is_state && name.as_encoded_bytes().eq_ignore_ascii_case(b"age") {
            return Err(Code::AgeAlias.into());
        }
        prior_is_state = name.as_encoded_bytes().eq_ignore_ascii_case(b"rust-state");
    }

    let mut handle = fs::open(
        "/",
        OFlags::RDONLY | OFlags::DIRECTORY | NOFOLLOW,
        Mode::empty(),
    )
    .map_err(|error| read_error(error, Code::AgeReadFailed))?;
    require_case_sensitive_directory(&handle)?;
    for part in parts {
        let name = part.as_os_str();
        if let Some(child) = directory(&handle, name, false)? {
            handle = child;
        } else if create {
            handle = ensure_dir(&handle, name)?;
        } else {
            require_local_permissions(&handle)?;
            return Ok(None);
        }
    }
    require_local_permissions(&handle)?;
    let stat = fs::fstat(&handle).map_err(|error| read_error(error, Code::AgeReadFailed))?;
    if stat.st_uid != geteuid().as_raw() || stat.st_mode & 0o022 != 0 {
        return Err(Code::PermissionsDenied.into());
    }
    Ok(Some(handle))
}

pub(super) fn directory(
    parent: &OwnedFd,
    name: impl AsRef<OsStr>,
    private: bool,
) -> Result<Option<OwnedFd>, SecretsError> {
    match fs::openat(
        parent,
        name.as_ref(),
        OFlags::RDONLY | OFlags::DIRECTORY | NOFOLLOW,
        Mode::empty(),
    ) {
        Ok(fd) => {
            require_case_sensitive_directory(&fd)?;
            if private {
                require_local_permissions(&fd)?;
                let stat =
                    fs::fstat(&fd).map_err(|error| read_error(error, Code::AgeReadFailed))?;
                if stat.st_uid != geteuid().as_raw() || stat.st_mode & 0o7777 != 0o700 {
                    return Err(Code::PermissionsDenied.into());
                }
            }
            Ok(Some(fd))
        }
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(read_error(error, Code::AgeReadFailed)),
    }
}

pub(super) fn ensure_dir(
    parent: &OwnedFd,
    name: impl AsRef<OsStr>,
) -> Result<OwnedFd, SecretsError> {
    require_local_permissions(parent)?;
    let name = name.as_ref();
    match fs::mkdirat(parent, name, DIR_MODE) {
        Ok(()) => sync_before_publish(parent)?,
        Err(Errno::EXIST) => (),
        Err(error) => return Err(read_error(error, Code::AgeWriteFailed)),
    }
    directory(parent, name, true)?.ok_or_else(|| Code::AgeWriteFailed.into())
}

pub(super) fn file(
    parent: &OwnedFd,
    name: impl AsRef<OsStr>,
    error: Code,
) -> Result<Option<OwnedFd>, SecretsError> {
    match fs::openat(
        parent,
        name.as_ref(),
        OFlags::RDONLY | OFlags::NONBLOCK | NOFOLLOW,
        Mode::empty(),
    ) {
        Ok(fd) => {
            check_file(&fd, error)?;
            Ok(Some(fd))
        }
        Err(Errno::NOENT) => Ok(None),
        Err(source) => Err(read_error(source, error)),
    }
}

fn check_file(fd: &OwnedFd, error: Code) -> Result<(), SecretsError> {
    require_local_permissions(fd)?;
    let stat = fs::fstat(fd).map_err(|source| read_error(source, error))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
        return Err(Code::AgeAlias.into());
    }
    if stat.st_uid != geteuid().as_raw() || stat.st_mode & 0o7777 != 0o600 {
        return Err(Code::PermissionsDenied.into());
    }
    Ok(())
}

fn filesystem_type(fd: &OwnedFd) -> Result<u32, SecretsError> {
    let stat = fs::fstatfs(fd).map_err(|error| read_error(error, Code::AgeUnavailable))?;
    let [a, b, c, d, ..] = stat.f_type.to_le_bytes();
    Ok(u32::from_le_bytes([a, b, c, d]))
}

#[implements("FR-080-AC-6")]
fn require_local_permissions(fd: &OwnedFd) -> Result<(), SecretsError> {
    // Local POSIX ACLs carry their effective mask in the group mode bits.
    match filesystem_type(fd)? {
        EXT_SUPER_MAGIC | BTRFS_SUPER_MAGIC | TMPFS_MAGIC | OVERLAYFS_SUPER_MAGIC => Ok(()),
        _ => Err(Code::AgeUnavailable.into()),
    }
}

#[implements("FR-080-AC-6", "FR-080-AC-7")]
fn require_case_sensitive_directory(fd: &OwnedFd) -> Result<(), SecretsError> {
    require_case_sensitive_filesystem(filesystem_type(fd)?, || fs::ioctl_getflags(fd))
}

fn require_case_sensitive_filesystem(
    filesystem: u32,
    flags: impl FnOnce() -> rustix::io::Result<IFlags>,
) -> Result<(), SecretsError> {
    // Older XFS kernels do not expose the ASCIICI volume feature as an inode flag.
    if filesystem == XFS_SUPER_MAGIC {
        return Err(Code::AgeUnavailable.into());
    }
    match flags() {
        Ok(flags) if flags.bits() & FS_CASEFOLD_FL != 0 => Err(Code::AgeAlias.into()),
        Ok(_) => Ok(()),
        Err(Errno::NOTTY | Errno::OPNOTSUPP) => match filesystem {
            EXT_SUPER_MAGIC | F2FS_SUPER_MAGIC => Err(Code::AgeUnavailable.into()),
            _ => Ok(()),
        },
        Err(error) => Err(read_error(error, Code::AgeUnavailable)),
    }
}

pub(super) fn read(fd: OwnedFd, limit: u64, error: Code) -> Result<Vec<u8>, SecretsError> {
    let mut bytes = Vec::new();
    File::from(fd)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| error)?;
    if u64::try_from(bytes.len()).map_or(true, |size| size > limit) {
        return Err(Code::AgeLimit.into());
    }
    Ok(bytes)
}

pub(super) fn write(parent: &OwnedFd, name: &str, data: &[u8]) -> Result<(), SecretsError> {
    let fd = fs::openat(
        parent,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | NOFOLLOW,
        FILE_MODE,
    )
    .map_err(|source| read_error(source, Code::AgeWriteFailed))?;
    check_file(&fd, Code::AgeWriteFailed)?;
    let mut file = File::from(fd);
    file.write_all(data)
        .and_then(|()| file.sync_all())
        .map_err(|_| Code::AgeWriteFailed.into())
}

pub(super) fn names(parent: &OwnedFd) -> Result<Vec<OsString>, SecretsError> {
    let mut names = Vec::new();
    for entry in Dir::read_from(parent).map_err(|error| read_error(error, Code::AgeReadFailed))? {
        let entry = entry.map_err(|error| read_error(error, Code::AgeReadFailed))?;
        let bytes = entry.file_name().to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        if names.len() == MAX_NAMESPACES + 1 {
            return Err(Code::AgeLimit.into());
        }
        names.push(OsStr::from_bytes(bytes).to_os_string());
    }
    names.sort_unstable();
    Ok(names)
}

pub(super) fn remove_file(parent: &OwnedFd, name: &str) -> Result<(), SecretsError> {
    fs::unlinkat(parent, name, AtFlags::empty())
        .map_err(|error| read_error(error, Code::AgeWriteFailed))
}

pub(super) fn remove_dir(parent: &OwnedFd, name: &str) -> Result<(), SecretsError> {
    fs::unlinkat(parent, name, AtFlags::REMOVEDIR)
        .map_err(|error| read_error(error, Code::AgeWriteFailed))
}

pub(super) fn replace(parent: &OwnedFd, stage: &str, final_name: &str) -> Result<(), SecretsError> {
    fs::renameat(parent, stage, parent, final_name)
        .map_err(|error| read_error(error, Code::AgeWriteFailed))
}

pub(super) fn publish(parent: &OwnedFd, stage: &str, final_name: &str) -> Result<(), SecretsError> {
    fs::renameat_with(parent, stage, parent, final_name, RenameFlags::NOREPLACE).map_err(|error| {
        if error == Errno::EXIST {
            Code::AgeDestinationOccupied.into()
        } else {
            read_error(error, Code::AgeWriteFailed)
        }
    })
}

pub(super) fn sync_before_publish(directory: &OwnedFd) -> Result<(), SecretsError> {
    fs::fsync(directory).map_err(|_| Code::AgeWriteFailed.into())
}

pub(super) fn sync_after_publish(directory: &OwnedFd) -> Result<(), SecretsError> {
    fs::fsync(directory).map_err(|_| Code::AgeCommitUnconfirmed.into())
}

pub(super) fn lock(
    parent: &OwnedFd,
    name: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<OwnedFd, SecretsError> {
    let fd = fs::openat(
        parent,
        name,
        OFlags::RDWR | OFlags::CREATE | OFlags::NONBLOCK | NOFOLLOW,
        FILE_MODE,
    )
    .map_err(|source| read_error(source, Code::AgeWriteFailed))?;
    check_file(&fd, Code::AgeWriteFailed)?;
    let start = Instant::now();
    loop {
        check_cancelled(cancelled)?;
        match fs::flock(&fd, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(fd),
            Err(Errno::WOULDBLOCK | Errno::INTR) if start.elapsed() < Duration::from_secs(5) => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(Errno::WOULDBLOCK | Errno::INTR) => return Err(Code::AgeBusy.into()),
            Err(error) => return Err(read_error(error, Code::AgeWriteFailed)),
        }
    }
}

pub(super) fn check_cancelled(cancelled: &dyn Fn() -> bool) -> Result<(), SecretsError> {
    if cancelled() {
        return Err(Code::AgeInterrupted.into());
    }
    Ok(())
}

fn read_error(source: Errno, fallback: Code) -> SecretsError {
    match source {
        Errno::LOOP | Errno::NOTDIR => Code::AgeAlias,
        Errno::ACCESS | Errno::PERM => Code::PermissionsDenied,
        _ => fallback,
    }
    .into()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use ix_trace_rs::trace;

    use super::{
        Code, EXT_SUPER_MAGIC, Errno, IFlags, XFS_SUPER_MAGIC, require_case_sensitive_filesystem,
    };

    #[test]
    #[trace("FR-080-AC-7")]
    fn xfs_admission_refuses_without_relying_on_inode_flags() {
        for result in [Ok(IFlags::empty()), Err(Errno::OPNOTSUPP)] {
            let probed = Cell::new(false);
            let decision = require_case_sensitive_filesystem(XFS_SUPER_MAGIC, || {
                probed.set(true);
                result
            });
            assert_eq!(
                decision.err().map(crate::SecretsError::code),
                Some(Code::AgeUnavailable)
            );
            assert!(!probed.get());
        }
        assert!(require_case_sensitive_filesystem(EXT_SUPER_MAGIC, || Ok(IFlags::empty())).is_ok());
    }
}
