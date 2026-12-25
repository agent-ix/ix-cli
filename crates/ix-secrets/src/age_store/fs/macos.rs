// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! macOS access admission: a local volume that honors ownership, and no ACL grant.
//!
//! Mode bits do not bound an extended ACL on macOS, so any allow entry is refused.
//! A case-insensitive volume is admitted. Credential names are fixed lowercase
//! names and the reserved root is compared without case.

use std::ffi::OsStr;
use std::path::Path;

use exacl::{AclOption, getfacl};
use ix_trace_rs::implements;
use rustix::fd::{AsFd, BorrowedFd};
use rustix::fs::{self, Mode, OFlags};
use rustix::io::Errno;

use super::{Ancestor, Directory, NOFOLLOW, read_error};
use crate::{SecretsError, SecretsErrorCode as Code};

/// `MNT_LOCAL` of `sys/mount.h`.
const LOCAL: u32 = 0x0000_1000;
/// `MNT_IGNORE_OWNERSHIP` of `sys/mount.h`.
const IGNORE_OWNERSHIP: u32 = 0x0020_0000;

/// Opens a directory above or at the root. Each one must be listable.
pub(super) fn ancestor(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    path: &Path,
    parent_path: &Path,
) -> Result<Option<Ancestor>, SecretsError> {
    match fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | NOFOLLOW,
        Mode::empty(),
    ) {
        Ok(handle) => Ok(Some(Ancestor {
            directory: Directory {
                handle,
                path: path.to_owned(),
            },
            listed: true,
        })),
        Err(Errno::NOENT) => Ok(None),
        Err(Errno::ACCESS) => Err(SecretsError::from(Code::PermissionsDenied).at(parent_path)),
        Err(error) => Err(read_error(error, Code::AgeReadFailed, path)),
    }
}

/// Refuses a volume or object whose grants the mode bits do not bound.
#[implements("FR-080-AC-15")]
pub(super) fn require_local_permissions(fd: impl AsFd, path: &Path) -> Result<(), SecretsError> {
    let volume = fs::fstatfs(fd).map_err(|error| read_error(error, Code::AgeUnavailable, path))?;
    let kind: Vec<u8> = volume
        .f_fstypename
        .iter()
        .map(|byte| u8::from_ne_bytes(byte.to_ne_bytes()))
        .take_while(|byte| *byte != 0)
        .collect();
    let supported = matches!(kind.as_slice(), b"apfs" | b"hfs")
        && volume.f_flags & LOCAL != 0
        && volume.f_flags & IGNORE_OWNERSHIP == 0;
    if !supported {
        return Err(SecretsError::from(Code::AgeUnavailable).at(path));
    }
    // The object was opened without following a link, so this reads its own ACL.
    let entries = getfacl(path, AclOption::SYMLINK_ACL)
        .map_err(|_| SecretsError::from(Code::PermissionsDenied).at(path))?;
    if entries.iter().any(|entry| entry.allow) {
        return Err(SecretsError::from(Code::PermissionsDenied).at(path));
    }
    Ok(())
}

/// Case folding cannot make two of the fixed credential names collide.
#[expect(
    clippy::unnecessary_wraps,
    reason = "shares the Linux admission signature"
)]
pub(super) fn require_case_sensitive_directory(_directory: &Directory) -> Result<(), SecretsError> {
    Ok(())
}

/// Unreachable in practice: every macOS ancestor is listed.
#[expect(
    clippy::unnecessary_wraps,
    reason = "shares the Linux admission signature"
)]
pub(super) fn require_case_sensitive_lookup(
    _parent: &Directory,
    _name: &OsStr,
    _child: &Directory,
) -> Result<(), SecretsError> {
    Ok(())
}
