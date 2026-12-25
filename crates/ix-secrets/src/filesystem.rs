// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Linux filesystem capabilities used to validate secret and operator state.

use ix_trace_rs::implements;
use rustix::fd::OwnedFd;
use rustix::fs::{self, IFlags};
use rustix::io::{Errno, Result};

const CASEFOLD: u32 = 0x4000_0000;
const EXT: u32 = 0xef53;
const F2FS: u32 = 0xf2f5_2010;
const XFS: u32 = 0x5846_5342;
const BTRFS: u32 = 0x9123_683e;
const TMPFS: u32 = 0x0102_1994;
const OVERLAY: u32 = 0x794c_7630;

/// Filesystem capabilities of an open Linux handle.
pub struct Filesystem<'a> {
    handle: &'a OwnedFd,
    kind: u32,
}

impl<'a> Filesystem<'a> {
    /// Identifies the filesystem of the open handle.
    ///
    /// # Errors
    /// Returns the system's error if the filesystem type cannot be obtained.
    pub fn inspect(handle: &'a OwnedFd) -> Result<Self> {
        let [a, b, c, d, ..] = fs::fstatfs(handle)?.f_type.to_le_bytes();
        Ok(Self {
            handle,
            kind: u32::from_le_bytes([a, b, c, d]),
        })
    }

    /// Returns whether group mode bits bound the effective POSIX ACL mask.
    #[must_use]
    #[implements("FR-080-AC-6", "FR-087-AC-4", "FR-089-AC-3")]
    pub const fn known_posix_access(&self) -> bool {
        matches!(self.kind, EXT | BTRFS | TMPFS | OVERLAY)
    }

    /// Determines case sensitivity for an opened directory.
    ///
    /// # Errors
    /// Refuses cases where the kernel cannot establish case sensitivity,
    /// including XFS volumes whose case-insensitivity is a volume feature.
    #[implements("FR-080-AC-6", "FR-080-AC-7", "FR-087-AC-4", "FR-089-AC-3")]
    pub fn case_sensitive_directory(&self) -> Result<bool> {
        directory_case(self.kind, || fs::ioctl_getflags(self.handle))
    }
}

fn directory_case(kind: u32, flags: impl FnOnce() -> Result<IFlags>) -> Result<bool> {
    // Older XFS kernels do not expose the ASCIICI volume feature as an inode flag.
    if kind == XFS {
        return Err(Errno::OPNOTSUPP);
    }
    match flags() {
        Ok(flags) => Ok(flags.bits() & CASEFOLD == 0),
        Err(Errno::NOTTY | Errno::OPNOTSUPP) if !matches!(kind, EXT | F2FS) => Ok(true),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use ix_trace_rs::trace;

    use super::{CASEFOLD, EXT, Errno, IFlags, XFS, directory_case};

    #[test]
    #[trace("FR-080-AC-7", "FR-087-AC-4", "FR-089-AC-3")]
    fn xfs_admission_refuses_without_relying_on_inode_flags() {
        for result in [Ok(IFlags::empty()), Err(Errno::OPNOTSUPP)] {
            let probed = Cell::new(false);
            let decision = directory_case(XFS, || {
                probed.set(true);
                result
            });
            assert_eq!(decision, Err(Errno::OPNOTSUPP));
            assert!(!probed.get());
        }
        assert_eq!(directory_case(EXT, || Ok(IFlags::empty())), Ok(true));
        assert_eq!(
            directory_case(EXT, || Ok(IFlags::from_bits_retain(CASEFOLD))),
            Ok(false)
        );
    }
}
