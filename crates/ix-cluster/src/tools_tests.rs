// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::cell::RefCell;
use std::error::Error as StdError;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::LazyLock;

use aws_lc_rs::digest::digest;
use flate2::Compression;
use flate2::write::GzEncoder;
use ix_trace_rs::trace;
use tempfile::TempDir;

use super::*;

type Test<T = ()> = Result<T, Box<dyn StdError>>;

fn unused(url: &str, _: &Limits<'_>, _: Sink<'_>) -> Result<(), Error> {
    Err(Error::new(
        ErrorCode::Failed,
        format!("unexpected download of {url}"),
    ))
}

/// Limits without an end.
fn unlimited() -> Limits<'static> {
    static RUNNING: LazyLock<Cancellation> = LazyLock::new(Cancellation::default);
    Limits {
        cancelled: &RUNNING,
        deadline: None,
        download: None,
    }
}

fn supplier<'a>(root: &TempDir, path: impl Into<OsString>, fetch: Fetch<'a>) -> Supplier<'a> {
    Supplier {
        root: root.path().join("tools"),
        path: path.into(),
        offline: false,
        limits: unlimited(),
        time: DOWNLOAD_LIMIT,
        fetch,
    }
}

fn program(directory: &Path, name: &str) -> Test<PathBuf> {
    fs::create_dir_all(directory)?;
    let path = directory.join(name);
    fs::write(&path, "#!/bin/sh\n")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    Ok(path)
}

/// Every file below a directory.
fn files(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            found.extend(files(&path)?);
        } else {
            found.push(path);
        }
    }
    Ok(found)
}

/// A pin of `bytes`. The digest lives as long as the test process.
fn pin_of(bytes: &[u8], member: Option<&str>) -> Pin {
    Pin {
        version: "v1.0.0",
        url: "https://downloads.test/tool".to_owned(),
        digest: Box::leak(hex::encode(digest(&SHA256, bytes)).into_boxed_str()),
        member: member.map(str::to_owned),
    }
}

#[trace("FR-216-AC-1")]
#[test]
fn an_installed_program_is_used_without_a_download() -> Test {
    let root = TempDir::new()?;
    let kind = program(&root.path().join("bin"), "kind")?;
    let found = supplier(&root, root.path().join("bin"), &unused).locate(Program::Kind)?;
    assert_eq!(found, kind);

    // The entry names the same directory, but relative to the working directory.
    let working = env::current_dir()?;
    let up = "../".repeat(working.components().count());
    let relative = format!("{up}{}", root.path().join("bin").display()).replace("//", "/");
    assert!(Path::new(&relative).join("kind").is_file(), "{relative}");
    let refused = supplier(&root, relative, &unused).locate(Program::Kind);
    assert_eq!(
        refused.err().map(|error| error.code()),
        Some(ErrorCode::Failed)
    );
    Ok(())
}

#[trace("FR-216-AC-2")]
#[test]
fn a_verified_download_is_installed_as_an_executable() -> Test {
    let root = TempDir::new()?;
    let calls = RefCell::new(Vec::new());
    let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (name, text) in [("linux/README.md", "text"), ("linux/helm", "the program")] {
        let mut header = tar::Header::new_gnu();
        header.set_size(u64::try_from(text.len())?);
        header.set_mode(0o600);
        archive.append_data(&mut header, name, text.as_bytes())?;
    }
    let archive = archive.into_inner()?.finish()?;
    for (name, bytes, member) in [
        ("kind", b"the program".as_slice(), None),
        ("helm", &archive, Some("linux/helm")),
    ] {
        let fetch = |url: &str, _: &Limits<'_>, sink: Sink<'_>| {
            calls.borrow_mut().push(url.to_owned());
            bytes.chunks(4).try_for_each(sink)
        };
        let place = root.path().join("tools").join(name).join("v1").join(name);
        supplier(&root, "", &fetch).install(name, &pin_of(bytes, member), &place)?;
        assert_eq!(fs::read(&place)?, b"the program");
        assert_eq!(fs::metadata(&place)?.permissions().mode() & 0o777, 0o755);
    }
    assert_eq!(*calls.borrow(), ["https://downloads.test/tool"; 2]);
    assert_eq!(files(&root.path().join("tools"))?.len(), 2);
    Ok(())
}

#[trace("FR-216-AC-2")]
#[test]
fn a_stored_copy_is_used_again_without_a_download() -> Test {
    let root = TempDir::new()?;
    let pin = pin(Program::Kubectl, consts::OS, consts::ARCH).ok_or("a supported platform")?;
    let copy = place(&root.path().join("tools"), Program::Kubectl, &pin);
    program(copy.parent().ok_or("a directory")?, "kubectl")?;
    let found = supplier(&root, "", &unused).locate(Program::Kubectl)?;
    assert_eq!(found, copy);
    Ok(())
}

#[trace("FR-216-AC-3")]
#[test]
fn an_unproven_download_leaves_nothing() -> Test {
    let root = TempDir::new()?;
    let place = root.path().join("tools/kind/v1/kind");
    let block = vec![0; 1024 * 1024];
    let different =
        |_: &str, _: &Limits<'_>, sink: Sink<'_>| -> Result<(), Error> { sink(b"another program") };
    let endless = |_: &str, _: &Limits<'_>, sink: Sink<'_>| -> Result<(), Error> {
        loop {
            sink(&block)?;
        }
    };
    let broken = |_: &str, _: &Limits<'_>, sink: Sink<'_>| -> Result<(), Error> {
        sink(b"the pro")?;
        Err(Error::new(ErrorCode::Provider, "connection closed"))
    };
    let interrupted = |_: &str, _: &Limits<'_>, sink: Sink<'_>| -> Result<(), Error> {
        sink(b"the pro")?;
        Err(Error::interrupted())
    };
    let cases: [(Fetch<'_>, ErrorCode, &str); 4] = [
        (&different, ErrorCode::Provider, "pinned digest"),
        (&endless, ErrorCode::Provider, "larger than its limit"),
        (&broken, ErrorCode::Provider, "connection closed"),
        (&interrupted, ErrorCode::Interrupted, "interrupted"),
    ];
    for (fetch, code, text) in cases {
        let error = supplier(&root, "", fetch)
            .install("kind", &pin_of(b"the program", None), &place)
            .err()
            .ok_or("the download was installed")?;
        assert_eq!(error.code(), code);
        assert!(error.to_string().contains(text), "{error}");
        assert_eq!(files(&root.path().join("tools"))?, Vec::<PathBuf>::new());
    }
    Ok(())
}

#[trace("FR-216-AC-3")]
#[test]
fn a_cancelled_invocation_reads_no_download() {
    let cancelled = Cancellation::default();
    cancelled.cancel();
    // The address has no route, so only the cancellation can end the read at once.
    let started = Instant::now();
    let limits = Limits {
        cancelled: &cancelled,
        ..unlimited()
    };
    let result = download("https://192.0.2.1/tool", &limits, &mut |_| Ok(()));
    assert_eq!(
        result.err().map(|error| error.code()),
        Some(ErrorCode::Interrupted)
    );
    assert!(started.elapsed() < CONNECT_LIMIT);
}

#[trace("FR-216-AC-8")]
#[test]
fn a_download_that_keeps_sending_ends_at_each_limit() -> Test {
    let root = TempDir::new()?;
    let place = root.path().join("tools/kind/v1/kind");
    let dripping = |_: &str, _: &Limits<'_>, sink: Sink<'_>| -> Result<(), Error> {
        loop {
            sink(b"x")?;
            thread::sleep(Duration::from_millis(1));
        }
    };
    let short = Duration::from_millis(50);
    let ends = Instant::now() + short;
    for (deadline, time, code) in [
        (None, short, ErrorCode::Provider),
        (Some(ends), DOWNLOAD_LIMIT, ErrorCode::Timeout),
    ] {
        let mut supplier = supplier(&root, "", &dripping);
        supplier.limits.deadline = deadline;
        supplier.time = time;
        let error = supplier
            .install("kind", &pin_of(b"the program", None), &place)
            .err()
            .ok_or("the download was installed")?;
        assert_eq!(error.code(), code);
        assert_eq!(files(&root.path().join("tools"))?, Vec::<PathBuf>::new());
    }
    Ok(())
}

#[trace("FR-216-AC-9")]
#[test]
fn a_download_removes_what_a_killed_one_left() -> Test {
    let root = TempDir::new()?;
    let place = root.path().join("tools/kind/v1/kind");
    let directory = place.parent().ok_or("a directory")?;
    fs::create_dir_all(directory)?;
    fs::write(directory.join(".partial-killed"), "the pro")?;
    let fetch = |_: &str, _: &Limits<'_>, sink: Sink<'_>| sink(b"the program");
    supplier(&root, "", &fetch).install("kind", &pin_of(b"the program", None), &place)?;
    assert_eq!(files(directory)?, [place.as_path()]);
    Ok(())
}

#[trace("FR-216-AC-9")]
#[test]
fn a_waiting_process_uses_the_copy_of_the_first() -> Test {
    let root = TempDir::new()?;
    let place = root.path().join("tools/kind/v1/kind");
    let directory = place.parent().ok_or("a directory")?;
    fs::create_dir_all(directory)?;
    let other = File::open(directory)?;
    other.try_lock()?;
    let pin = pin_of(b"the program", None);

    // While the other process holds the directory, the wait has an end.
    let mut waiting = supplier(&root, "", &unused);
    waiting.time = Duration::from_millis(50);
    let error = waiting.install("kind", &pin, &place).err();
    assert_eq!(error.map(|error| error.code()), Some(ErrorCode::Provider));

    thread::scope(|scope| -> Test {
        let waiting = scope.spawn(|| {
            supplier(&root, "", &unused)
                .install("kind", &pin, &place)
                .map_err(|error| error.to_string())
        });
        program(directory, "kind")?;
        drop(other);
        waiting.join().map_err(|_| "the wait panicked")??;
        Ok(())
    })
}

#[trace("FR-216-AC-4")]
#[test]
fn an_offline_operation_downloads_nothing() -> Test {
    let root = TempDir::new()?;
    let mut supplier = supplier(&root, "", &unused);
    supplier.offline = true;
    let error = supplier
        .locate(Program::Helm)
        .err()
        .ok_or("the program was found")?;
    assert_eq!(error.code(), ErrorCode::Unavailable);
    assert!(error.to_string().starts_with("helm "), "{error}");
    assert!(!root.path().join("tools").exists());
    Ok(())
}

#[trace("FR-216-AC-5")]
#[test]
fn every_supported_platform_has_a_pin() -> Test {
    let mut digests = Vec::new();
    for program in SUPPLIED {
        for os in ["linux", "macos"] {
            for arch in ["x86_64", "aarch64"] {
                let pin = pin(program, os, arch).ok_or("no pin")?;
                assert!(pin.url.starts_with("https://"), "{}", pin.url);
                assert!(pin.url.contains(pin.version), "{}", pin.url);
                assert_eq!(hex::decode(pin.digest)?.len(), 32);
                digests.push(pin.digest);
            }
        }
        assert!(pin(program, "windows", "x86_64").is_none());
        assert!(pin(program, "linux", "riscv64").is_none());
    }
    digests.sort_unstable();
    digests.dedup();
    assert_eq!(digests.len(), 12);
    assert!(pin(Program::Docker, "linux", "x86_64").is_none());
    Ok(())
}

#[trace("FR-216-AC-6")]
#[test]
fn the_search_path_ends_with_the_copies_in_use() -> Test {
    let root = TempDir::new()?;
    let bin = root.path().join("bin");
    program(&bin, "helm")?;
    let mut expected = vec![bin.clone()];
    for tool in [Program::Kind, Program::Kubectl] {
        let pin = pin(tool, consts::OS, consts::ARCH).ok_or("a supported platform")?;
        let copy = place(&root.path().join("tools"), tool, &pin);
        let directory = copy.parent().ok_or("a directory")?.to_owned();
        program(&directory, tool.name())?;
        expected.push(directory);
    }
    let path = extended_path(&supplier(&root, &bin, &unused))?;
    assert_eq!(env::split_paths(&path).collect::<Vec<_>>(), expected);
    Ok(())
}

#[trace("FR-216-AC-2", "FR-216-AC-5")]
#[test]
#[ignore = "downloads the three pinned programs of this platform"]
fn the_pinned_downloads_verify_and_start() -> Test {
    let root = TempDir::new()?;
    let supplier = supplier(&root, "", &download);
    for (program, arguments, version) in [
        (Program::Kind, &["version"][..], KIND),
        (Program::Kubectl, &["version", "--client"], KUBECTL),
        (Program::Helm, &["version", "--short"], HELM),
    ] {
        let output = std::process::Command::new(supplier.locate(program)?)
            .args(arguments)
            .output()?;
        let text = String::from_utf8(output.stdout)?;
        assert!(output.status.success() && text.contains(version), "{text}");
    }
    Ok(())
}
