// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Linux filesystem admission shared by credential storage and operator consent.

use ix_trace_rs::implements;
use rustix::fd::AsFd;
use rustix::fs::{self, IFlags};
use rustix::io::{Errno, Result};

const CASEFOLD: u32 = 0x4000_0000;

/// The type that the kernel reports for the filesystem of an open handle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Filesystem(u32);

impl Filesystem {
    pub(crate) const EXT: Self = Self(0xef53);
    pub(crate) const F2FS: Self = Self(0xf2f5_2010);
    pub(crate) const XFS: Self = Self(0x5846_5342);
    pub(crate) const BTRFS: Self = Self(0x9123_683e);
    pub(crate) const TMPFS: Self = Self(0x0102_1994);
    pub(crate) const OVERLAYFS: Self = Self(0x794c_7630);

    /// Identifies the filesystem of the open handle.
    ///
    /// # Errors
    /// Returns the system's error if the filesystem type cannot be obtained.
    pub fn inspect(handle: impl AsFd) -> Result<Self> {
        let [a, b, c, d, ..] = fs::fstatfs(handle)?.f_type.to_le_bytes();
        Ok(Self(u32::from_le_bytes([a, b, c, d])))
    }

    /// Returns the name used in a refusal.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::EXT => "ext",
            Self::F2FS => "f2fs",
            Self::XFS => "xfs",
            Self::BTRFS => "btrfs",
            Self::TMPFS => "tmpfs",
            Self::OVERLAYFS => "overlayfs",
            _ => "an unsupported filesystem",
        }
    }

    /// Returns whether the group mode bits bound every local POSIX ACL grant.
    #[must_use]
    #[implements("FR-080-AC-6", "FR-087-AC-4", "FR-089-AC-3")]
    pub const fn known_posix_access(self) -> bool {
        matches!(self, Self::EXT | Self::BTRFS | Self::TMPFS)
    }

    /// Returns whether the reported type can establish how names resolve.
    ///
    /// Older XFS kernels do not expose the ASCIICI volume feature as an inode
    /// flag, and an overlay reports its own type in place of an XFS layer.
    #[must_use]
    #[implements("FR-080-AC-7", "FR-080-AC-10", "FR-087-AC-4", "FR-089-AC-3")]
    pub const fn reports_name_resolution(self) -> bool {
        !matches!(self, Self::XFS | Self::OVERLAYFS)
    }

    /// Determines case sensitivity for an open directory on this filesystem.
    ///
    /// # Errors
    /// Returns `EOPNOTSUPP` or `ENOTTY` where the kernel cannot establish case
    /// sensitivity, and any other system error from reading the inode flags.
    pub fn case_sensitive_directory(self, directory: impl AsFd) -> Result<bool> {
        self.case_sensitive(|| fs::ioctl_getflags(directory))
    }

    #[implements(
        "FR-080-AC-7",
        "FR-080-AC-8",
        "FR-080-AC-10",
        "FR-087-AC-4",
        "FR-089-AC-3"
    )]
    fn case_sensitive(self, flags: impl FnOnce() -> Result<IFlags>) -> Result<bool> {
        if !self.reports_name_resolution() {
            return Err(Errno::OPNOTSUPP);
        }
        match flags() {
            Ok(flags) => Ok(flags.bits() & CASEFOLD == 0),
            Err(Errno::NOTTY | Errno::OPNOTSUPP) if !matches!(self, Self::EXT | Self::F2FS) => {
                Ok(true)
            }
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use ix_trace_rs::trace;

    use super::{CASEFOLD, Errno, Filesystem, IFlags};

    #[test]
    #[trace("FR-080-AC-7", "FR-080-AC-10", "FR-087-AC-4", "FR-089-AC-3")]
    fn opaque_filesystems_refuse_without_relying_on_inode_flags() {
        for (filesystem, name) in [
            (Filesystem::XFS, "xfs"),
            (Filesystem::OVERLAYFS, "overlayfs"),
        ] {
            assert_eq!(filesystem.name(), name);
            assert!(!filesystem.known_posix_access());
            assert!(!filesystem.reports_name_resolution());
            for result in [Ok(IFlags::empty()), Err(Errno::OPNOTSUPP)] {
                let probed = Cell::new(false);
                let decision = filesystem.case_sensitive(|| {
                    probed.set(true);
                    result
                });
                assert_eq!(decision, Err(Errno::OPNOTSUPP));
                assert!(!probed.get());
            }
        }
    }

    #[test]
    #[trace("FR-080-AC-6", "FR-080-AC-8", "FR-087-AC-4", "FR-089-AC-3")]
    fn inode_flags_decide_case_sensitivity_on_admitted_filesystems() {
        for filesystem in [Filesystem::EXT, Filesystem::BTRFS, Filesystem::TMPFS] {
            assert!(filesystem.known_posix_access());
            assert_eq!(filesystem.case_sensitive(|| Ok(IFlags::empty())), Ok(true));
            assert_eq!(
                filesystem.case_sensitive(|| Ok(IFlags::from_bits_retain(CASEFOLD))),
                Ok(false)
            );
            assert_eq!(filesystem.case_sensitive(|| Err(Errno::IO)), Err(Errno::IO));
        }
        for error in [Errno::NOTTY, Errno::OPNOTSUPP] {
            for filesystem in [Filesystem::EXT, Filesystem::F2FS] {
                assert_eq!(filesystem.case_sensitive(|| Err(error)), Err(error));
            }
            for filesystem in [Filesystem::BTRFS, Filesystem::TMPFS] {
                assert_eq!(filesystem.case_sensitive(|| Err(error)), Ok(true));
            }
        }
        assert!(!Filesystem::F2FS.known_posix_access());
    }
}
