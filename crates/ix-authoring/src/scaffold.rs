// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Creation of a module directory that already validates (FR-135).

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use ix_marketplace::TargetPlatform;
use ix_module::manifest::{
    CommandContribution, CommandRoute, Compatibility, ConfigDeclaration, ConfigKind, DispatchMode,
    Executable, MANIFEST_FILE, MANIFEST_VERSION, ModuleId, ModuleManifest, ServerContribution,
};
use ix_trace_rs::implements;
use semver::{Comparator, Op, Version, VersionReq};
use serde::Serialize;

use crate::{
    AuthoringError, Expectation, FIXTURE_FILE, FixtureCase, FixtureSuite, HostSurface,
    InspectedModule,
};

/// Contribution that a new module starts with.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModuleKind {
    /// One passthrough command.
    Command,
    /// One server declaration.
    Server,
}

struct Template {
    manifest: ModuleManifest,
    entrypoint: &'static str,
    program: String,
    fixtures: Option<FixtureSuite>,
}

/// Creates `directory/<name>` for the qualified identity `id`.
///
/// # Errors
/// Returns `destination_exists` for an occupied destination, or the validation
/// failure of the requested module. No failure leaves a destination.
#[implements("FR-135-AC-1", "FR-135-AC-2")]
pub fn create_module(
    id: &str,
    kind: ModuleKind,
    directory: &Path,
    platform: &TargetPlatform,
    host: &HostSurface,
) -> Result<PathBuf, AuthoringError> {
    let id: ModuleId = id.parse()?;
    let name = id.name().to_owned();
    let destination = directory.join(&name);
    let occupied = || AuthoringError::DestinationExists(destination.display().to_string());
    if destination.symlink_metadata().is_ok() {
        return Err(occupied());
    }
    let staging = tempfile::Builder::new()
        .prefix(".ix-module-")
        .tempdir_in(directory)?;
    let module = staging.path().join(&name);
    write(&module, &Template::new(&id, kind, &host.version))?;
    InspectedModule::open(&module, platform, host)?.fixtures()?;
    publish(&module, destination)
}

#[implements("FR-135-AC-2")]
fn publish(module: &Path, destination: PathBuf) -> Result<PathBuf, AuthoringError> {
    match rename_exclusive(module, &destination) {
        Ok(()) => Ok(destination),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty | ErrorKind::NotADirectory
            ) =>
        {
            Err(AuthoringError::DestinationExists(
                destination.display().to_string(),
            ))
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    target_os = "redox"
))]
fn rename_exclusive(module: &Path, destination: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};

    renameat_with(CWD, module, CWD, destination, RenameFlags::NOREPLACE)?;
    Ok(())
}

#[cfg(windows)]
fn rename_exclusive(module: &Path, destination: &Path) -> io::Result<()> {
    // Windows refuses to replace a directory even when it is empty.
    fs::rename(module, destination)
}

#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    target_os = "redox"
)))]
fn rename_exclusive(_: &Path, _: &Path) -> io::Result<()> {
    Err(ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod publication;

impl Template {
    fn new(id: &ModuleId, kind: ModuleKind, host: &Version) -> Self {
        let name = id.name().to_owned();
        let mut manifest = ModuleManifest {
            manifest_version: MANIFEST_VERSION,
            id: id.clone(),
            version: Version::new(0, 1, 0),
            compatibility: Compatibility {
                host: VersionReq {
                    comparators: vec![Comparator {
                        op: Op::GreaterEq,
                        major: host.major,
                        minor: Some(host.minor),
                        patch: Some(host.patch),
                        pre: host.pre.clone(),
                    }],
                },
                protocols: Vec::new(),
                platforms: Vec::new(),
            },
            commands: Vec::new(),
            servers: Vec::new(),
            profiles: Vec::new(),
            elements: Vec::new(),
            bundles: Vec::new(),
            config: Vec::new(),
            secrets: Vec::new(),
        };
        match kind {
            ModuleKind::Command => {
                let entrypoint = "bin/run";
                manifest.commands.push(CommandContribution {
                    root: name.clone(),
                    routes: vec![CommandRoute {
                        path: Vec::new(),
                        help: format!("Say hello from {id}"),
                        executable: passthrough(entrypoint),
                        arguments: Vec::new(),
                        requires_config: Vec::new(),
                        requires_secrets: Vec::new(),
                    }],
                });
                Self {
                    manifest,
                    entrypoint,
                    program: format!("#!/bin/sh\necho \"Hello from {id}.\"\n"),
                    fixtures: Some(FixtureSuite {
                        cases: vec![FixtureCase::new(
                            "says hello".to_owned(),
                            vec![name],
                            Expectation::Exit(0),
                        )],
                    }),
                }
            }
            ModuleKind::Server => {
                let entrypoint = "bin/server";
                manifest.servers.push(ServerContribution {
                    name,
                    start: passthrough(entrypoint),
                    requires_config: vec!["port".to_owned()],
                    requires_secrets: Vec::new(),
                });
                manifest.config.push(ConfigDeclaration {
                    name: "port".to_owned(),
                    kind: ConfigKind::Integer,
                });
                Self {
                    manifest,
                    entrypoint,
                    program: format!(
                        "#!/bin/sh\necho \"Replace bin/server with the server of {id}.\" >&2\nexit 1\n"
                    ),
                    fixtures: None,
                }
            }
        }
    }
}

fn passthrough(entrypoint: &str) -> Executable {
    Executable {
        entrypoint: entrypoint.to_owned(),
        mode: DispatchMode::Passthrough,
    }
}

fn write(module: &Path, template: &Template) -> io::Result<()> {
    let program = module.join(template.entrypoint);
    fs::create_dir(module)?;
    if let Some(parent) = program.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&program, &template.program)?;
    allow_execution(&program)?;
    fs::write(module.join(MANIFEST_FILE), encode(&template.manifest)?)?;
    if let Some(fixtures) = &template.fixtures {
        fs::write(module.join(FIXTURE_FILE), encode(fixtures)?)?;
    }
    Ok(())
}

fn encode(document: &impl Serialize) -> io::Result<String> {
    toml::to_string(document).map_err(io::Error::other)
}

#[cfg(unix)]
fn allow_execution(program: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = program.metadata()?.permissions();
    // Grant execution to everyone whom the umask lets read the file.
    let mode = permissions.mode();
    permissions.set_mode(mode | (mode & 0o444) >> 2);
    fs::set_permissions(program, permissions)
}

#[cfg(not(unix))]
fn allow_execution(_program: &Path) -> io::Result<()> {
    Ok(())
}
