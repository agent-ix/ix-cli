// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Pinned copies of the cluster programs for a machine that lacks them (FR-216).

use std::env::{self, consts};
use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, TryLockError};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use aws_lc_rs::digest::{Context, SHA256};
use flate2::read::GzDecoder;
use ix_programs::find_program;
use ix_trace_rs::implements;
use tempfile::{Builder, NamedTempFile};

use crate::process::Cancellation;
use crate::{Error, ErrorCode, Program};

/// Programs that the host supplies when the machine has none.
const SUPPLIED: [Program; 3] = [Program::Kind, Program::Kubectl, Program::Helm];

const KIND: &str = "v0.33.0";
const KUBECTL: &str = "v1.37.4";
const HELM: &str = "v3.22.2";

/// More than the largest pinned download, and a bound on a server that sends something else.
const MAX_DOWNLOAD: u64 = 128 * 1024 * 1024;
const CONNECT_LIMIT: Duration = Duration::from_secs(30);
/// Longest time without a byte.
const STALL_LIMIT: Duration = Duration::from_secs(60);
/// Longest time for one program, with the wait for another process that downloads it.
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(600);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const CHUNK: usize = 64 * 1024;
/// Start of the name of a temporary file.
const PARTIAL: &str = ".partial-";

/// One pinned release file of a program.
struct Pin {
    version: &'static str,
    url: String,
    /// SHA-256 of the file at `url`.
    digest: &'static str,
    /// Path of the program in the file, when that is an archive.
    member: Option<String>,
}

/// The pinned release of a program for one platform.
#[implements("FR-216-AC-5")]
fn pin(program: Program, os: &str, arch: &str) -> Option<Pin> {
    let os = match os {
        "linux" => "linux",
        "macos" => "darwin",
        _ => return None,
    };
    let arch = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        _ => return None,
    };
    let (version, url, digests) = match program {
        Program::Kind => (
            KIND,
            format!(
                "https://github.com/kubernetes-sigs/kind/releases/download/{KIND}/kind-{os}-{arch}"
            ),
            [
                "aee6151561422756b764a4ae28e7f44cda5af5a9eead3cc9985112b1de8d8e0d",
                "20022bee6cfcd5086cb7234d218e3454e6090022f2a8f55d1fa7fcf42c3867a2",
                "5a99f26f57246dc9319dd294803313197a0f34d33c525b3ea8b655db5916ece0",
                "0c8c7dbe5e23594a198b786c4bc13dacc101fa6196b0cb0b23a1ca44e61f4b4f",
            ],
        ),
        Program::Kubectl => (
            KUBECTL,
            format!("https://dl.k8s.io/release/{KUBECTL}/bin/{os}/{arch}/kubectl"),
            [
                "dbb78632a3ce9f64c5dbe98bf4200d3063ef67f806745cdf95caf0e1497f4ca8",
                "266da77a984d697e61062c7e37ddfee81b95804913ea7e564a9188a04784d871",
                "c05ca5243893c412800aae8f5fbec76408775bc4df5bff20c0d174cc8a51f410",
                "8d1fa50cc2f7d4bce004a0fd91c3e4d25cb4f8af4ba72c0ca2f6087c594b4e70",
            ],
        ),
        Program::Helm => (
            HELM,
            format!("https://get.helm.sh/helm-{HELM}-{os}-{arch}.tar.gz"),
            [
                "ceb5ab7ba9f8e973a79c23fe68b5932dbf4f943cb2de0679aaf54e68794a9ffd",
                "1206981b10ab2ec836a94c9b9041712baf465d58bf89841d57366d4e04c80e7d",
                "207f2af3587941c4556e78ed8ef00ec6cefd0c4bb9e467aed7e468c2038b7896",
                "b27f240a5dd58a5a13173b90427fcd6a231f99dc8f3a5ae0246bac3766d0f189",
            ],
        ),
        Program::Docker | Program::Make | Program::Browser => return None,
    };
    let [linux_amd64, linux_arm64, darwin_amd64, darwin_arm64] = digests;
    let digest = match (os, arch) {
        ("linux", "amd64") => linux_amd64,
        ("linux", _) => linux_arm64,
        (_, "amd64") => darwin_amd64,
        _ => darwin_arm64,
    };
    Some(Pin {
        version,
        url,
        digest,
        member: (program == Program::Helm).then(|| format!("{os}-{arch}/helm")),
    })
}

/// The pinned copy that the host uses when the machine lacks a program.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SuppliedTool {
    /// Pinned release.
    pub version: &'static str,
    /// Place of the copy, which exists after its first use.
    pub path: PathBuf,
}

/// Describe the copy of `program` for this machine without a download.
#[must_use]
pub fn supplied_tool(program: Program) -> Option<SuppliedTool> {
    let pin = pin(program, consts::OS, consts::ARCH)?;
    let path = place(&root().ok()?, program, &pin);
    Some(SuppliedTool {
        version: pin.version,
        path,
    })
}

fn root() -> Result<PathBuf, Error> {
    env::home_dir()
        .filter(|home| home.is_absolute())
        .map(|home| home.join(".cache/ix/tools"))
        .ok_or_else(|| {
            Error::new(
                ErrorCode::Unavailable,
                "Could not resolve the home directory for the cluster programs.",
            )
        })
}

fn place(root: &Path, program: Program, pin: &Pin) -> PathBuf {
    root.join(program.name())
        .join(pin.version)
        .join(program.name())
}

/// Receives the parts of a download in order.
type Sink<'a> = &'a mut dyn FnMut(&[u8]) -> Result<(), Error>;
/// Reads one address into a sink until a limit ends it.
type Fetch<'a> = &'a dyn Fn(&str, &Limits<'_>, Sink<'_>) -> Result<(), Error>;

/// What ends the work on a missing program.
#[derive(Clone, Copy)]
pub(crate) struct Limits<'a> {
    pub(crate) cancelled: &'a Cancellation,
    /// End of the operation that needs the program.
    pub(crate) deadline: Option<Instant>,
    /// End of the current download.
    pub(crate) download: Option<Instant>,
}

impl Limits<'_> {
    /// Refuse further work after an interrupt or the end of the operation.
    fn check(&self) -> Result<(), Error> {
        self.cancelled.check()?;
        let now = Instant::now();
        if self.deadline.is_some_and(|end| now >= end) {
            return Err(Error::new(
                ErrorCode::Timeout,
                "The time limit ended before the cluster programs were available.",
            ));
        }
        if self.download.is_some_and(|end| now >= end) {
            return Err(Error::new(
                ErrorCode::Provider,
                "The download of a cluster program took too long. Check the network connection.",
            ));
        }
        Ok(())
    }
}

/// Finds each program on the search path or among the pinned copies.
struct Supplier<'a> {
    root: PathBuf,
    path: OsString,
    offline: bool,
    limits: Limits<'a>,
    /// Longest time for one program.
    time: Duration,
    fetch: Fetch<'a>,
}

impl Supplier<'_> {
    /// The executable of a program that the host supplies.
    #[implements("FR-216-AC-1", "FR-216-AC-2", "FR-216-AC-4")]
    fn locate(&self, program: Program) -> Result<PathBuf, Error> {
        let name = program.name();
        if let Some(found) = find_program(name, &self.path) {
            return Ok(found);
        }
        let pin = pin(program, consts::OS, consts::ARCH).ok_or_else(|| {
            Error::new(
                ErrorCode::Unavailable,
                format!("{name} is not installed, and ix has no copy for this platform."),
            )
        })?;
        let place = place(&self.root, program, &pin);
        if place.is_file() {
            return Ok(place);
        }
        if self.offline {
            return Err(Error::new(
                ErrorCode::Unavailable,
                format!("{name} is not installed, and an offline run does not download it."),
            ));
        }
        self.install(name, &pin, &place)?;
        Ok(place)
    }

    /// Download, verify and then put one program in place.
    #[implements("FR-216-AC-2", "FR-216-AC-3", "FR-216-AC-8", "FR-216-AC-9")]
    fn install(&self, name: &str, pin: &Pin, place: &Path) -> Result<(), Error> {
        let unwritable = |_: io::Error| {
            Error::new(
                ErrorCode::Unavailable,
                format!("Could not store {name} in {}.", place.display()),
            )
        };
        let limits = Limits {
            download: Some(Instant::now() + self.time),
            ..self.limits
        };
        let directory = place
            .parent()
            .ok_or_else(|| unwritable(io::ErrorKind::InvalidInput.into()))?;
        create_private(directory).map_err(unwritable)?;
        let turn = File::open(directory).map_err(unwritable)?;
        loop {
            limits.check()?;
            match turn.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => thread::sleep(POLL_INTERVAL),
                Err(TryLockError::Error(error)) => return Err(unwritable(error)),
            }
        }
        if place.is_file() {
            return Ok(());
        }
        remove_partial(directory).map_err(unwritable)?;

        let mut download = partial(directory).map_err(unwritable)?;
        let mut digest = Context::new(&SHA256);
        let mut size = 0_u64;
        (self.fetch)(&pin.url, &limits, &mut |part| {
            limits.check()?;
            size = size.saturating_add(u64::try_from(part.len()).unwrap_or(u64::MAX));
            if size > MAX_DOWNLOAD {
                return Err(refused(name, pin, "is larger than its limit"));
            }
            digest.update(part);
            download.write_all(part).map_err(unwritable)
        })?;
        if hex::encode(digest.finish()) != pin.digest {
            return Err(refused(name, pin, "does not match its pinned digest"));
        }
        let program = match &pin.member {
            None => download,
            Some(member) => unpack(&download, member, directory)
                .map_err(|_| refused(name, pin, "does not contain the program"))?,
        };
        make_executable(program.as_file()).map_err(unwritable)?;
        program.as_file().sync_all().map_err(unwritable)?;
        // A program that is still open for writing cannot start, so the file is closed first.
        program
            .into_temp_path()
            .persist(place)
            .map_err(|error| unwritable(error.error))
    }
}

/// A temporary file that `remove_partial` recognizes.
fn partial(directory: &Path) -> io::Result<NamedTempFile> {
    Builder::new().prefix(PARTIAL).tempfile_in(directory)
}

/// Remove what a killed download left. The caller holds the lock of the directory.
fn remove_partial(directory: &Path) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(PARTIAL.as_bytes())
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn refused(name: &str, pin: &Pin, reason: &str) -> Error {
    Error::new(
        ErrorCode::Provider,
        format!(
            "The download of {name} {} from {} {reason}. Nothing was installed.",
            pin.version, pin.url
        ),
    )
}

/// Copy one file of a verified archive into its own temporary file.
fn unpack(archive: &NamedTempFile, member: &str, directory: &Path) -> io::Result<NamedTempFile> {
    let mut archive = tar::Archive::new(GzDecoder::new(archive.reopen()?));
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.header().entry_type().is_file() && entry.path()? == Path::new(member) {
            let mut program = partial(directory)?;
            io::copy(&mut entry, &mut program)?;
            return Ok(program);
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

fn create_private(directory: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(directory)
}

fn make_executable(file: &File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o755))
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Ok(())
    }
}

/// Read a public file over HTTPS until a limit ends it.
///
/// A thread reads the connection, because a blocked read does not see a limit.
fn download(url: &str, limits: &Limits<'_>, sink: Sink<'_>) -> Result<(), Error> {
    let failed = || {
        Error::new(
            ErrorCode::Provider,
            format!("Could not download {url}. Check the network connection."),
        )
    };
    let (sender, parts) = sync_channel::<io::Result<Vec<u8>>>(4);
    let address = url.to_owned();
    thread::spawn(move || {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .https_only(true)
            .timeout_connect(Some(CONNECT_LIMIT))
            .build()
            .into();
        let mut body = match agent.get(&address).call() {
            Ok(response) => response.into_body().into_reader(),
            Err(error) => {
                let _ = sender.send(Err(io::Error::other(error)));
                return;
            }
        };
        loop {
            let mut part = vec![0; CHUNK];
            let read = body.read(&mut part).map(|count| {
                part.truncate(count);
                part
            });
            // An empty part marks the end.
            let last = read.as_ref().map_or(true, Vec::is_empty);
            if sender.send(read).is_err() || last {
                return;
            }
        }
    });
    let mut heard = Instant::now();
    loop {
        limits.check()?;
        match parts.recv_timeout(POLL_INTERVAL) {
            Ok(Ok(part)) if part.is_empty() => return Ok(()),
            Ok(Ok(part)) => {
                sink(&part)?;
                heard = Instant::now();
            }
            Err(RecvTimeoutError::Timeout) if heard.elapsed() < STALL_LIMIT => {}
            Ok(Err(_)) | Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                return Err(failed());
            }
        }
    }
}

/// The executable that a request starts: a path for a supplied program, a name for another.
pub(crate) fn executable(
    program: Program,
    offline: bool,
    limits: Limits<'_>,
) -> Result<OsString, Error> {
    if !SUPPLIED.contains(&program) {
        return Ok(program.name().into());
    }
    process_supplier(offline, limits)?
        .locate(program)
        .map(PathBuf::into_os_string)
}

/// The search path of the process, followed by the directory of each copy in use.
pub(crate) fn search_path(offline: bool, limits: Limits<'_>) -> Result<OsString, Error> {
    extended_path(&process_supplier(offline, limits)?)
}

fn process_supplier(offline: bool, limits: Limits<'_>) -> Result<Supplier<'_>, Error> {
    Ok(Supplier {
        root: root()?,
        path: env::var_os("PATH").unwrap_or_default(),
        offline,
        limits,
        time: DOWNLOAD_LIMIT,
        fetch: &download,
    })
}

#[implements("FR-216-AC-6")]
fn extended_path(supplier: &Supplier<'_>) -> Result<OsString, Error> {
    let mut directories: Vec<PathBuf> = if supplier.path.is_empty() {
        Vec::new()
    } else {
        env::split_paths(&supplier.path).collect()
    };
    for program in SUPPLIED {
        let executable = supplier.locate(program)?;
        if let Some(directory) = executable.parent()
            && directory.starts_with(&supplier.root)
        {
            directories.push(directory.to_owned());
        }
    }
    env::join_paths(directories).map_err(|_| {
        Error::new(
            ErrorCode::Unavailable,
            "The directory of the cluster programs cannot be in a search path.",
        )
    })
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[path = "tools_tests.rs"]
mod tests;
