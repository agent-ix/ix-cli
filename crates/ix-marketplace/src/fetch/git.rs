// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Reads one index from a pinned Git revision in an isolated bare repository (FR-072).

use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Seek};
use std::path::Path;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use process_wrap::std::CommandWrap;
#[cfg(windows)]
use process_wrap::std::JobObject;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;

use crate::fetch::{FETCH_TIMEOUT, fetch_failed, timed_out};
use crate::index::index_too_large;
use crate::storage::read_bounded;
use crate::{CatalogError, GitRevision, HttpsEndpoint, INDEX_FILENAME, MAX_INDEX_BYTES};

pub(super) fn fetch(
    repository: &HttpsEndpoint,
    revision: &GitRevision,
) -> Result<Vec<u8>, CatalogError> {
    let deadline = Instant::now() + FETCH_TIMEOUT;
    let temporary = tempfile::tempdir().map_err(git_io)?;
    let git = Git::new(temporary.path(), deadline)?;
    let object_format = if revision.as_str().len() == 40 {
        "--object-format=sha1"
    } else {
        "--object-format=sha256"
    };
    git.output(&["init", "--bare", "--template=", object_format, "."], 4096)?;
    git.output(
        &[
            "fetch",
            "--quiet",
            "--depth=1",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--no-auto-maintenance",
            "--",
            repository.as_str(),
            revision.as_str(),
        ],
        4096,
    )?;
    git.read_index(revision)
}

struct Git<'a> {
    directory: &'a Path,
    deadline: Instant,
    executable_path: OsString,
}

impl<'a> Git<'a> {
    fn new(directory: &'a Path, deadline: Instant) -> Result<Self, CatalogError> {
        let path = env::var_os("PATH")
            .ok_or_else(|| fetch_failed("Git executable path is unavailable"))?;
        let executable_path =
            env::join_paths(env::split_paths(&path).filter(|directory| directory.is_absolute()))
                .map_err(|_| fetch_failed("Git executable path is invalid"))?;
        if executable_path.is_empty() {
            return Err(fetch_failed(
                "Git executable path contains no absolute directories",
            ));
        }
        Ok(Self {
            directory,
            deadline,
            executable_path,
        })
    }

    fn read_index(&self, revision: &GitRevision) -> Result<Vec<u8>, CatalogError> {
        let commit = format!("{}^{{commit}}", revision.as_str());
        let found = self.output(&["rev-parse", "--verify", &commit], 128)?;
        if str::from_utf8(&found).ok().map(str::trim) != Some(revision.as_str()) {
            return Err(fetch_failed(
                "Git catalog revision is not the requested commit",
            ));
        }
        let tree_entry = self.output(&["ls-tree", revision.as_str(), "--", INDEX_FILENAME], 256)?;
        let tree_entry = str::from_utf8(&tree_entry)
            .map_err(|_| fetch_failed("invalid Git catalog tree entry"))?;
        if !tree_entry.starts_with("100644 blob ") && !tree_entry.starts_with("100755 blob ") {
            return Err(fetch_failed(
                "Git catalog index must be a regular tracked file",
            ));
        }
        let path = format!("{}:{INDEX_FILENAME}", revision.as_str());
        let bytes = self.output(&["cat-file", "-s", &path], 128)?;
        let size: usize = str::from_utf8(&bytes)
            .ok()
            .and_then(|size| size.trim().parse().ok())
            .ok_or_else(|| fetch_failed("invalid Git catalog blob size"))?;
        if size > MAX_INDEX_BYTES {
            return Err(index_too_large());
        }
        self.output(&["cat-file", "blob", &path], MAX_INDEX_BYTES)
    }

    fn output(&self, args: &[&str], limit: usize) -> Result<Vec<u8>, CatalogError> {
        if Instant::now() >= self.deadline {
            return Err(timed_out("git"));
        }
        let mut output = tempfile::tempfile_in(self.directory).map_err(git_io)?;
        let stdout = output.try_clone().map_err(git_io)?;
        let mut command = self.command(stdout);
        command.command_mut().args(args);
        let mut child = command.spawn().map_err(git_io)?;
        let exit = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < self.deadline => {
                    thread::sleep(Duration::from_millis(10))
                }
                status => {
                    let killed = child.kill();
                    let reaped = child.wait();
                    killed.and(reaped).map_err(git_io)?;
                    return Err(status.err().map_or_else(|| timed_out("git"), git_io));
                }
            }
        };
        if !exit.success() {
            return Err(fetch_failed("Git catalog read failed"));
        }
        output.rewind().map_err(git_io)?;
        read_bounded(output, limit)
    }

    fn command(&self, stdout: File) -> CommandWrap {
        let mut command = CommandWrap::with_new("git", |command| {
            command
                .current_dir(self.directory)
                .env_clear()
                .env("PATH", &self.executable_path)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env(
                    "GIT_CONFIG_GLOBAL",
                    self.directory.join("disabled-global-config"),
                )
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_NO_LAZY_FETCH", "1")
                .args([
                    "-c",
                    "http.followRedirects=false",
                    "-c",
                    "http.proxy=",
                    "-c",
                    "credential.helper=",
                    "-c",
                    "protocol.allow=never",
                    "-c",
                    "protocol.https.allow=always",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::null());
        });
        #[cfg(unix)]
        command.wrap(ProcessGroup::leader());
        #[cfg(windows)]
        command.wrap(JobObject);
        command
    }
}

fn git_io(error: io::Error) -> CatalogError {
    fetch_failed("could not run isolated Git catalog transport")
        .with_context("io", error.kind().to_string())
}
