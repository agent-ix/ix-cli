// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Staged rendering, exclusive publication and optional repository steps (FR-147).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ix_trace_rs::implements;
use tempfile::TempDir;

#[cfg(all(
    test,
    any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "redox"
    )
))]
mod publication_tests;

use crate::builtin::{BuiltinRepository, ELEMENT_TOPIC};
use crate::template::{TemplateCheckout, inspect, sets_delimiter};
use crate::tools::run_visible;
use crate::{ElementError, ElementErrorCode, Project, RepositorySteps, Tools};

/// The template selected for one project.
#[derive(Debug)]
pub enum Template {
    /// Files of a pinned template repository.
    Repository {
        /// Type that selected the template.
        element_type: String,
        /// Exact template files.
        checkout: TemplateCheckout,
    },
    /// A repository rendered from files built into IX.
    BuiltIn(BuiltinRepository),
}

impl Template {
    /// Returns the directory the project is expected to use.
    fn expected_directory<'a>(&'a self, project: &'a Project) -> &'a str {
        match self {
            Self::Repository { .. } => project.name.slug(),
            Self::BuiltIn(repository) => repository.directory(),
        }
    }

    fn commit_message(&self) -> String {
        let (name, element_type) = match self {
            Self::Repository {
                element_type,
                checkout,
            } => (checkout.name(), element_type.as_str()),
            Self::BuiltIn(repository) => (repository.template(), repository.element_type()),
        };
        format!("feat: scaffold from {name} ({element_type})")
    }
}

/// Creates one repository from a selected template.
///
/// # Errors
/// Returns the failed condition. A failure before publication leaves the output
/// directory unchanged. A later failure names the published project in its context.
pub fn scaffold(
    project: &Project,
    template: &Template,
    tools: &Tools,
) -> Result<PathBuf, ElementError> {
    Stage::begin(project, template)?.complete(project, template, tools)
}

/// Refuses a destination that already exists.
///
/// # Errors
/// Returns `element_destination_occupied` with the path and its Git state.
#[implements("FR-147-AC-3")]
pub fn require_vacant(destination: &Path) -> Result<(), ElementError> {
    match destination.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ElementError::storage("inspect", destination, &error)),
        Ok(_) => Err(occupied(destination)),
    }
}

fn occupied(destination: &Path) -> ElementError {
    let (state, description) = if has_repository(destination) {
        ("present", "with a Git repository")
    } else {
        ("absent", "without a Git repository")
    };
    ElementError::new(
        ElementErrorCode::DestinationOccupied,
        format!(
            "{} already exists {description}. It was not changed.",
            destination.display()
        ),
    )
    .with_context("path", destination.display().to_string())
    .with_context("git", state)
}

fn has_repository(project: &Path) -> bool {
    project.join(".git").symlink_metadata().is_ok()
}

/// A private directory beside the destination, removed unless its project is published.
#[derive(Debug)]
pub(crate) struct Stage(TempDir);

impl Stage {
    /// Validates the template and destination, then creates the staging directory.
    pub(crate) fn begin(project: &Project, template: &Template) -> Result<Self, ElementError> {
        if let Template::Repository { checkout, .. } = template {
            let declaration = inspect(checkout.root())?;
            if sets_delimiter(&declaration, project.name.as_str()) {
                return Err(ElementError::new(
                    ElementErrorCode::NameInvalid,
                    "The project name contains an expression delimiter of this template.",
                ));
            }
        }
        let output = &project.output;
        require_vacant(&output.join(template.expected_directory(project)))?;
        fs::create_dir_all(output)
            .and_then(|()| {
                tempfile::Builder::new()
                    .prefix(".ix-elements-")
                    .tempdir_in(output)
            })
            .map(Self)
            .map_err(|error| ElementError::storage("stage a project in", output, &error))
    }

    /// Renders and publishes the project, then runs its version control steps.
    pub(crate) fn complete(
        self,
        project: &Project,
        template: &Template,
        tools: &Tools,
    ) -> Result<PathBuf, ElementError> {
        self.render(project, template, tools)?;
        let directory = self.rendered()?;
        if let Template::Repository { checkout, .. } = template {
            checkout.keep_for_offline(tools)?;
        }
        let destination = self.publish(&directory, &project.output)?;
        prepare_repository(project, template, tools, &directory, &destination)?;
        Ok(destination)
    }

    #[implements("FR-147-AC-4", "FR-147-AC-5")]
    fn render(
        &self,
        project: &Project,
        template: &Template,
        tools: &Tools,
    ) -> Result<(), ElementError> {
        let checkout = match template {
            Template::Repository { checkout, .. } => checkout,
            Template::BuiltIn(repository) => {
                return repository
                    .write(self.0.path())
                    .map_err(|error| ElementError::storage("write", self.0.path(), &error));
            }
        };
        let mut command = tools.renderer();
        command
            .arg(checkout.root())
            .args(["--no-input", "--output-dir"])
            .arg(self.0.path())
            .arg(format!("project_name={}", project.name.as_str()))
            .arg(format!("org={}", project.organization))
            .stdin(Stdio::null());
        if run_visible(&mut command)?.success() {
            Ok(())
        } else {
            Err(ElementError::new(
                ElementErrorCode::RenderFailed,
                format!("`cookiecutter` failed for template {}.", checkout.name()),
            ))
        }
    }

    /// Returns the name of the single generated directory.
    #[implements("FR-147-AC-4")]
    fn rendered(&self) -> Result<String, ElementError> {
        let unreadable = |error| ElementError::storage("read", self.0.path(), &error);
        let invalid = || {
            ElementError::new(
                ElementErrorCode::OutputInvalid,
                "The template must generate exactly one directory with a portable name.",
            )
        };
        let mut entries = fs::read_dir(self.0.path()).map_err(unreadable)?;
        let entry = entries.next().ok_or_else(invalid)?.map_err(unreadable)?;
        if entries.next().is_some() || !entry.file_type().map_err(unreadable)?.is_dir() {
            return Err(invalid());
        }
        entry
            .file_name()
            .into_string()
            .ok()
            .filter(|name| portable_name(name))
            .ok_or_else(invalid)
    }

    /// Moves the generated directory to its vacant destination.
    #[implements("FR-147-AC-1", "FR-147-AC-3")]
    fn publish(self, directory: &str, output: &Path) -> Result<PathBuf, ElementError> {
        let destination = output.join(directory);
        require_vacant(&destination)?;
        publish_directory(&self.0.path().join(directory), &destination).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                return occupied(&destination);
            }
            ElementError::new(
                ElementErrorCode::PublishFailed,
                format!("Could not publish {}.", destination.display()),
            )
            .with_context("path", destination.display().to_string())
            .with_context("io", error.kind().to_string())
        })?;
        Ok(destination)
    }
}

fn portable_name(name: &str) -> bool {
    !name.starts_with(['-', '.'])
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

/// A single no-replace move exposes the complete project, with no empty claim
/// for an interrupted process to leave at the final name.
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    target_os = "redox"
))]
fn publish_directory(staged: &Path, destination: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};

    renameat_with(CWD, staged, CWD, destination, RenameFlags::NOREPLACE).map_err(io::Error::from)
}

/// Refuse publication when an exclusive directory rename is unavailable.
#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "redox"
    ))
))]
fn publish_directory(_staged: &Path, _destination: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Renaming a directory fails on this platform when the destination exists.
#[cfg(not(unix))]
fn publish_directory(staged: &Path, destination: &Path) -> io::Result<()> {
    fs::rename(staged, destination)
}

#[implements("FR-147-AC-5", "FR-147-AC-6", "FR-148-AC-4")]
fn prepare_repository(
    project: &Project,
    template: &Template,
    tools: &Tools,
    directory: &str,
    destination: &Path,
) -> Result<(), ElementError> {
    let step = |name: &'static str, mut command: Command| {
        command.current_dir(destination);
        let reason = match run_visible(&mut command) {
            Ok(status) if status.success() => return Ok(()),
            Ok(_) => String::new(),
            Err(error) => format!(" {error}"),
        };
        Err(ElementError::new(
            ElementErrorCode::RepositoryFailed,
            format!(
                "The {name} step failed.{reason} The project was created at {}.",
                destination.display()
            ),
        )
        .with_context("path", destination.display().to_string())
        .with_context("step", name)
        .with_context("tool", command.get_program().to_string_lossy()))
    };
    if project.steps == RepositorySteps::None {
        return Ok(());
    }
    if !has_repository(destination) {
        for arguments in [
            ["init", "--quiet", "--initial-branch=main"].as_slice(),
            &["add", "--all"],
            &["commit", "--quiet", "--message", &template.commit_message()],
        ] {
            let mut command = tools.git();
            command.args(arguments);
            step("commit", command)?;
        }
    }
    if project.steps == RepositorySteps::Remote {
        let repository = format!("{}/{directory}", project.organization);
        let mut command = tools.command("gh");
        command.args(["repo", "create", &repository]).args([
            "--private",
            "--source=.",
            "--remote=origin",
            "--push",
        ]);
        step("remote", command)?;
        if matches!(template, Template::BuiltIn(repository) if repository.is_element()) {
            let mut command = tools.command("gh");
            command.args(["repo", "edit", &repository, "--add-topic", ELEMENT_TOPIC]);
            step("topic", command)?;
        }
    }
    Ok(())
}
