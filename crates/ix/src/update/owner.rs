// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Local evidence of the package manager that owns the running binary (FR-139).

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use ix_cli_kit::self_update::{InstallSource, detect_source};
use ix_config::Environment;
use ix_marketplace::GitRevision;
use ix_trace_rs::implements;
use serde::Deserialize;

use super::npm::{self, NpmInstall};

/// Source of the official Rust package.
pub(crate) const REPOSITORY: &str = "https://github.com/agent-ix/ix-cli";
/// Package and executable name in Cargo's receipts.
const PACKAGE: &str = "ix";
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// The installation's owner, as far as local evidence proves it.
#[derive(Debug)]
pub(crate) enum Owner {
    /// Cargo would replace this binary from the official default branch.
    Cargo(CargoInstall),
    /// The operator installed a selected revision, tag or branch.
    Pinned(CargoInstall, Pin),
    /// npm would replace this binary with its global package.
    Npm(NpmInstall),
    /// The evidence is incomplete or contradictory.
    Unconfirmed(Unconfirmed),
}

/// A Cargo installation whose receipt matches the running binary.
#[derive(Debug)]
pub(crate) struct CargoInstall {
    /// Canonical path that Cargo replaces.
    pub(crate) executable: PathBuf,
    /// Install root with the receipt.
    pub(crate) root: PathBuf,
    /// Commit in both the receipt and the running binary.
    pub(crate) revision: GitRevision,
}

/// Git selector from a Cargo receipt.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Pin {
    selector: &'static str,
    value: String,
}

impl fmt::Display for Pin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}", self.selector, self.value)
    }
}

/// The first ownership fact that failed.
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum Unconfirmed {
    #[error("the running executable has no readable path")]
    Executable,
    #[error(
        "the executable is in an npm package tree, but not in a global installation of @agent-ix/ix"
    )]
    NpmPath,
    #[error("{} does not start this npm installation", .0.display())]
    NpmLink(PathBuf),
    #[error("{} does not carry the version of this binary", .0.display())]
    NpmManifest(PathBuf),
    #[error("the binary records no package version")]
    BuildVersion,
    #[error("the binary records no source commit")]
    BuildRevision,
    #[error("Cargo's install root cannot be resolved to an absolute path")]
    RootUnavailable,
    #[error("the Cargo configuration at {} cannot be evaluated", .0.display())]
    CargoConfiguration(PathBuf),
    #[error("Cargo installs into {}, not beside this executable", .0.display())]
    OutsideRoot(PathBuf),
    #[error("{} is a symbolic link, which Cargo would replace", .0.display())]
    SymbolicLink(PathBuf),
    #[error("{} has no Cargo receipt", .0.display())]
    ReceiptMissing(PathBuf),
    #[error("the Cargo receipt in {} is malformed", .0.display())]
    ReceiptInvalid(PathBuf),
    #[error("Cargo's receipt assigns the executable to another package")]
    ForeignPackage,
    #[error("Cargo's receipt names another source")]
    ForeignSource,
    #[error("Cargo's receipt records another commit than this binary")]
    RevisionMismatch,
}

impl Unconfirmed {
    /// Whether npm installed the executable.
    pub(crate) const fn is_npm(&self) -> bool {
        matches!(
            self,
            Self::NpmPath | Self::NpmLink(_) | Self::NpmManifest(_)
        )
    }
}

/// Facts about the running process.
pub(crate) struct Evidence<'a, E> {
    /// Path of the running executable.
    pub(crate) executable: &'a Path,
    /// Source revision built into the running binary.
    pub(crate) revision: &'a str,
    /// Package version built into the running binary.
    pub(crate) version: &'a str,
    /// Inherited environment.
    pub(crate) env: &'a E,
}

/// Classify the running process without starting a process or writing a file.
pub(crate) fn current() -> Owner {
    let Ok(executable) = std::env::current_exe() else {
        return Owner::Unconfirmed(Unconfirmed::Executable);
    };
    classify(&Evidence {
        executable: &executable,
        revision: env!("IX_SOURCE_REVISION"),
        version: env!("CARGO_PKG_VERSION"),
        env: &crate::config::process_env,
    })
}

/// Prove the owner from the executable and the files of its package manager.
#[implements(
    "FR-139-AC-1",
    "FR-139-AC-2",
    "FR-139-AC-3",
    "FR-139-AC-4",
    "FR-047-AC-13"
)]
pub(crate) fn classify(evidence: &Evidence<'_, impl Environment>) -> Owner {
    prove(evidence).unwrap_or_else(Owner::Unconfirmed)
}

fn prove(evidence: &Evidence<'_, impl Environment>) -> Result<Owner, Unconfirmed> {
    let executable = fs::canonicalize(evidence.executable).map_err(|_| Unconfirmed::Executable)?;
    let revision = GitRevision::try_new(evidence.revision).map_err(|_| Unconfirmed::BuildRevision);
    if detect_source(&executable) == InstallSource::Npm {
        return npm::prove(&executable, evidence.version, revision?).map(Owner::Npm);
    }
    let revision = revision?;
    let root = install_root(evidence.env)?;
    let owned = root
        .join("bin")
        .join(format!("{PACKAGE}{}", std::env::consts::EXE_SUFFIX));
    if fs::canonicalize(&owned).ok().as_ref() != Some(&executable) {
        return Err(Unconfirmed::OutsideRoot(root));
    }
    if owned.is_symlink() {
        return Err(Unconfirmed::SymbolicLink(owned));
    }
    let receipt = read_receipt(&root)?;
    if receipt.revision != revision {
        return Err(Unconfirmed::RevisionMismatch);
    }
    let install = CargoInstall {
        executable,
        root,
        revision,
    };
    Ok(match receipt.pin {
        Some(pin) => Owner::Pinned(install, pin),
        None => Owner::Cargo(install),
    })
}

/// Cargo's record of the official package.
#[derive(Debug)]
pub(crate) struct Receipt {
    /// Installed commit.
    pub(crate) revision: GitRevision,
    /// Selector that the operator installed with.
    pub(crate) pin: Option<Pin>,
}

// Cargo owns this file and can add members.
#[derive(Deserialize)]
struct CargoReceipts {
    #[serde(default)]
    v1: BTreeMap<String, Vec<String>>,
}

/// Read the receipt for the `ix` executable under `root`.
#[implements("FR-139-AC-1", "FR-139-AC-3")]
pub(crate) fn read_receipt(root: &Path) -> Result<Receipt, Unconfirmed> {
    let path = root.join(".crates.toml");
    let invalid = || Unconfirmed::ReceiptInvalid(root.to_owned());
    let text = match read_text(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(Unconfirmed::ReceiptMissing(root.to_owned()));
        }
        Err(_) => return Err(invalid()),
    };
    let receipts: CargoReceipts = toml::from_str(&text).map_err(|_| invalid())?;
    let executable = format!("{PACKAGE}{}", std::env::consts::EXE_SUFFIX);
    let mut owners = receipts
        .v1
        .iter()
        .filter(|(_, executables)| executables.contains(&executable))
        .map(|(package, _)| package);
    let package = owners
        .next()
        .ok_or_else(|| Unconfirmed::ReceiptMissing(root.to_owned()))?;
    if owners.next().is_some() {
        return Err(invalid());
    }
    // A key has the form `name version (source)`.
    let (name, source) = package
        .strip_suffix(')')
        .and_then(|package| package.split_once(" ("))
        .and_then(|(package, source)| Some((package.split_once(' ')?.0, source)))
        .ok_or_else(invalid)?;
    if name != PACKAGE {
        return Err(Unconfirmed::ForeignPackage);
    }
    let source = source
        .strip_prefix("git+")
        .ok_or(Unconfirmed::ForeignSource)?;
    let (locator, revision) = source.rsplit_once('#').ok_or_else(invalid)?;
    let (repository, query) = locator
        .split_once('?')
        .map_or((locator, None), |(repository, query)| {
            (repository, Some(query))
        });
    let repository = repository.trim_end_matches('/');
    let repository = repository.strip_suffix(".git").unwrap_or(repository);
    if !repository.eq_ignore_ascii_case(REPOSITORY) {
        return Err(Unconfirmed::ForeignSource);
    }
    Ok(Receipt {
        revision: GitRevision::try_new(revision).map_err(|_| invalid())?,
        pin: query
            .map(|query| parse_pin(query).ok_or_else(invalid))
            .transpose()?,
    })
}

fn parse_pin(query: &str) -> Option<Pin> {
    let (name, value) = query.split_once('=')?;
    let selector = ["rev", "tag", "branch"]
        .into_iter()
        .find(|selector| *selector == name)?;
    (!value.is_empty()).then(|| Pin {
        selector,
        value: value.to_owned(),
    })
}

/// Resolve the root that `cargo install` uses for a Git source.
///
/// Cargo then reads its configuration from its home directory, not from the
/// caller's working directory.
#[implements("FR-139-AC-2", "FR-139-AC-4")]
fn install_root(env: &impl Environment) -> Result<PathBuf, Unconfirmed> {
    if let Some(root) = env.var("CARGO_INSTALL_ROOT") {
        return absolute(root.into());
    }
    let cargo_home = env
        .var("CARGO_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env.var(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .filter(|home| !home.is_empty())
                .map(PathBuf::from)
                .or_else(std::env::home_dir)
                .map(|home| home.join(".cargo"))
        })
        .ok_or(Unconfirmed::RootUnavailable)
        .and_then(absolute)?;
    let directories = cargo_home
        .ancestors()
        .map(|directory| directory.join(".cargo"))
        .chain([cargo_home.clone()]);
    for directory in directories {
        // Cargo prefers the older name when both exist.
        for name in ["config", "config.toml"] {
            let path = directory.join(name);
            match configured_root(&path) {
                Ok(ConfiguredRoot::Set(root)) => {
                    let base = directory
                        .parent()
                        .ok_or_else(|| Unconfirmed::CargoConfiguration(path.clone()))?;
                    return Ok(base.join(root));
                }
                Ok(ConfiguredRoot::Unset) => break,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return Err(Unconfirmed::CargoConfiguration(path)),
            }
        }
    }
    Ok(cargo_home)
}

fn absolute(path: PathBuf) -> Result<PathBuf, Unconfirmed> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(Unconfirmed::RootUnavailable)
    }
}

enum ConfiguredRoot {
    Set(PathBuf),
    Unset,
}

/// Read `install.root`. An `include` can hide a root, so it is an error here.
fn configured_root(path: &Path) -> io::Result<ConfiguredRoot> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    let text = read_text(path)?;
    let document: toml::Table = toml::from_str(&text).map_err(|_| invalid())?;
    if document.contains_key("include") {
        return Err(invalid());
    }
    let Some(install) = document.get("install") else {
        return Ok(ConfiguredRoot::Unset);
    };
    match install.as_table().ok_or_else(invalid)?.get("root") {
        Some(root) => Ok(ConfiguredRoot::Set(
            root.as_str().ok_or_else(invalid)?.into(),
        )),
        None => Ok(ConfiguredRoot::Unset),
    }
}

pub(super) fn read_text(path: &Path) -> io::Result<String> {
    // A directory or a special file is a readable path without file contents.
    if !fs::metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut text = String::new();
    File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_string(&mut text)?;
    if u64::try_from(text.len()).map_or(true, |length| length > MAX_FILE_BYTES) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::ffi::OsString;

    use ix_trace_rs::trace;

    use super::*;

    const REVISION: &str = "1111111111111111111111111111111111111111";
    const OTHER: &str = "2222222222222222222222222222222222222222";

    struct Fixture(tempfile::TempDir);

    impl Fixture {
        /// A Cargo home with the executable and the receipt of a plain Git install.
        fn new() -> Self {
            let fixture = Self(tempfile::tempdir().unwrap());
            for root in ["nested/home", "other"] {
                fs::create_dir_all(fixture.path(root).join("bin")).unwrap();
                fs::write(fixture.executable(root), "binary").unwrap();
            }
            fixture.receipt(
                "nested/home",
                &format!("ix 0.1.0 (git+{REPOSITORY}#{REVISION})"),
            );
            fixture
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.path().canonicalize().unwrap().join(name)
        }

        fn executable(&self, root: &str) -> PathBuf {
            self.path(root)
                .join("bin")
                .join(format!("ix{}", std::env::consts::EXE_SUFFIX))
        }

        fn receipt(&self, root: &str, package: &str) {
            let executable = format!("ix{}", std::env::consts::EXE_SUFFIX);
            fs::write(
                self.path(root).join(".crates.toml"),
                format!("[v1]\n\"tool 1.0.0 (registry+https://example.test)\" = [\"tool\"]\n\"{package}\" = [\"{executable}\"]\n"),
            )
            .unwrap();
        }

        fn classify(&self, executable: &Path, env: &[(&str, PathBuf)]) -> Owner {
            classify(&Evidence {
                executable,
                revision: REVISION,
                version: "0.1.0",
                env: &|name: &str| -> Option<OsString> {
                    env.iter()
                        .find(|(key, _)| *key == name)
                        .map(|(_, value)| value.clone().into())
                        .or_else(|| (name == "CARGO_HOME").then(|| self.path("nested/home").into()))
                },
            })
        }

        fn reason(&self, executable: &Path, env: &[(&str, PathBuf)]) -> Unconfirmed {
            match self.classify(executable, env) {
                Owner::Unconfirmed(reason) => reason,
                owner => panic!("expected an unconfirmed owner, got {owner:?}"),
            }
        }
    }

    #[trace("FR-139-AC-1")]
    #[test]
    fn a_matching_receipt_at_the_effective_root_confirms_cargo() {
        let fixture = Fixture::new();
        for source in [
            REPOSITORY.to_owned(),
            format!("{REPOSITORY}.git"),
            format!("{REPOSITORY}/"),
        ] {
            fixture.receipt(
                "nested/home",
                &format!("ix 0.1.0 (git+{source}#{REVISION})"),
            );
            let Owner::Cargo(install) = fixture.classify(&fixture.executable("nested/home"), &[])
            else {
                panic!("{source} must confirm Cargo");
            };
            assert_eq!(install.executable, fixture.executable("nested/home"));
            assert_eq!(install.root, fixture.path("nested/home"));
            assert_eq!(install.revision.as_str(), REVISION);
        }
    }

    #[trace("FR-139-AC-1")]
    #[test]
    fn each_failed_fact_leaves_the_installation_unconfirmed_with_its_reason() {
        let fixture = Fixture::new();
        let home = fixture.path("nested/home");
        let executable = fixture.executable("nested/home");

        assert_eq!(
            fixture.reason(&fixture.executable("other"), &[]),
            Unconfirmed::OutsideRoot(home.clone())
        );
        assert_eq!(
            fixture.reason(&fixture.path("absent"), &[]),
            Unconfirmed::Executable
        );
        let npm = fixture.path("node_modules/@agent-ix/ix");
        fs::create_dir_all(npm.parent().unwrap()).unwrap();
        fs::write(&npm, "binary").unwrap();
        assert_eq!(fixture.reason(&npm, &[]), Unconfirmed::NpmPath);

        for (package, expected) in [
            (
                format!("other 0.1.0 (git+{REPOSITORY}#{REVISION})"),
                Unconfirmed::ForeignPackage,
            ),
            (
                format!("ix 0.1.0 (git+https://github.com/fork/ix-cli#{REVISION})"),
                Unconfirmed::ForeignSource,
            ),
            (
                "ix 0.1.0 (registry+https://github.com/rust-lang/crates.io-index)".to_owned(),
                Unconfirmed::ForeignSource,
            ),
            (
                format!("ix 0.1.0 (git+{REPOSITORY}#{OTHER})"),
                Unconfirmed::RevisionMismatch,
            ),
            (
                format!("ix 0.1.0 (git+{REPOSITORY})"),
                Unconfirmed::ReceiptInvalid(home.clone()),
            ),
            (
                format!("ix 0.1.0 (git+{REPOSITORY}?unknown=x#{REVISION})"),
                Unconfirmed::ReceiptInvalid(home.clone()),
            ),
        ] {
            fixture.receipt("nested/home", &package);
            assert_eq!(fixture.reason(&executable, &[]), expected, "{package}");
        }

        let receipts = home.join(".crates.toml");
        fs::write(&receipts, "[v1\n").unwrap();
        assert_eq!(
            fixture.reason(&executable, &[]),
            Unconfirmed::ReceiptInvalid(home.clone())
        );
        fs::write(&receipts, "[v1]\n").unwrap();
        assert_eq!(
            fixture.reason(&executable, &[]),
            Unconfirmed::ReceiptMissing(home.clone())
        );
        fs::remove_file(&receipts).unwrap();
        assert_eq!(
            fixture.reason(&executable, &[]),
            Unconfirmed::ReceiptMissing(home)
        );
        let owner = classify(&Evidence {
            executable: &executable,
            revision: "unknown",
            version: "0.1.0",
            env: &|_: &str| None,
        });
        assert!(matches!(
            owner,
            Owner::Unconfirmed(Unconfirmed::BuildRevision)
        ));
    }

    #[cfg(unix)]
    #[trace("FR-139-AC-1")]
    #[test]
    fn a_link_in_the_install_root_is_not_owned_by_cargo() {
        let fixture = Fixture::new();
        let link = fixture.executable("nested/home");
        let target = fixture.executable("other");
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        for executable in [&link, &target] {
            assert_eq!(
                fixture.reason(executable, &[]),
                Unconfirmed::SymbolicLink(link.clone())
            );
        }
    }

    #[trace("FR-139-AC-2")]
    #[test]
    fn the_install_root_follows_cargo_precedence_from_its_home() {
        let fixture = Fixture::new();
        let home = fixture.executable("nested/home");
        let other = fixture.executable("other");
        fixture.receipt("other", &format!("ix 0.1.0 (git+{REPOSITORY}#{REVISION})"));
        // Each file is nearer to the start of the search than the one before it.
        let configurations = [
            fixture.path("nested/home/config.toml"),
            fixture.path(".cargo/config.toml"),
            fixture.path("nested/home/.cargo/config.toml"),
        ];
        for (index, configuration) in configurations.iter().enumerate() {
            fs::create_dir_all(configuration.parent().unwrap()).unwrap();
            let (selected, rejected) = if index % 2 == 0 {
                (&other, &home)
            } else {
                (&home, &other)
            };
            let root = selected.parent().and_then(Path::parent).unwrap();
            fs::write(
                configuration,
                format!("[install]\nroot = '{}'\n", root.display()),
            )
            .unwrap();
            assert!(
                matches!(fixture.classify(selected, &[]), Owner::Cargo(_)),
                "{configuration:?}"
            );
            assert!(matches!(
                fixture.reason(rejected, &[]),
                Unconfirmed::OutsideRoot(_)
            ));
        }
        let flag = [("CARGO_INSTALL_ROOT", fixture.path("nested/home"))];
        assert!(matches!(fixture.classify(&home, &flag), Owner::Cargo(_)));

        // A relative root starts at the directory that holds `.cargo`.
        let nearest = &configurations[2];
        fs::write(nearest, "[install]\nroot = \"../../other\"\n").unwrap();
        assert!(matches!(fixture.classify(&other, &[]), Owner::Cargo(_)));

        for malformed in ["[install\n", "include = [\"more.toml\"]\n", "install = 1\n"] {
            fs::write(nearest, malformed).unwrap();
            assert_eq!(
                fixture.reason(&home, &[]),
                Unconfirmed::CargoConfiguration(nearest.clone()),
                "{malformed}"
            );
        }
        for name in ["CARGO_INSTALL_ROOT", "CARGO_HOME"] {
            fs::remove_file(nearest).ok();
            assert_eq!(
                fixture.reason(&home, &[(name, PathBuf::from("nested/home"))]),
                Unconfirmed::RootUnavailable
            );
        }
    }

    #[trace("FR-139-AC-3")]
    #[test]
    fn a_receipt_selector_is_a_pin() {
        let fixture = Fixture::new();
        for (query, display) in [
            (format!("rev={REVISION}"), format!("rev {REVISION}")),
            ("tag=v1.2.3".to_owned(), "tag v1.2.3".to_owned()),
            ("branch=next".to_owned(), "branch next".to_owned()),
        ] {
            fixture.receipt(
                "nested/home",
                &format!("ix 0.1.0 (git+{REPOSITORY}?{query}#{REVISION})"),
            );
            let Owner::Pinned(_, pin) = fixture.classify(&fixture.executable("nested/home"), &[])
            else {
                panic!("{query} must be a pin");
            };
            assert_eq!(pin.to_string(), display);
        }
    }
}
