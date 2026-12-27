// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

/// Creates fixture directories and files with the required modes, even under a permissive umask.
pub(super) fn write(path: &Path, bytes: &[u8], exclusive: bool) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut directories = DirBuilder::new();
    let mut file = OpenOptions::new();
    directories.recursive(true);
    file.write(true)
        .create(true)
        .create_new(exclusive)
        .truncate(!exclusive);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        directories.mode(0o700);
        file.mode(0o600);
    }
    directories.create(parent)?;
    file.open(path)?.write_all(bytes)
}
