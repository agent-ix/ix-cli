// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The final name must first appear as a move of the complete tree.

use ix_trace_rs::trace;
use std::fs;
use std::io;

use super::publish_directory;

#[trace("FR-147-AC-1", "FR-147-AC-3")]
#[test]
fn a_competing_empty_directory_wins_the_final_publish_race() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let staged = root.path().join("staged");
    let target = root.path().join("target");
    fs::create_dir(&staged)?;
    fs::write(staged.join("marker"), b"ready")?;
    // The other writer arrives after the caller's last vacancy check.
    fs::create_dir(&target)?;
    let Err(refusal) = publish_directory(&staged, &target) else {
        return Err(io::Error::other("replaced the user's empty directory"));
    };
    assert_eq!(refusal.kind(), io::ErrorKind::AlreadyExists);
    assert!(fs::read_dir(&target)?.next().is_none());
    assert_eq!(fs::read(staged.join("marker"))?, b"ready");
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[trace("FR-147-AC-1", "FR-147-AC-3")]
fn the_destination_first_appears_as_the_complete_rename() -> io::Result<()> {
    use rustix::fs::inotify::{self, CreateFlags, ReadFlags, Reader, WatchFlags};
    use std::mem::MaybeUninit;
    let output = tempfile::tempdir()?;
    let staging = tempfile::tempdir_in(output.path())?;
    let project = staging.path().join("demo");
    fs::create_dir(&project)?;
    fs::write(project.join("marker"), b"ready")?;
    // Observe the whole syscall sequence synchronously, including a claim that
    // a later rename would hide from a check of only the resulting directory.
    let watch = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC)?;
    inotify::add_watch(
        &watch,
        output.path(),
        WatchFlags::CREATE | WatchFlags::MOVED_TO,
    )?;
    publish_directory(&project, &output.path().join("demo"))?;
    let mut buffer = [MaybeUninit::uninit(); 1024];
    let mut events = Reader::new(watch, &mut buffer);
    let first = events.next()?;
    assert_eq!(first.file_name(), Some(c"demo"));
    assert!(first.events().contains(ReadFlags::MOVED_TO));
    assert_eq!(fs::read(output.path().join("demo/marker"))?, b"ready");
    Ok(())
}
