// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Linux filesystem and case-folding admission shared with credential storage.

use ix_secrets::filesystem::Filesystem;
use ix_trace_rs::implements;
use rustix::fd::OwnedFd;
use rustix::io::Errno;

#[implements("FR-087-AC-4", "FR-089-AC-3")]
pub(super) fn verify_directory(fd: &OwnedFd) -> rustix::io::Result<()> {
    if admitted(fd)?.case_sensitive_directory(fd)? {
        Ok(())
    } else {
        Err(Errno::INVAL)
    }
}

#[implements("FR-087-AC-4", "FR-089-AC-3")]
pub(super) fn verify_file(fd: &OwnedFd) -> rustix::io::Result<()> {
    admitted(fd).map(|_| ())
}

fn admitted(fd: &OwnedFd) -> rustix::io::Result<Filesystem> {
    let filesystem = Filesystem::inspect(fd)?;
    if filesystem.known_posix_access() {
        Ok(filesystem)
    } else {
        Err(Errno::OPNOTSUPP)
    }
}
