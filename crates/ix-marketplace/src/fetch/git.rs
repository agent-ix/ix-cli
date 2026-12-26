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

use ix_trace_rs::implements;
use process_wrap::std::CommandWrap;
#[cfg(windows)]
use process_wrap::std::JobObject;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;

use crate::fetch::{fetch_failed, timed_out};
use crate::index::index_too_large;
use crate::storage::read_bounded;
use crate::{CatalogError, CatalogErrorCode, GitRevision, HttpsEndpoint};

/// Staging space of one commit: the largest package and 64 MiB for the other files.
///
/// Every read acquires the whole commit, so an index read needs the space of the packages too.
const STAGING_PACK_BYTES: u64 = super::MAX_PACKAGE_BYTES + 64 * 1024 * 1024;

pub(super) fn fetch(
    repository: &HttpsEndpoint,
    revision: &GitRevision,
    path: &str,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<u8>, CatalogError> {
    let deadline = Instant::now() + timeout;
    let temporary = tempfile::tempdir().map_err(|error| git_io(&error))?;
    let git = Git::new(temporary.path(), deadline)?;
    git.acquire(Repository::Https(repository), revision, path, limit)
}

/// Oldest Git release, as major and minor numbers, that the native reader accepts.
pub const MINIMUM_GIT: (u32, u32) = (2, 38);

/// Reads the commit at the head of a public repository within `limit`.
///
/// The read uses no credentials, ambient Git configuration or working directory.
///
/// # Errors
/// Returns a typed error if Git is unavailable or the head cannot be read in time.
#[implements("FR-140-AC-2")]
pub fn read_repository_head(
    repository: &HttpsEndpoint,
    limit: Duration,
) -> Result<GitRevision, CatalogError> {
    let temporary = tempfile::tempdir().map_err(|error| git_io(&error))?;
    let git = Git::new(temporary.path(), Instant::now() + limit)?;
    git.require_supported()?;
    git.head(Repository::Https(repository))
}

#[derive(Clone, Copy)]
enum Repository<'a> {
    Https(&'a HttpsEndpoint),
    #[cfg(test)]
    LocalFixture(&'a str),
}

impl Repository<'_> {
    fn acquisition_args(&self) -> (&str, &str) {
        match self {
            Self::Https(endpoint) => (endpoint.as_str(), "protocol.file.allow=never"),
            #[cfg(test)]
            Self::LocalFixture(path) => (path, "protocol.file.allow=always"),
        }
    }
}

struct Git<'a> {
    directory: &'a Path,
    deadline: Instant,
    executable_path: OsString,
}

impl<'a> Git<'a> {
    #[implements("FR-072-AC-3")]
    fn acquire(
        &self,
        repository: Repository<'_>,
        revision: &GitRevision,
        path: &str,
        limit: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        self.require_supported()?;
        let object_format = if revision.as_str().len() == 40 {
            "--object-format=sha1"
        } else {
            "--object-format=sha256"
        };
        self.output(&["init", "--bare", "--template=", object_format, "."], 4096)
            .map_err(git_setup_error)?;
        let (locator, file_policy) = repository.acquisition_args();
        self.run(
            &[
                "-c",
                file_policy,
                "fetch",
                "--quiet",
                "--depth=1",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
                "--",
                locator,
                revision.as_str(),
            ],
            4096,
            || check_pack_size(self.directory),
        )?;
        self.read_blob(revision, path, limit)
    }

    fn head(&self, repository: Repository<'_>) -> Result<GitRevision, CatalogError> {
        let (locator, file_policy) = repository.acquisition_args();
        let output = self.output(
            &[
                "-c",
                file_policy,
                "ls-remote",
                "--exit-code",
                "--",
                locator,
                "HEAD",
            ],
            4096,
        )?;
        str::from_utf8(&output)
            .ok()
            .and_then(|output| output.trim_end().strip_suffix("\tHEAD"))
            .and_then(|revision| GitRevision::try_new(revision).ok())
            .ok_or_else(|| fetch_failed("invalid Git repository head"))
    }

    fn new(directory: &'a Path, deadline: Instant) -> Result<Self, CatalogError> {
        let path = env::var_os("PATH").ok_or_else(git_unavailable)?;
        let executable_path =
            env::join_paths(env::split_paths(&path).filter(|directory| directory.is_absolute()))
                .map_err(|_| git_unavailable())?;
        if executable_path.is_empty() {
            return Err(git_unavailable());
        }
        Ok(Self {
            directory,
            deadline,
            executable_path,
        })
    }

    fn require_supported(&self) -> Result<(), CatalogError> {
        let version = self.output(&["--version"], 128).map_err(git_setup_error)?;
        if !supported_version(&version) {
            return Err(git_unavailable());
        }
        let exec_path = self
            .output(&["--exec-path"], 4096)
            .map_err(git_setup_error)?;
        let exec_path = str::from_utf8(&exec_path).map_err(|_| git_unavailable())?;
        let helper = if cfg!(windows) {
            "git-remote-https.exe"
        } else {
            "git-remote-https"
        };
        if !Path::new(exec_path.trim()).join(helper).is_file() {
            return Err(git_unavailable());
        }
        Ok(())
    }

    fn read_blob(
        &self,
        revision: &GitRevision,
        path: &str,
        limit: usize,
    ) -> Result<Vec<u8>, CatalogError> {
        let commit = format!("{}^{{commit}}", revision.as_str());
        let found = self.output(&["rev-parse", "--verify", &commit], 128)?;
        if str::from_utf8(&found).ok().map(str::trim) != Some(revision.as_str()) {
            return Err(fetch_failed(
                "Git catalog revision is not the requested commit",
            ));
        }
        let tree_entry = self.output(&["ls-tree", revision.as_str(), "--", path], 2_048)?;
        let tree_entry = str::from_utf8(&tree_entry)
            .map_err(|_| fetch_failed("invalid Git catalog tree entry"))?;
        if !tree_entry.starts_with("100644 blob ") && !tree_entry.starts_with("100755 blob ") {
            return Err(fetch_failed(
                "Git catalog file must be a regular tracked file",
            ));
        }
        let path = format!("{}:{path}", revision.as_str());
        let bytes = self.output(&["cat-file", "-s", &path], 128)?;
        let size: usize = str::from_utf8(&bytes)
            .ok()
            .and_then(|size| size.trim().parse().ok())
            .ok_or_else(|| fetch_failed("invalid Git catalog blob size"))?;
        if size > limit {
            return Err(index_too_large());
        }
        self.output(&["cat-file", "blob", &path], limit)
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

fn supported_version(output: &[u8]) -> bool {
    let Some(version) = str::from_utf8(output)
        .ok()
        .and_then(|output| output.strip_prefix("git version "))
    else {
        return false;
    };
    let Some(version) = version.split_ascii_whitespace().next() else {
        return false;
    };
    let mut numbers = version.split('.');
    let major = numbers.next().and_then(|value| value.parse::<u32>().ok());
    let minor = numbers.next().and_then(|value| value.parse::<u32>().ok());
    matches!((major, minor), (Some(major), Some(minor)) if (major, minor) >= MINIMUM_GIT)
}

fn git_setup_error(error: CatalogError) -> CatalogError {
    if error.code() == CatalogErrorCode::FetchTimedOut {
        error
    } else {
        git_unavailable()
    }
}

fn git_unavailable() -> CatalogError {
    CatalogError::new(
        CatalogErrorCode::GitUnavailable,
        "Git catalogs require Git 2.38 or newer with HTTPS and the requested object format",
    )
}

/// Bounds the pack that a fetch stages.
#[implements("FR-072-AC-3")]
fn check_pack_size(directory: &Path) -> Result<(), CatalogError> {
    let mut bytes = 0_u64;
    for entry in fs::read_dir(directory.join("objects/pack")).map_err(|error| git_io(&error))? {
        let entry = entry.map_err(|error| git_io(&error))?;
        match entry.metadata() {
            Ok(metadata) => bytes = bytes.saturating_add(metadata.len()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(git_io(&error)),
        }
        if bytes > STAGING_PACK_BYTES {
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

    use ix_trace_rs::trace;

    use super::{Git, GitRevision, Instant, Repository, supported_version};
    use crate::fetch::FETCH_TIMEOUT;
    use crate::{CatalogErrorCode, CatalogIndex, INDEX_FILENAME, MAX_INDEX_BYTES};

    #[trace("FR-072-AC-3")]
    #[test]
    #[allow(clippy::unwrap_used)]
    fn git_acquires_a_pinned_blob_without_reading_or_checking_out_the_working_file() {
        let publisher = tempfile::tempdir().unwrap();
        let publisher_git = Git::new(publisher.path(), Instant::now() + FETCH_TIMEOUT).unwrap();
        publisher_git
            .output(&["init", "--template=", "."], 4096)
            .unwrap();

        let index = include_bytes!("../../tests/fixtures/alpha.json");
        let revision = publish_fixture_revision(&publisher_git, "valid", INDEX_FILENAME, index);
        let oversized = publish_fixture_revision(
            &publisher_git,
            "oversized",
            INDEX_FILENAME,
            &vec![b'x'; MAX_INDEX_BYTES + 1],
        );
        fs::write(
            publisher.path().join(INDEX_FILENAME),
            b"working tree sentinel",
        )
        .unwrap();
        let repository = Repository::LocalFixture(publisher.path().to_str().unwrap());
        let staging = tempfile::tempdir().unwrap();
        let git = Git::new(staging.path(), Instant::now() + FETCH_TIMEOUT).unwrap();
        let bytes = git
            .acquire(repository, &revision, INDEX_FILENAME, MAX_INDEX_BYTES)
            .unwrap();
        assert_eq!(bytes, index);
        assert_eq!(
            CatalogIndex::decode(&bytes).unwrap().publisher().as_str(),
            "alpha"
        );
        assert!(!staging.path().join(INDEX_FILENAME).exists());
        assert!(!staging.path().join("index").exists());
        assert_eq!(
            fs::read(publisher.path().join(INDEX_FILENAME)).unwrap(),
            b"working tree sentinel"
        );
        assert_eq!(
            git.acquire(repository, &oversized, INDEX_FILENAME, MAX_INDEX_BYTES)
                .unwrap_err()
                .code(),
            CatalogErrorCode::IndexTooLarge
        );
        let missing = GitRevision::try_new(&"a".repeat(40)).unwrap();
        assert_eq!(
            git.acquire(repository, &missing, INDEX_FILENAME, MAX_INDEX_BYTES)
                .unwrap_err()
                .code(),
            CatalogErrorCode::FetchFailed
        );
    }

    #[trace("FR-140-AC-2")]
    #[test]
    #[allow(clippy::unwrap_used)]
    fn head_reads_the_default_branch_commit_and_refuses_a_repository_without_one() {
        let publisher = tempfile::tempdir().unwrap();
        let git = Git::new(publisher.path(), Instant::now() + FETCH_TIMEOUT).unwrap();
        git.output(&["init", "--template=", "."], 4096).unwrap();
        let repository = Repository::LocalFixture(publisher.path().to_str().unwrap());
        assert_eq!(
            git.head(repository).unwrap_err().code(),
            CatalogErrorCode::FetchFailed
        );
        let selected = publish_fixture_revision(&git, "selected", INDEX_FILENAME, b"selected");
        let other = publish_fixture_revision(&git, "other", INDEX_FILENAME, b"other");
        git.output(&["symbolic-ref", "HEAD", "refs/heads/selected"], 128)
            .unwrap();
        assert_ne!(selected, other);
        assert_eq!(git.head(repository).unwrap(), selected);
    }

    #[trace("FR-072-AC-3")]
    #[test]
    fn a_pack_over_the_staging_limit_is_refused() -> std::io::Result<()> {
        let staging = tempfile::tempdir()?;
        let packs = staging.path().join("objects/pack");
        fs::create_dir_all(&packs)?;
        let pack = fs::File::create(packs.join("tmp_pack"))?;
        let allowed = 192 * 1024 * 1024;
        pack.set_len(allowed)?;
        assert!(super::check_pack_size(staging.path()).is_ok());
        pack.set_len(allowed + 1)?;
        assert_eq!(
            super::check_pack_size(staging.path()).map_err(|error| error.code()),
            Err(CatalogErrorCode::FetchFailed)
        );
        Ok(())
    }

    #[trace("FR-072-AC-3")]
    #[test]
    #[allow(clippy::unwrap_used)]
    fn an_index_is_read_beside_a_package_of_the_largest_size() {
        const PACKAGE: &str = "packages/tool-1.0.0.tar";
        let package_bytes = crate::fetch::MAX_PACKAGE_BYTES;
        let publisher = tempfile::tempdir().unwrap();
        let publisher_git = Git::new(publisher.path(), Instant::now() + FETCH_TIMEOUT).unwrap();
        publisher_git
            .output(&["init", "--template=", "."], 4096)
            .unwrap();
        // Without compression the pack is as large as an incompressible package makes it.
        publisher_git
            .output(&["config", "core.compression", "0"], 128)
            .unwrap();
        publish_fixture_revision(&publisher_git, "index", INDEX_FILENAME, b"index");
        let package = vec![0; usize::try_from(package_bytes).unwrap()];
        let revision = publish_fixture_revision(&publisher_git, "package", PACKAGE, &package);

        let staging = tempfile::tempdir().unwrap();
        let repository = Repository::LocalFixture(publisher.path().to_str().unwrap());
        let index = Git::new(staging.path(), Instant::now() + FETCH_TIMEOUT)
            .unwrap()
            .acquire(repository, &revision, INDEX_FILENAME, MAX_INDEX_BYTES);
        assert_eq!(index.unwrap(), b"index");
        let staged: u64 = fs::read_dir(staging.path().join("objects/pack"))
            .unwrap()
            .map(|entry| entry.unwrap().metadata().unwrap().len())
            .sum();
        assert!(staged > package_bytes, "{staged}");
    }

    #[cfg(unix)]
    #[trace("FR-116-AC-3")]
    #[test]
    #[allow(clippy::unwrap_used)]
    fn git_packages_are_regular_blobs_of_the_pinned_commit() {
        const PACKAGE: &str = "packages/tool-1.0.0.tar";
        let publisher = tempfile::tempdir().unwrap();
        let publisher_git = Git::new(publisher.path(), Instant::now() + FETCH_TIMEOUT).unwrap();
        publisher_git
            .output(&["init", "--template=", "."], 4096)
            .unwrap();
        let pinned = publish_fixture_revision(&publisher_git, "pinned", PACKAGE, b"first");
        let later = publish_fixture_revision(&publisher_git, "later", PACKAGE, b"second");
        std::os::unix::fs::symlink(
            "tool-1.0.0.tar",
            publisher.path().join("packages/alias.tar"),
        )
        .unwrap();
        publisher_git
            .output(&["add", "--", "packages"], 4096)
            .unwrap();
        let linked = publish_fixture_revision(&publisher_git, "linked", PACKAGE, b"third");

        let repository = Repository::LocalFixture(publisher.path().to_str().unwrap());
        let read = |revision: &GitRevision, path: &str, limit: usize| {
            let staging = tempfile::tempdir().unwrap();
            Git::new(staging.path(), Instant::now() + FETCH_TIMEOUT)
                .unwrap()
                .acquire(repository, revision, path, limit)
                .map_err(|error| error.code())
        };
        assert_eq!(read(&pinned, PACKAGE, 5), Ok(b"first".to_vec()));
        assert_eq!(read(&later, PACKAGE, 6), Ok(b"second".to_vec()));
        assert_eq!(
            read(&later, PACKAGE, 5),
            Err(CatalogErrorCode::IndexTooLarge)
        );
        for path in ["packages/absent.tar", "packages", "packages/alias.tar"] {
            assert_eq!(
                read(&linked, path, 64),
                Err(CatalogErrorCode::FetchFailed),
                "{path}"
            );
        }
    }

    #[allow(clippy::unwrap_used)]
    fn publish_fixture_revision(
        git: &Git<'_>,
        branch: &str,
        path: &str,
        bytes: &[u8],
    ) -> GitRevision {
        let file = git.directory.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, bytes).unwrap();
        git.output(&["add", "--", path], 4096).unwrap();
        let tree = git.output(&["write-tree"], 128).unwrap();
        let tree = str::from_utf8(&tree).unwrap().trim();
        let commit = format!(
            "tree {tree}\nauthor Catalog Fixture <catalog@example.test> 1700000000 +0000\ncommitter Catalog Fixture <catalog@example.test> 1700000000 +0000\n\nFixture\n"
        );
        fs::write(git.directory.join("commit-object"), commit).unwrap();
        let revision = git
            .output(&["hash-object", "-w", "-t", "commit", "commit-object"], 128)
            .unwrap();
        let revision = GitRevision::try_new(str::from_utf8(&revision).unwrap().trim()).unwrap();
        git.output(
            &[
                "update-ref",
                &format!("refs/heads/{branch}"),
                revision.as_str(),
            ],
            128,
        )
        .unwrap();
        revision
    }

    #[trace("FR-072-AC-3")]
    #[test]
    #[allow(clippy::unwrap_used)]
    fn git_refuses_an_unavailable_executable_with_a_typed_prerequisite_error() {
        assert!(supported_version(b"git version 2.38.0\n"));
        assert!(supported_version(b"git version 2.43.0.windows.1\n"));
        assert!(supported_version(b"git version 3.0\n"));
        assert!(!supported_version(b"git version 2.37.9\n"));
        assert!(!supported_version(b"unexpected output"));
        #[cfg(unix)]
        {
            let empty = tempfile::tempdir().unwrap();
            let git = Git {
                directory: empty.path(),
                executable_path: empty.path().as_os_str().to_owned(),
                deadline: Instant::now() + FETCH_TIMEOUT,
            };
            assert_eq!(
                git.require_supported().unwrap_err().code(),
                CatalogErrorCode::GitUnavailable
            );
        }
    }
}
