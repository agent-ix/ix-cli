// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Pinned template repositories, their cache and their structure (FR-146).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ix_module::manifest::ElementContribution;
use ix_trace_rs::implements;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::files;
use crate::tools::run_captured;
use crate::{ElementEntry, ElementError, ElementErrorCode, Tools};

const DECLARATION: &str = "cookiecutter.json";
/// Reference to the commit of the last successful online use.
const HEAD_REF: &str = "refs/ix/head";
/// Directory name of a checkout. Cookiecutter names its replay file after it, so a
/// fixed name keeps one replay file.
const CHECKOUT: &str = "ix-element";
/// Overrides attributes in the template, so committed bytes are written unchanged.
const EXACT_ATTRIBUTES: &str = "* -text -ident -filter !working-tree-encoding\n";

/// Whether a template operation can contact its repository.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TemplateAccess {
    /// Resolve and fetch from the repository when needed.
    Online,
    /// Use the cache only.
    Offline,
}

/// Exact template files in a private directory that is removed on drop.
#[derive(Debug)]
pub struct TemplateCheckout {
    _temporary: TempDir,
    root: PathBuf,
    name: String,
    /// Cached repository and commit to keep for offline use after a successful use.
    selected: Option<(PathBuf, String)>,
}

impl TemplateCheckout {
    /// Returns the template root.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the template repository name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Makes a commit selected online the one that offline use selects.
    #[implements("FR-146-AC-6")]
    pub(crate) fn keep_for_offline(&self, tools: &Tools) -> Result<(), ElementError> {
        let Some((repository, revision)) = &self.selected else {
            return Ok(());
        };
        let mut command = cached(tools, repository);
        command.args(["update-ref", HEAD_REF, revision]);
        require(&mut command, || {
            ElementError::new(
                ElementErrorCode::StorageFailed,
                "The template commit could not be recorded for offline use.",
            )
            .with_context("path", repository.display().to_string())
        })
    }
}

/// Bare repositories of element templates below one cache root.
#[derive(Clone, Debug)]
pub struct TemplateStore<'a> {
    directory: PathBuf,
    tools: &'a Tools,
}

impl<'a> TemplateStore<'a> {
    /// Selects the IX cache root without reading or creating it.
    #[must_use]
    pub fn new(cache_root: &Path, tools: &'a Tools) -> Self {
        Self {
            directory: cache_root.join("elements").join("templates"),
            tools,
        }
    }

    /// Pins a tap element to its repository's current commit, or offline to the commit
    /// of its last successful online use, and writes that commit's files.
    ///
    /// # Errors
    /// Returns `element_template_unavailable` when the repository cannot be read, or
    /// `element_offline_missing` when it was never used successfully online.
    #[implements("FR-146-AC-1")]
    pub fn select(
        &self,
        element: &ElementEntry,
        access: TemplateAccess,
    ) -> Result<TemplateCheckout, ElementError> {
        let url = element.repository();
        let repository = self.repository(url);
        let (revision, selected) = match access {
            TemplateAccess::Online => {
                let revision = self.remote_head(url)?;
                (revision.clone(), Some((repository, revision)))
            }
            TemplateAccess::Offline => {
                let revision = self.commit(&repository, HEAD_REF)?;
                (revision.ok_or_else(|| offline_missing(url))?, None)
            }
        };
        let checkout = self.checkout(&element.pinned(revision), access)?;
        Ok(TemplateCheckout {
            selected,
            ..checkout
        })
    }

    /// Writes the exact files of a pinned template to a private directory.
    ///
    /// # Errors
    /// Returns a template or missing-cache error.
    #[implements("FR-146-AC-1", "FR-146-AC-5")]
    pub fn checkout(
        &self,
        template: &ElementContribution,
        access: TemplateAccess,
    ) -> Result<TemplateCheckout, ElementError> {
        self.acquire(template, access)?;
        let url = &template.repository;
        let temporary = |error| ElementError::storage("create", &std::env::temp_dir(), &error);
        let index = tempfile::tempdir().map_err(temporary)?;
        let files = tempfile::tempdir().map_err(temporary)?;
        let root = files.path().join(CHECKOUT);
        fs::create_dir(&root).map_err(temporary)?;
        let repository = self.repository(url);
        let tree = template.directory.as_ref().map_or_else(
            || template.revision.clone(),
            |directory| format!("{}:{directory}", template.revision),
        );
        for arguments in [["read-tree", &tree], ["checkout-index", "--all"]] {
            let mut command = cached(self.tools, &repository);
            command
                .args(arguments)
                .env("GIT_INDEX_FILE", index.path().join("index"))
                .env("GIT_WORK_TREE", &root)
                .current_dir(&root);
            require(&mut command, || {
                unavailable(url, "The pinned template directory could not be read.")
            })?;
        }
        Ok(TemplateCheckout {
            _temporary: files,
            root,
            name: repository_name(url).to_owned(),
            selected: None,
        })
    }

    /// Makes the pinned commit available in the cache.
    #[implements("FR-146-AC-7")]
    fn acquire(
        &self,
        template: &ElementContribution,
        access: TemplateAccess,
    ) -> Result<(), ElementError> {
        let ElementContribution {
            repository: url,
            revision,
            ..
        } = template;
        // Both values become Git arguments.
        if !(url.starts_with("https://") || url.starts_with("ssh://")) || !object_id(revision) {
            return Err(ElementError::new(
                ElementErrorCode::TemplateInvalid,
                "A template needs an HTTPS or SSH repository and a full commit ID.",
            ));
        }
        let repository = self.repository(url);
        let pin = format!("refs/ix/pins/{revision}");
        // An annotated tag resolves to a commit other than the declared object.
        let require_commit = |commit: Option<&String>| {
            if commit == Some(revision) {
                Ok(())
            } else {
                Err(unavailable(url, "The pinned object is not a commit."))
            }
        };
        if let Some(commit) = self.commit(&repository, &pin)? {
            return require_commit(Some(&commit));
        }
        if access == TemplateAccess::Offline {
            return Err(offline_missing(url));
        }
        fs::create_dir_all(&self.directory)
            .map_err(|error| ElementError::storage("create", &self.directory, &error))?;
        let lock = repository.with_extension("lock");
        let _lock =
            files::lock(&lock).map_err(|error| ElementError::storage("lock", &lock, &error))?;
        self.initialize(&repository, revision)?;
        let mut command = self.remote();
        command
            .arg("--git-dir")
            .arg(&repository)
            .args([
                "fetch",
                "--quiet",
                "--depth=1",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "--no-auto-gc",
                "--",
                url,
            ])
            .arg(format!("+{revision}:{pin}"));
        require(&mut command, || {
            unavailable(url, "The pinned commit could not be fetched.")
        })?;
        require_commit(self.commit(&repository, &pin)?.as_ref())
    }

    fn initialize(&self, repository: &Path, revision: &str) -> Result<(), ElementError> {
        let format = if revision.len() == 64 {
            "sha256"
        } else {
            "sha1"
        };
        let mut command = self.tools.isolated_git();
        command
            .args(["init", "--quiet", "--bare", "--template="])
            .arg(format!("--object-format={format}"))
            .arg(repository);
        require(&mut command, || {
            ElementError::new(
                ElementErrorCode::StorageFailed,
                "The template cache could not be created.",
            )
            .with_context("path", repository.display().to_string())
        })?;
        let info = repository.join("info");
        fs::create_dir_all(&info)
            .and_then(|()| files::replace(&info.join("attributes"), EXACT_ATTRIBUTES.as_bytes()))
            .map_err(|error| ElementError::storage("write", &info, &error))
    }

    fn remote_head(&self, url: &str) -> Result<String, ElementError> {
        let mut command = self.remote();
        command.args(["ls-remote", "--", url, "HEAD"]);
        let output = run_captured(&mut command)?;
        String::from_utf8(output.stdout)
            .ok()
            .filter(|_| output.status.success())
            .and_then(|listing| listing.split_whitespace().next().map(str::to_owned))
            .filter(|revision| object_id(revision))
            .ok_or_else(|| unavailable(url, "Its default branch could not be read."))
    }

    /// Returns the commit that `reference` names in a cached repository.
    fn commit(&self, repository: &Path, reference: &str) -> Result<Option<String>, ElementError> {
        if !repository.is_dir() {
            return Ok(None);
        }
        let mut command = cached(self.tools, repository);
        command.args(["rev-parse", "--verify", "--quiet"]);
        command.arg(format!("{reference}^{{commit}}"));
        let output = run_captured(&mut command)?;
        Ok(String::from_utf8(output.stdout)
            .ok()
            .filter(|_| output.status.success())
            .map(|revision| revision.trim_end().to_owned()))
    }

    /// Git for one transfer. The operator's credentials apply and nothing prompts on
    /// the terminal.
    fn remote(&self) -> Command {
        let mut command = self.tools.git();
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("SSH_ASKPASS_REQUIRE", "force")
            .args(["-c", "core.hooksPath=/dev/null"]);
        command
    }

    fn repository(&self, url: &str) -> PathBuf {
        self.directory.join(hex::encode(Sha256::digest(url)))
    }
}

/// Git bound to one cached repository.
fn cached(tools: &Tools, repository: &Path) -> Command {
    let mut command = tools.isolated_git();
    command.env("GIT_DIR", repository);
    command
}

fn require(
    command: &mut Command,
    failed: impl FnOnce() -> ElementError,
) -> Result<(), ElementError> {
    let output = run_captured(command)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(failed())
    }
}

fn object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn repository_name(url: &str) -> &str {
    let name = url.rsplit('/').next().unwrap_or(url);
    name.strip_suffix(".git").unwrap_or(name)
}

fn unavailable(url: &str, reason: &str) -> ElementError {
    ElementError::new(
        ElementErrorCode::TemplateUnavailable,
        format!("Template repository {url} is unavailable. {reason}"),
    )
    .with_context("repository", url)
}

fn offline_missing(url: &str) -> ElementError {
    ElementError::new(
        ElementErrorCode::OfflineMissing,
        format!("Template repository {url} has no cached copy of the selected commit."),
    )
    .with_context("repository", url)
}

/// Checks the structure that IX requires before it starts the renderer.
///
/// # Errors
/// Returns `element_template_invalid` for a missing declaration, an ambiguous project
/// directory or a link that leaves the template.
#[implements("FR-146-AC-3")]
pub fn validate_template(root: &Path) -> Result<(), ElementError> {
    inspect(root).map(drop)
}

/// Validates a template and returns its declaration.
pub(crate) fn inspect(root: &Path) -> Result<Map<String, Value>, ElementError> {
    let invalid = |reason: &str| {
        ElementError::new(
            ElementErrorCode::TemplateInvalid,
            format!("The template is invalid. {reason}"),
        )
    };
    let unreadable = |_| invalid("Its files could not be read.");
    let declaration = root.join(DECLARATION);
    if !declaration
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file())
    {
        return Err(invalid("It has no regular cookiecutter.json."));
    }
    let bytes = files::read(&declaration)
        .map_err(unreadable)?
        .unwrap_or_default();
    let variables: Map<String, Value> = serde_json::from_slice(&bytes)
        .map_err(|_| invalid("cookiecutter.json is not a JSON object."))?;
    if !variables.contains_key("project_name") {
        return Err(invalid("cookiecutter.json does not declare project_name."));
    }

    let canonical = root.canonicalize().map_err(unreadable)?;
    let mut projects = 0_usize;
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).map_err(unreadable)? {
            let entry = entry.map_err(unreadable)?;
            let kind = entry.file_type().map_err(unreadable)?;
            if directory == root && project_expression(&entry.file_name().to_string_lossy()) {
                if !kind.is_dir() {
                    return Err(invalid("Its project entry is not a directory."));
                }
                projects += 1;
            }
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_symlink()
                && !path
                    .canonicalize()
                    .is_ok_and(|target| target.starts_with(&canonical))
            {
                return Err(invalid("A symbolic link does not resolve inside it."));
            }
        }
    }
    if projects != 1 {
        return Err(invalid(
            "It needs exactly one cookiecutter project directory.",
        ));
    }
    Ok(variables)
}

/// Reports whether `text` holds an opening delimiter that the declaration sets for its
/// expressions, statements or comments.
#[implements("FR-147-AC-2")]
pub(crate) fn sets_delimiter(declaration: &Map<String, Value>, text: &str) -> bool {
    declaration
        .get("_jinja2_env_vars")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(name, _)| name.ends_with("_start_string") || name.ends_with("_prefix"))
        .filter_map(|(_, value)| value.as_str())
        .any(|delimiter| !delimiter.is_empty() && text.contains(delimiter))
}

/// Matches the entries that cookiecutter considers as the project directory.
fn project_expression(name: &str) -> bool {
    name.contains("{{") && name.contains("cookiecutter") && name.contains("}}")
}
