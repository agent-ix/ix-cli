// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Bounded reads and atomic replacement of IX-owned element files.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

use tempfile::NamedTempFile;

/// Largest tap file, cache record or template declaration that is read.
pub(crate) const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Reads a regular file of at most [`MAX_FILE_BYTES`], or `None` when it is absent.
pub(crate) fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    // Opening a FIFO blocks, so the file kind is checked first.
    match path.metadata() {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a regular file is required",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    check_size(bytes.len())?;
    Ok(Some(bytes))
}

/// A replacement must fit the same bound as the file the next invocation opens.
fn check_size(size: usize) -> io::Result<()> {
    if u64::try_from(size).map_or(true, |length| length > MAX_FILE_BYTES) {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "the file exceeds 1 MiB",
        ));
    }
    Ok(())
}

/// Replaces `path` atomically. Its parent directory must exist.
pub(crate) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    check_size(bytes.len())?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut staged = NamedTempFile::new_in(parent)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// Holds an exclusive advisory lock on `path` until the returned file is dropped.
pub(crate) fn lock(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.lock()?;
    Ok(file)
}
