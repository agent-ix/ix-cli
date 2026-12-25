// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! macOS filesystem and access control list admission (FR-087-AC-8).

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use exacl::{AclOption, getfacl};
use ix_trace_rs::implements;
use rustix::fd::OwnedFd;
use rustix::fs;
use rustix::io::Errno;

#[implements("FR-087-AC-4", "FR-087-AC-8", "FR-089-AC-3")]
pub(super) fn verify_directory(fd: &OwnedFd) -> rustix::io::Result<()> {
    verify(fd)
}

#[implements("FR-087-AC-4", "FR-087-AC-8", "FR-089-AC-3")]
pub(super) fn verify_file(fd: &OwnedFd) -> rustix::io::Result<()> {
    verify(fd)
}

/// Refuses a filesystem without known access rules and any entry that allows access.
fn verify(fd: &OwnedFd) -> rustix::io::Result<()> {
    let filesystem = fs::fstatfs(fd)?;
    let name = filesystem
        .f_fstypename
        .iter()
        .map(|character| character.to_ne_bytes()[0])
        .take_while(|byte| *byte != 0);
    if !name.clone().eq(*b"apfs") && !name.eq(*b"hfs") {
        return Err(Errno::OPNOTSUPP);
    }
    // The list is read by path, so the path must still name the opened object.
    let path = fs::getpath(fd)?;
    let path = Path::new(OsStr::from_bytes(path.as_bytes()));
    let entries = getfacl(path, AclOption::SYMLINK_ACL).map_err(|_| Errno::ACCESS)?;
    let (named, opened) = (fs::lstat(path)?, fs::fstat(fd)?);
    if (named.st_dev, named.st_ino) != (opened.st_dev, opened.st_ino)
        || entries.iter().any(|entry| entry.allow)
    {
        return Err(Errno::ACCESS);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use std::fs::{File, Permissions};
    use std::os::unix::fs::PermissionsExt;

    use exacl::{AclEntry, Perm, setfacl};
    use ix_trace_rs::trace;

    use super::*;

    #[test]
    #[trace("FR-087-AC-8")]
    fn an_allowing_entry_is_refused_and_a_denying_entry_is_not() -> std::io::Result<()> {
        let temporary = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()?;
        let path = temporary.path().canonicalize()?.join("config.yaml");
        let file = OwnedFd::from(File::create(&path)?);
        assert_eq!(verify_file(&file), Ok(()));
        setfacl(
            &[&path],
            &[AclEntry::deny_group("everyone", Perm::DELETE, None)],
            None,
        )?;
        assert_eq!(verify_file(&file), Ok(()));
        setfacl(
            &[&path],
            &[AclEntry::allow_group("everyone", Perm::READ, None)],
            None,
        )?;
        assert_eq!(verify_file(&file), Err(Errno::ACCESS));
        Ok(())
    }
}
