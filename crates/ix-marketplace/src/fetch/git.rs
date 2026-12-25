// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Reads one index from a pinned Git revision in an isolated bare repository (FR-072).

use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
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
use crate::{
    CatalogError, CatalogErrorCode, GitRevision, HttpsEndpoint, INDEX_FILENAME, MAX_INDEX_BYTES,
};

const MAX_PACK_BYTES: u64 = 64 * 1024 * 1024;

pub(super) fn fetch(
    repository: &HttpsEndpoint,
    revision: &GitRevision,
) -> Result<Vec<u8>, CatalogError> {
    let deadline = Instant::now() + FETCH_TIMEOUT;
    let temporary = tempfile::tempdir().map_err(|error| git_io(&error))?;
    let git = Git::new(temporary.path(), deadline)?;
    let object_format = if revision.as_str().len() == 40 {
        "--object-format=sha1"
    } else {
        "--object-format=sha256"
    };
    git.output(&["init", "--bare", "--template=", object_format, "."], 4096)?;
    git.run(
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
        || check_pack_size(temporary.path()),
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
        self.run(args, limit, || Ok(()))
    }

    fn run(
        &self,
        args: &[&str],
        limit: usize,
        check: impl Fn() -> Result<(), CatalogError>,
    ) -> Result<Vec<u8>, CatalogError> {
        if Instant::now() >= self.deadline {
            return Err(timed_out("git"));
        }
        let mut output = tempfile::tempfile_in(self.directory).map_err(|error| git_io(&error))?;
        let stdout = output.try_clone().map_err(|error| git_io(&error))?;
        let mut command = self.command(stdout);
        command.command_mut().args(args);
        let mut child = command.spawn().map_err(|error| git_io(&error))?;
        let result = (|| {
            loop {
                check()?;
                if Instant::now() >= self.deadline {
                    return Err(timed_out("git"));
                }
                if let Some(status) = child.try_wait().map_err(|error| git_io(&error))? {
                    check()?;
                    return Ok(status);
                }
                thread::sleep(Duration::from_millis(10));
            }
        })();
        let exit = result.inspect_err(|_| {
            let _ = child.kill();
            let _ = child.wait();
        })?;
        if !exit.success() {
            return Err(fetch_failed("Git catalog read failed"));
        }
        output.rewind().map_err(|error| git_io(&error))?;
        read_bounded(output, limit)
    }

    fn command(&self, stdout: File) -> CommandWrap {
        let mut command = CommandWrap::with_new("git", |command| {
            command
                .current_dir(self.directory)
                .env_clear()
                .env("PATH", &self.executable_path)
                .env("HOME", self.directory)
                .env("USERPROFILE", self.directory)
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
                    "fetch.unpackLimit=1",
                    "-c",
                    "fetch.fsckObjects=true",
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

fn check_pack_size(directory: &Path) -> Result<(), CatalogError> {
    let mut bytes = 0_u64;
    for entry in fs::read_dir(directory.join("objects/pack")).map_err(|error| git_io(&error))? {
        let entry = entry.map_err(|error| git_io(&error))?;
        match entry.metadata() {
            Ok(metadata) => bytes = bytes.saturating_add(metadata.len()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(git_io(&error)),
        }
        if bytes > MAX_PACK_BYTES {
            return Err(CatalogError::new(
                CatalogErrorCode::FetchFailed,
                "Git catalog pack exceeds its staging limit",
            ));
        }
    }
    Ok(())
}

fn git_io(error: &io::Error) -> CatalogError {
    fetch_failed("could not run isolated Git catalog transport")
        .with_context("io", error.kind().to_string())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{FETCH_TIMEOUT, Git, GitRevision, INDEX_FILENAME, Instant};
    use crate::{CatalogErrorCode, CatalogIndex};

    /// Trace: FR-072-AC-3
    #[test]
    #[allow(clippy::unwrap_used)]
    fn git_reads_the_pinned_blob_without_reading_the_working_file() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path();
        let git = Git::new(directory, Instant::now() + FETCH_TIMEOUT).unwrap();
        git.output(&["init", "--template=", "."], 4096).unwrap();

        let index = include_bytes!("../../tests/fixtures/alpha.json");
        fs::write(directory.join(INDEX_FILENAME), index).unwrap();
        git.output(&["add", "--", INDEX_FILENAME], 4096).unwrap();
        let tree = git.output(&["write-tree"], 128).unwrap();
        let tree = str::from_utf8(&tree).unwrap().trim();
        let commit = format!(
            "tree {tree}\nauthor Catalog Fixture <catalog@example.test> 1700000000 +0000\ncommitter Catalog Fixture <catalog@example.test> 1700000000 +0000\n\nFixture\n"
        );
        fs::write(directory.join("commit-object"), commit).unwrap();
        let revision = git
            .output(&["hash-object", "-w", "-t", "commit", "commit-object"], 128)
            .unwrap();
        let revision = GitRevision::try_new(str::from_utf8(&revision).unwrap().trim()).unwrap();
        fs::write(directory.join(INDEX_FILENAME), b"working tree sentinel").unwrap();

        let bytes = git.read_index(&revision).unwrap();
        assert_eq!(bytes, index);
        assert_eq!(
            CatalogIndex::decode(&bytes).unwrap().publisher().as_str(),
            "alpha"
        );
        let missing = GitRevision::try_new(&"a".repeat(40)).unwrap();
        assert_eq!(
            git.read_index(&missing).unwrap_err().code(),
            CatalogErrorCode::FetchFailed
        );
    }
}
