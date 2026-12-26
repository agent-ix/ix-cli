// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Lookup of executables that the operator installed.

#![forbid(unsafe_code)]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Finds the first executable file named `name` in the absolute directories of `path`.
///
/// Empty and relative entries are skipped, so the working directory supplies no program.
#[must_use]
pub fn find_program(name: &str, path: &OsStr) -> Option<PathBuf> {
    find_programs(name, path).next()
}

/// Finds every executable file named `name` in the absolute directories of `path`, in order.
///
/// Empty and relative entries are skipped, so the working directory supplies no program.
pub fn find_programs<'a>(name: &str, path: &'a OsStr) -> impl Iterator<Item = PathBuf> + use<'a> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(path)
        .filter(|directory| directory.is_absolute())
        .map(move |directory| directory.join(&file))
        .filter(|path| is_executable(path))
}

fn is_executable(path: &Path) -> bool {
    path.metadata().is_ok_and(|metadata| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            metadata.is_file()
        }
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::error::Error;
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt as _;

    use ix_trace_rs::trace;

    use super::{find_program, find_programs};

    #[trace("FR-173-AC-4")]
    #[test]
    fn only_executable_files_in_absolute_directories_match() -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        let directory = |name: &str| root.path().join(name);
        for name in ["plain", "folder/tool", "good", "later"] {
            fs::create_dir_all(directory(name))?;
        }
        for (name, mode) in [("plain", 0o644), ("good", 0o755), ("later", 0o755)] {
            let file = directory(name).join("tool");
            fs::write(&file, b"")?;
            fs::set_permissions(&file, Permissions::from_mode(mode))?;
        }
        let path = std::env::join_paths([
            "".into(),
            ".".into(),
            directory("plain"),
            directory("folder"),
            directory("good"),
            directory("later"),
        ])?;
        assert_eq!(
            find_program("tool", &path),
            Some(directory("good").join("tool"))
        );
        assert_eq!(
            find_programs("tool", &path).collect::<Vec<_>>(),
            [
                directory("good").join("tool"),
                directory("later").join("tool")
            ]
        );
        assert_eq!(find_program("other", &path), None);
        Ok(())
    }
}
