// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Handle-relative filesystem access for credential directories and files.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use ix_trace_rs::implements;
use rustix::fd::{AsFd, BorrowedFd, OwnedFd};
use rustix::fs::{
    self, AtFlags, CWD, Dir, FileType, FlockOperation, IFlags, Mode, OFlags, RenameFlags,
};
use rustix::io::Errno;
use rustix::process::geteuid;
use zeroize::Zeroizing;

use super::format::read_fixed;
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

/// An open directory and the path that names it in a refusal.
pub(super) struct Directory {
    handle: OwnedFd,
    path: PathBuf,
}

impl AsFd for Directory {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.handle.as_fd()
    }
}

/// A directory above or at the selected root.
struct Ancestor {
    directory: Directory,
    /// Whether the caller can list it. Traversal needs only search permission.
    listed: bool,
}

#[implements(
    "FR-080-AC-6",
    "FR-080-AC-8",
    "FR-080-AC-11",
    "FR-080-AC-12",
    "FR-080-AC-13"
)]
pub(super) fn root(path: &Path, create: bool) -> Result<Option<Directory>, SecretsError> {
    let alias = || SecretsError::from(Code::AgeAlias).at(path);
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) || parts.clone().next().is_none() {
        return Err(alias());
    }
    let mut prior_is_state = false;
    for part in parts.clone() {
        let Component::Normal(name) = part else {
            return Err(alias());
        };
        if prior_is_state && name.as_encoded_bytes().eq_ignore_ascii_case(b"age") {
            return Err(alias());
        }
        prior_is_state = name.as_encoded_bytes().eq_ignore_ascii_case(b"rust-state");
    }

    let top = Path::new("/");
    let mut current = ancestor(CWD, top.as_os_str(), top, top)?
        .ok_or_else(|| SecretsError::from(Code::AgeReadFailed).at(top))?;
    for part in parts {
        let name = part.as_os_str();
        let parent = &current.directory;
        if let Some(child) = ancestor(parent.as_fd(), name, &parent.path.join(name), &parent.path)?
        {
            if !current.listed {
                require_case_sensitive_lookup(parent, name, &child.directory)?;
            }
            current = child;
        } else if !current.listed {
            return Err(SecretsError::from(Code::PermissionsDenied).at(&parent.path));
        } else if create {
            current = Ancestor {
                directory: ensure_dir(parent, name)?,
                listed: true,
            };
        } else {
            require_local_permissions(parent, &parent.path)?;
            return Ok(None);
        }
    }
    let Ancestor { directory, listed } = current;
    require_local_permissions(&directory, &directory.path)?;
    let stat = fs::fstat(&directory)
        .map_err(|error| read_error(error, Code::AgeReadFailed, &directory.path))?;
    if !listed || stat.st_uid != geteuid().as_raw() || stat.st_mode & 0o022 != 0 {
        return Err(SecretsError::from(Code::PermissionsDenied).at(directory.path));
    }
    Ok(Some(directory))
}

/// Opens a directory that may permit search without listing.
fn ancestor(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    path: &Path,
    parent_path: &Path,
) -> Result<Option<Ancestor>, SecretsError> {
    let open = |access: OFlags| {
        fs::openat(
            parent,
            name,
            access | OFlags::DIRECTORY | NOFOLLOW,
            Mode::empty(),
        )
    };
    let (handle, listed) = match open(OFlags::RDONLY) {
        Ok(handle) => (handle, true),
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::ACCESS) => match open(OFlags::PATH) {
            Ok(handle) => (handle, false),
            Err(Errno::NOENT) => return Ok(None),
            // A path handle needs no access to the directory itself.
            Err(Errno::ACCESS) => {
                return Err(SecretsError::from(Code::PermissionsDenied).at(parent_path));
            }
            Err(error) => return Err(read_error(error, Code::AgeReadFailed, path)),
        },
        Err(error) => return Err(read_error(error, Code::AgeReadFailed, path)),
    };
    let directory = Directory {
        handle,
        path: path.to_owned(),
    };
    if listed {
        require_case_sensitive_directory(&directory)?;
    } else {
        require_transparent_filesystem(filesystem_type(&directory, path)?, path)?;
    }
    Ok(Some(Ancestor { directory, listed }))
}

/// Checks case sensitivity where inode flags cannot be read.
///
/// A case-folded directory resolves a case variant of `name` to the same object.
#[implements("FR-080-AC-8")]
fn require_case_sensitive_lookup(
    parent: &Directory,
    name: &OsStr,
    child: &Directory,
) -> Result<(), SecretsError> {
    let fail = |error| read_error(error, Code::AgeReadFailed, &parent.path);
    let variant = case_variant(name)
        .ok_or_else(|| SecretsError::from(Code::PermissionsDenied).at(&parent.path))?;
    let other = match fs::openat(parent, &variant, OFlags::PATH | NOFOLLOW, Mode::empty()) {
        Ok(other) => fs::fstat(other).map_err(fail)?,
        Err(Errno::NOENT) => return Ok(()),
        Err(error) => return Err(fail(error)),
    };
    let child = fs::fstat(child).map_err(fail)?;
    if (other.st_dev, other.st_ino) == (child.st_dev, child.st_ino) {
        return Err(SecretsError::from(Code::AgeAlias).at(&parent.path));
    }
    Ok(())
}

fn case_variant(name: &OsStr) -> Option<OsString> {
    // Folding never applies to a name that is not UTF-8, so such a name proves nothing.
    let name = name.to_str()?;
    if !name.contains(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let flipped = name
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphabetic() {
                byte ^ 0x20
            } else {
                byte
            }
        })
        .collect();
    Some(OsString::from_vec(flipped))
}

pub(super) fn directory(
    parent: &Directory,
    name: impl AsRef<OsStr>,
) -> Result<Option<Directory>, SecretsError> {
    let path = parent.path.join(name.as_ref());
    let handle = match fs::openat(
        parent,
        name.as_ref(),
        OFlags::RDONLY | OFlags::DIRECTORY | NOFOLLOW,
        Mode::empty(),
    ) {
        Ok(handle) => handle,
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(read_error(error, Code::AgeReadFailed, &path)),
    };
    let directory = Directory { handle, path };
    require_case_sensitive_directory(&directory)?;
    require_local_permissions(&directory, &directory.path)?;
    let stat = fs::fstat(&directory)
        .map_err(|error| read_error(error, Code::AgeReadFailed, &directory.path))?;
    // Linux passes a setgid bit down to new directories. It grants no access.
    if stat.st_uid != geteuid().as_raw() || stat.st_mode & 0o5777 != 0o700 {
        return Err(SecretsError::from(Code::PermissionsDenied).at(directory.path));
    }
    Ok(Some(directory))
}

pub(super) fn ensure_dir(
    parent: &Directory,
    name: impl AsRef<OsStr>,
) -> Result<Directory, SecretsError> {
    require_local_permissions(parent, &parent.path)?;
    let name = name.as_ref();
    match fs::mkdirat(parent, name, DIR_MODE) {
        Ok(()) => sync_before_publish(parent)?,
        Err(Errno::EXIST) => (),
        Err(error) => {
            return Err(read_error(
                error,
                Code::AgeWriteFailed,
                &parent.path.join(name),
            ));
        }
    }
    directory(parent, name)?.ok_or_else(|| Code::AgeWriteFailed.into())
}

pub(super) fn file(
    parent: &Directory,
    name: impl AsRef<OsStr>,
    error: Code,
) -> Result<Option<OwnedFd>, SecretsError> {
    let path = parent.path.join(name.as_ref());
    match fs::openat(
        parent,
        name.as_ref(),
        OFlags::RDONLY | OFlags::NONBLOCK | NOFOLLOW,
        Mode::empty(),
    ) {
        Ok(fd) => {
            check_file(&fd, error, &path)?;
            Ok(Some(fd))
        }
        Err(Errno::NOENT) => Ok(None),
        Err(source) => Err(read_error(source, error, &path)),
    }
}

fn check_file(fd: &OwnedFd, error: Code, path: &Path) -> Result<(), SecretsError> {
    require_local_permissions(fd, path)?;
    let stat = fs::fstat(fd).map_err(|source| read_error(source, error, path))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
        return Err(SecretsError::from(Code::AgeAlias).at(path));
    }
    if stat.st_uid != geteuid().as_raw() || stat.st_mode & 0o7777 != 0o600 {
        return Err(SecretsError::from(Code::PermissionsDenied).at(path));
    }
    Ok(())
}

fn filesystem_type(fd: impl AsFd, path: &Path) -> Result<u32, SecretsError> {
    let stat = fs::fstatfs(fd).map_err(|error| read_error(error, Code::AgeUnavailable, path))?;
    let [a, b, c, d, ..] = stat.f_type.to_le_bytes();
    Ok(u32::from_le_bytes([a, b, c, d]))
}

#[implements("FR-080-AC-6")]
fn require_local_permissions(fd: impl AsFd, path: &Path) -> Result<(), SecretsError> {
    // Local POSIX ACLs carry their effective mask in the group mode bits.
    match filesystem_type(fd, path)? {
        EXT_SUPER_MAGIC | BTRFS_SUPER_MAGIC | TMPFS_MAGIC => Ok(()),
        other => Err(unavailable(other, path)),
    }
}

fn unavailable(filesystem: u32, path: &Path) -> SecretsError {
    let name = match filesystem {
        EXT_SUPER_MAGIC => "ext",
        F2FS_SUPER_MAGIC => "f2fs",
        XFS_SUPER_MAGIC => "xfs",
        BTRFS_SUPER_MAGIC => "btrfs",
        TMPFS_MAGIC => "tmpfs",
        OVERLAYFS_SUPER_MAGIC => "overlayfs",
        _ => "an unsupported filesystem",
    };
    SecretsError::from(Code::AgeUnavailable).on(name, path)
}

fn require_case_sensitive_directory(directory: &Directory) -> Result<(), SecretsError> {
    let path = &directory.path;
    require_case_sensitive_filesystem(filesystem_type(directory, path)?, path, || {
        fs::ioctl_getflags(directory)
    })
}

#[implements("FR-080-AC-7", "FR-080-AC-10")]
fn require_transparent_filesystem(filesystem: u32, path: &Path) -> Result<(), SecretsError> {
    // Older XFS kernels do not expose the ASCIICI volume feature as an inode flag, and an
    // overlay reports its own type in place of an XFS layer.
    if matches!(filesystem, XFS_SUPER_MAGIC | OVERLAYFS_SUPER_MAGIC) {
        return Err(unavailable(filesystem, path));
    }
    Ok(())
}

#[implements("FR-080-AC-7", "FR-080-AC-8", "FR-080-AC-10")]
fn require_case_sensitive_filesystem(
    filesystem: u32,
    path: &Path,
    flags: impl FnOnce() -> rustix::io::Result<IFlags>,
) -> Result<(), SecretsError> {
    require_transparent_filesystem(filesystem, path)?;
    match flags() {
        Ok(flags) if flags.bits() & FS_CASEFOLD_FL != 0 => {
            Err(SecretsError::from(Code::AgeAlias).at(path))
        }
        Ok(_) => Ok(()),
        Err(Errno::NOTTY | Errno::OPNOTSUPP) => match filesystem {
            EXT_SUPER_MAGIC | F2FS_SUPER_MAGIC => Err(unavailable(filesystem, path)),
            _ => Ok(()),
        },
        Err(error) => Err(read_error(error, Code::AgeUnavailable, path)),
    }
}

pub(super) fn read(
    fd: OwnedFd,
    limit: u64,
    error: Code,
) -> Result<Zeroizing<Vec<u8>>, SecretsError> {
    let file = File::from(fd);
    let size = file.metadata().map_err(|_| error)?.len();
    if size > limit {
        return Err(Code::AgeLimit.into());
    }
    let capacity = usize::try_from(size + 1).map_err(|_| Code::AgeLimit)?;
    // A file that outgrows its observed size is changing underneath the read.
    read_fixed(file, capacity)
        .ok()
        .flatten()
        .ok_or_else(|| error.into())
}

pub(super) fn write(parent: &Directory, name: &str, data: &[u8]) -> Result<(), SecretsError> {
    let path = parent.path.join(name);
    let fd = fs::openat(
        parent,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | NOFOLLOW,
        FILE_MODE,
    )
    .map_err(|source| read_error(source, Code::AgeWriteFailed, &path))?;
    check_file(&fd, Code::AgeWriteFailed, &path)?;
    let mut file = File::from(fd);
    file.write_all(data)
        .and_then(|()| file.sync_all())
        .map_err(|_| Code::AgeWriteFailed.into())
}

pub(super) fn names(parent: &Directory) -> Result<Vec<OsString>, SecretsError> {
    let mut names = Vec::new();
    for entry in Dir::read_from(parent)
        .map_err(|error| read_error(error, Code::AgeReadFailed, &parent.path))?
    {
        let entry = entry.map_err(|error| read_error(error, Code::AgeReadFailed, &parent.path))?;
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

pub(super) fn remove_file(parent: &Directory, name: &str) -> Result<(), SecretsError> {
    fs::unlinkat(parent, name, AtFlags::empty())
        .map_err(|error| read_error(error, Code::AgeWriteFailed, &parent.path.join(name)))
}

pub(super) fn remove_dir(parent: &Directory, name: &str) -> Result<(), SecretsError> {
    fs::unlinkat(parent, name, AtFlags::REMOVEDIR)
        .map_err(|error| read_error(error, Code::AgeWriteFailed, &parent.path.join(name)))
}

pub(super) fn replace(
    parent: &Directory,
    stage: &str,
    final_name: &str,
) -> Result<(), SecretsError> {
    fs::renameat(parent, stage, parent, final_name)
        .map_err(|error| read_error(error, Code::AgeWriteFailed, &parent.path.join(final_name)))
}

pub(super) fn publish(
    parent: &Directory,
    stage: &str,
    final_name: &str,
) -> Result<(), SecretsError> {
    fs::renameat_with(parent, stage, parent, final_name, RenameFlags::NOREPLACE).map_err(|error| {
        if error == Errno::EXIST {
            Code::AgeDestinationOccupied.into()
        } else {
            read_error(error, Code::AgeWriteFailed, &parent.path.join(final_name))
        }
    })
}

pub(super) fn sync_before_publish(directory: &Directory) -> Result<(), SecretsError> {
    fs::fsync(directory).map_err(|_| Code::AgeWriteFailed.into())
}

pub(super) fn sync_after_publish(directory: &Directory) -> Result<(), SecretsError> {
    fs::fsync(directory).map_err(|_| Code::AgeCommitUnconfirmed.into())
}

pub(super) fn lock(
    parent: &Directory,
    name: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<OwnedFd, SecretsError> {
    let path = parent.path.join(name);
    let fd = fs::openat(
        parent,
        name,
        OFlags::RDWR | OFlags::CREATE | OFlags::NONBLOCK | NOFOLLOW,
        FILE_MODE,
    )
    .map_err(|source| read_error(source, Code::AgeWriteFailed, &path))?;
    check_file(&fd, Code::AgeWriteFailed, &path)?;
    let start = Instant::now();
    loop {
        check_cancelled(cancelled)?;
        match fs::flock(&fd, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(fd),
            Err(Errno::WOULDBLOCK | Errno::INTR) if start.elapsed() < Duration::from_secs(5) => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(Errno::WOULDBLOCK | Errno::INTR) => return Err(Code::AgeBusy.into()),
            Err(error) => return Err(read_error(error, Code::AgeWriteFailed, &path)),
        }
    }
}

pub(super) fn check_cancelled(cancelled: &dyn Fn() -> bool) -> Result<(), SecretsError> {
    if cancelled() {
        return Err(Code::AgeInterrupted.into());
    }
    Ok(())
}

fn read_error(source: Errno, fallback: Code, path: &Path) -> SecretsError {
    let code = match source {
        Errno::LOOP | Errno::NOTDIR => Code::AgeAlias,
        Errno::ACCESS | Errno::PERM => Code::PermissionsDenied,
        _ => fallback,
    };
    SecretsError::from(code).at(path)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use std::cell::Cell;
    use std::ffi::OsStr;
    use std::path::Path;

    use ix_trace_rs::trace;

    use super::{
        Code, EXT_SUPER_MAGIC, Errno, IFlags, OVERLAYFS_SUPER_MAGIC, TMPFS_MAGIC, XFS_SUPER_MAGIC,
        case_variant, require_case_sensitive_filesystem, require_transparent_filesystem,
    };

    #[test]
    #[trace("FR-080-AC-7", "FR-080-AC-10")]
    fn opaque_filesystems_refuse_without_relying_on_inode_flags() {
        let path = Path::new("/synthetic/root");
        for (filesystem, name) in [
            (XFS_SUPER_MAGIC, "xfs"),
            (OVERLAYFS_SUPER_MAGIC, "overlayfs"),
        ] {
            for result in [Ok(IFlags::empty()), Err(Errno::OPNOTSUPP)] {
                let probed = Cell::new(false);
                let listed = require_case_sensitive_filesystem(filesystem, path, || {
                    probed.set(true);
                    result
                });
                for error in [
                    listed.expect_err("listed directory"),
                    require_transparent_filesystem(filesystem, path)
                        .expect_err("traversed directory"),
                ] {
                    assert_eq!(error.code(), Code::AgeUnavailable);
                    assert_eq!(error.path(), Some(path));
                    assert_eq!(error.filesystem(), Some(name));
                }
                assert!(!probed.get());
            }
        }
        for filesystem in [EXT_SUPER_MAGIC, TMPFS_MAGIC] {
            assert!(
                require_case_sensitive_filesystem(filesystem, path, || Ok(IFlags::empty())).is_ok()
            );
        }
    }

    #[test]
    #[trace("FR-080-AC-8")]
    fn lookup_probe_needs_a_name_with_a_case_variant() {
        assert_eq!(
            case_variant(OsStr::new("Home-1")).as_deref(),
            Some(OsStr::new("hOME-1"))
        );
        assert_eq!(case_variant(OsStr::new("1234")), None);
    }
}
