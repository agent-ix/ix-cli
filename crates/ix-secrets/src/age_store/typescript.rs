// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Detection of a TypeScript `ix` that the operator can still start (FR-204).

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};

use ix_trace_rs::implements;
use rustix::fs::{Mode, OFlags, open};
use serde_json::Value;

use crate::{SecretsError, SecretsErrorCode as Code};

const PACKAGE: &str = "@agent-ix/ix";
const MANIFEST: &str = "package.json";
const MAX_MANIFEST: u64 = 1024 * 1024;
const MAX_SHIM: u64 = 64 * 1024;

/// Refuses while any `ix` in `programs`, a `PATH` value, is the TypeScript version.
#[implements("FR-204-AC-6")]
pub(super) fn refuse(programs: Option<&OsStr>) -> Result<(), SecretsError> {
    let present = programs.and_then(|path| {
        ix_programs::find_programs("ix", path).find(|program| is_typescript(program))
    });
    match present {
        Some(program) => Err(SecretsError::from(Code::TypeScriptIxPresent).at(program)),
        None => Ok(()),
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Package {
    TypeScript,
    Rust,
    Other,
}

#[implements("FR-204-AC-6")]
fn is_typescript(program: &Path) -> bool {
    let Ok(target) = program.canonicalize() else {
        return false;
    };
    match owner(&target) {
        Package::TypeScript => true,
        Package::Rust => false,
        Package::Other => shim_packages(program, &target)
            .iter()
            .any(|package| manifest(package) == Some(Package::TypeScript)),
    }
}

/// The package that contains a resolved file.
fn owner(target: &Path) -> Package {
    target
        .ancestors()
        .skip(1)
        .find_map(manifest)
        .unwrap_or(Package::Other)
}

/// Classifies a package directory. A directory without a named manifest is no package.
fn manifest(directory: &Path) -> Option<Package> {
    // Without a readable manifest, the path is the only evidence of the version.
    let unreadable = || directory.ends_with(PACKAGE).then_some(Package::TypeScript);
    let Ok(bytes) = read_bounded(&directory.join(MANIFEST), MAX_MANIFEST) else {
        return unreadable();
    };
    let Ok(manifest) = serde_json::from_slice::<Value>(&bytes) else {
        return unreadable();
    };
    let Some(name) = manifest.get("name").and_then(Value::as_str) else {
        return unreadable();
    };
    Some(if name != PACKAGE {
        Package::Other
    } else if manifest.get("oclif").is_some() {
        Package::TypeScript
    } else {
        Package::Rust
    })
}

/// The directories of this package that a shell shim names.
///
/// Package managers write such a shim where they do not link. It names the package by a
/// quoted path that can start with the shim's own directory as `$basedir`.
fn shim_packages(program: &Path, target: &Path) -> Vec<PathBuf> {
    let mut bytes = Vec::new();
    let read = open_regular(target).and_then(|file| file.take(MAX_SHIM).read_to_end(&mut bytes));
    if read.is_err() || !bytes.starts_with(b"#!") {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let directory = program.parent().unwrap_or(program);
    let marker = format!("{PACKAGE}/");
    text.match_indices(&marker)
        .filter_map(|(index, _)| {
            let before = text.get(..index)?;
            let start = before.rfind(['"', '\'', ':', '\n']).map_or(0, |at| at + 1);
            let prefix = before.get(start..)?;
            // Text after a closing quote starts with a space.
            let quoted = !prefix.starts_with(char::is_whitespace)
                && before.get(..start)?.ends_with(['"', '\'', ':']);
            let prefix = if quoted {
                prefix
            } else {
                prefix.rsplit(char::is_whitespace).next().unwrap_or(prefix)
            };
            let package = Path::new(prefix).join(PACKAGE);
            Some(match package.strip_prefix("$basedir") {
                Ok(rest) => directory.join(rest),
                Err(_) => package,
            })
        })
        .collect()
}

fn read_bounded(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    // A linked checkout can have a linked manifest. Resolve it first, then require
    // the resolved path to open as a regular file without following a replacement link.
    let file = open_regular(&path.canonicalize()?)?;
    if file.metadata()?.len() > limit {
        return Err(ErrorKind::FileTooLarge.into());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_or(true, |length| length > limit) {
        return Err(ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

fn open_regular(path: &Path) -> io::Result<File> {
    let file = File::from(open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(file)
}

#[cfg(test)]
#[path = "typescript/file_admission.rs"]
mod file_admission;

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::path::Path;

    use ix_trace_rs::trace;

    use super::refuse;
    use crate::SecretsErrorCode as Code;

    const TYPESCRIPT: &str = r#"{"name":"@agent-ix/ix","oclif":{"bin":"ix"}}"#;
    const RUST: &str = r#"{"name":"@agent-ix/ix","optionalDependencies":{}}"#;

    fn program(path: &Path, contents: &str) -> std::io::Result<()> {
        fs::create_dir_all(path.parent().unwrap_or(path))?;
        fs::write(path, contents)?;
        fs::set_permissions(path, Permissions::from_mode(0o755))
    }

    /// Installs a package below `prefix` and returns the refusal for its `bin` directory.
    fn refused(prefix: &Path) -> Result<bool, Box<dyn Error>> {
        let path = std::env::join_paths([prefix.join("empty"), prefix.join("bin")])?;
        match refuse(Some(&path)) {
            Ok(()) => Ok(false),
            Err(error) => {
                assert_eq!(error.code(), Code::TypeScriptIxPresent);
                assert_eq!(error.path(), Some(prefix.join("bin/ix").as_path()));
                Ok(true)
            }
        }
    }

    #[trace("FR-204-AC-6")]
    #[test]
    fn links_and_shims_lead_to_the_package_manifest() -> Result<(), Box<dyn Error>> {
        for (manifest, expected) in [
            (Some(TYPESCRIPT), true),
            (Some(RUST), false),
            (Some("{"), true),
            (Some("{}"), true),
            (None, true),
        ] {
            let temp = tempfile::tempdir()?;
            let prefix = temp.path().canonicalize()?;
            let modules = prefix.join("lib/node modules/@agent-ix/ix");
            program(&modules.join("bin/ix.js"), "#!/usr/bin/env node\n")?;
            if let Some(manifest) = manifest {
                fs::write(modules.join("package.json"), manifest)?;
            }
            fs::create_dir(prefix.join("bin"))?;
            let ix = prefix.join("bin/ix");

            symlink("../lib/node modules/@agent-ix/ix/bin/ix.js", &ix)?;
            assert_eq!(refused(&prefix)?, expected, "link {manifest:?}");
            fs::remove_file(&ix)?;

            let absolute = modules.display();
            for shim in [
                "#!/bin/sh\nexec node  \"$basedir/../lib/node modules/@agent-ix/ix/bin/ix.js\" \"$@\"\n"
                    .to_owned(),
                format!("#!/bin/sh\nexec node '{absolute}/bin/ix.js' \"$@\"\n"),
                format!("#!/bin/sh\nexport NODE_PATH=\"/other:{absolute}/node_modules\"\n"),
            ] {
                program(&ix, &shim)?;
                assert_eq!(refused(&prefix)?, expected, "{shim} {manifest:?}");
            }
            fs::remove_file(&ix)?;
            let shim = prefix.join("shims/ix");
            program(
                &shim,
                &format!("#!/bin/sh\nexec node '{absolute}/bin/ix.js'\n"),
            )?;
            symlink("../shims/ix", &ix)?;
            assert_eq!(refused(&prefix)?, expected, "linked shim {manifest:?}");
        }
        Ok(())
    }

    #[trace("FR-204-AC-6")]
    #[test]
    fn only_an_ix_of_the_typescript_package_is_refused() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        let prefix = temp.path().canonicalize()?;
        let ix = prefix.join("bin/ix");
        assert!(refuse(None).is_ok());
        assert!(!refused(&prefix)?);
        for other in [
            "\u{7f}ELF @agent-ix/ix/bin/ix.js",
            "#!/bin/sh\nexec other\n",
        ] {
            program(&ix, other)?;
            assert!(!refused(&prefix)?, "{other}");
        }
        // A shim whose path cannot be resolved counts as the TypeScript version.
        program(&ix, "#!/bin/sh\nexec $HOME/lib/@agent-ix/ix/bin/ix.js\n")?;
        assert!(refused(&prefix)?);

        // The file of another package is not this one, whatever its name is.
        fs::write(
            prefix.join("package.json"),
            r#"{"name":"another","oclif":{}}"#,
        )?;
        program(&ix, "#!/usr/bin/env node\n")?;
        assert!(!refused(&prefix)?);
        fs::write(prefix.join("package.json"), TYPESCRIPT)?;
        assert!(refused(&prefix)?);
        fs::set_permissions(&ix, Permissions::from_mode(0o644))?;
        assert!(!refused(&prefix)?);
        Ok(())
    }
}
