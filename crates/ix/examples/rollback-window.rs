// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Release-owner exercise for Linux and macOS. Use a clean checkout of the reviewed
//! merge containing the original and historical commits in its local Git history.
//! Supply absolute paths to native, clean, unmodified binaries. The candidate, staging
//! tool, module fixture and this example come from the same reviewed merge. Build with
//! `cargo build --locked --release -p ix -p ix-dist --bins --examples`.
//!
//! From that workspace root, record both streams and the exit status of:
//! ```text
//! target/release/examples/rollback-window --reader /isolated/v0/ix \
//!   --broken /isolated/historical/ix --writer target/release/ix \
//!   --revision FULL_MERGE_SHA --dist target/release/examples/ix-dist \
//!   --fixture target/release/examples/module-fixture --scratch /isolated/evidence
//! ```
//! The evidence parent must exist on the fixture's executable filesystem. This run
//! retains a new private directory beneath it, including the failing operator roots.
//! The binary inputs are identified before any fixture is created. The harness clears
//! inherited configuration and credentials, uses local sources and never uploads.

#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "failed qualification must abort with its evidence"
)]

#[path = "../tests/support/approval.rs"]
mod approval;
#[path = "rollback-window/cases.rs"]
mod cases;
#[path = "../tests/support/package.rs"]
mod package;

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use clap::Parser;
use ix_marketplace::CatalogSources;
use ix_trace_rs::implements;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

type Test<T = ()> = Result<T, Box<dyn Error>>;
const READER: &str = "c012d02de7b8696d8886e9439b9b6e83f3d8943f";
const BROKEN: &str = "83bf2a122d6c03f39b31954f125b73cf7546d46d";
const DEMO: &str = "agent-ix/demo-tools";

fn manifest(id: &str, root: &str) -> String {
    format!(
        r#"
        manifest_version = 1
        id = "{id}"
        version = "1.0.0"
        [compatibility]
        host = "*"
        protocols = [1]
        [[commands]]
        root = "{root}"
        [[commands.routes]]
        path = ["inspect"]
        help = "Inspect"
        executable = {{ entrypoint = "bin/demo", mode = "structured" }}
        [[commands.routes.arguments]]
        name = "scenario"
        kind = "positional"
        help = "Scenario"
        [[commands.routes]]
        path = ["export"]
        help = "Export"
        executable = {{ entrypoint = "bin/demo", mode = "passthrough" }}
        [[secrets]]
        name = "service-token"
        description = "Service credential"
        "#
    )
}

/// Clean Linux or macOS builds produced for one independent qualification.
#[derive(Parser)]
struct Inputs {
    /// rust-v0.1.0 executable.
    #[arg(long)]
    reader: PathBuf,
    /// Historical incompatible executable.
    #[arg(long)]
    broken: PathBuf,
    /// Repaired executable built from the reviewed merge.
    #[arg(long)]
    writer: PathBuf,
    /// Full SHA of the reviewed merge.
    #[arg(long)]
    revision: String,
    /// Staging example from that same build.
    #[arg(long)]
    dist: PathBuf,
    /// Local module-fixture example from the repaired tree.
    #[arg(long)]
    fixture: PathBuf,
    /// Parent directory on an executable filesystem for disposable evidence.
    #[arg(long)]
    scratch: PathBuf,
}

/// The paths stay on the evidence volume, including both negative controls.
struct Lab {
    directory: PathBuf,
    dist: PathBuf,
    reader: PathBuf,
    broken: PathBuf,
    writer: PathBuf,
    revision: String,
}

fn digest(path: &Path) -> Test<String> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(buffer.get(..count).ok_or("short read")?);
    }
    Ok(hex::encode(hash.finalize()))
}

fn success(output: &Output) {
    assert!(output.status.success(), "{output:?}");
}

fn run(command: &mut Command) -> Test<Output> {
    let output = command.stdin(Stdio::null()).output()?;
    println!(
        "{command:?} exit={} stdout={:?} stderr={:?}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output)
}

/// Qualification never reads the invoking operator's registrations or credentials.
fn command(home: &Path, binary: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .env_clear()
        .env("HOME", home)
        .env("IX_CONFIG_ROOT", home.join("state"))
        .env("IX_OFFICIAL_CATALOG", "off")
        .env("IX_UPDATE_CHECK", "false")
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C")
        .current_dir(home);
    command
}

fn pin(binary: &Path, revision: &str, version: &str) -> Test {
    let empty = tempfile::tempdir()?;
    let output = run(command(empty.path(), binary).args(["version", "--json"]))?;
    success(&output);
    let identity: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(identity.get("revision").ok_or("no revision")?, revision);
    assert_eq!(identity.get("version").ok_or("no version")?, version);
    assert_eq!(
        identity.get("source_state").ok_or("no source_state")?,
        "clean"
    );
    println!(
        "binary={} sha256={} platform={}/{}",
        binary.display(),
        digest(binary)?,
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    Ok(())
}

impl Lab {
    fn prepare(args: Inputs) -> Test<Self> {
        let reader = args.reader.canonicalize()?;
        let broken = args.broken.canonicalize()?;
        let writer = args.writer.canonicalize()?;
        let fixture = args.fixture.canonicalize()?;
        let dist = args.dist.canonicalize()?;
        if args.revision.len() != 40
            || !args.revision.bytes().all(|byte| byte.is_ascii_hexdigit())
            || matches!(args.revision.as_str(), READER | BROKEN)
        {
            return Err("expected the full repaired revision".into());
        }
        pin(&reader, READER, "0.1.0")?;
        pin(&broken, BROKEN, "0.1.0")?;
        pin(&writer, &args.revision, env!("CARGO_PKG_VERSION"))?;
        let directory = tempfile::Builder::new()
            .prefix("ix-window-")
            .tempdir_in(args.scratch.canonicalize()?)?
            .keep();
        println!("Synthetic evidence: {}", directory.display());
        let lab = Self {
            directory,
            dist,
            reader,
            broken,
            writer,
            revision: args.revision,
        };
        let module = lab.directory.join("demo");
        fs::create_dir_all(module.join("bin"))?;
        fs::hard_link(&fixture, module.join("bin/demo")).map_err(|error| {
            format!("build the fixture on the executable scratch volume: {error}")
        })?;
        fs::write(module.join("ix-module.toml"), manifest(DEMO, "demo"))?;
        package::publish(
            &lab.directory,
            &fixture,
            &manifest("agent-ix/other", "other"),
            &[],
        )?;
        let catalog = lab.directory.join("catalog");
        fs::create_dir(&catalog)?;
        fs::hard_link(
            lab.directory.join("ix-index.json"),
            catalog.join("ix-index.json"),
        )?;
        for (name, binary) in [
            ("reader", &lab.reader),
            ("broken", &lab.broken),
            ("writer", &lab.writer),
            ("bundled", &lab.writer),
        ] {
            let dir = lab.directory.join(name);
            fs::create_dir(&dir)?;
            let mut archive = command(&lab.directory, &lab.dist);
            archive
                .current_dir(std::env::current_dir()?)
                .args(["archive", "--binary"])
                .arg(binary)
                .arg("--dir")
                .arg(&dir);
            if name == "bundled" {
                archive.arg("--catalog").arg(&catalog);
            }
            success(&run(&mut archive)?);
        }
        lab.check_candidate()?;
        Ok(lab)
    }

    /// Cross-check the writer report against both published metadata surfaces.
    fn check_candidate(&self) -> Test {
        let metadata = self.directory.join("writer");
        let file = metadata
            .read_dir()?
            .filter_map(Result::ok)
            .map(|file| file.path())
            .find(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
            .ok_or("no archive record")?;
        let archive: Value = serde_json::from_slice(&fs::read(file)?)?;
        let host: Value = serde_json::from_slice(
            &run(command(&self.directory, &self.writer).args(["version", "--json"]))?.stdout,
        )?;
        let report = host.get("state_formats").ok_or("no writer declarations")?;
        assert_eq!(
            report,
            &json!({"catalog-sources":1,"module-generations":1,"module-authority":1,"tunnel-exposures":1})
        );
        assert_eq!(archive.get("state_formats"), Some(report));
        success(&run(command(&self.directory, &self.dist)
            .current_dir(std::env::current_dir()?)
            .arg("assemble")
            .arg("--dir")
            .arg(&metadata)
            .args(["--previous", "rust-v0.1.0"]))?);
        let published: Value = serde_json::from_slice(&fs::read(metadata.join("candidate.json"))?)?;
        assert_eq!(published.pointer("/platforms/0"), Some(&archive));
        assert_eq!(
            published.pointer("/previous/revision"),
            Some(&json!(READER))
        );
        Ok(())
    }

    fn site(&self, name: &str) -> Test<Site<'_>> {
        let home = self.directory.join(name);
        fs::create_dir(&home)?;
        fs::create_dir(home.join("state"))?;
        let tools = home.join("tools");
        fs::create_dir(&tools)?;
        for program in ["helm", "kubectl", "docker"] {
            fs::hard_link(self.directory.join("demo/bin/demo"), tools.join(program))?;
        }
        let link = home.join("demo");
        fs::create_dir_all(link.join("bin"))?;
        fs::hard_link(self.directory.join("demo/bin/demo"), link.join("bin/demo"))?;
        fs::write(link.join("ix-module.toml"), manifest(DEMO, "demo"))?;
        Ok(Site { lab: self, home })
    }
}

struct Site<'a> {
    lab: &'a Lab,
    home: PathBuf,
}

impl Site<'_> {
    fn add_catalog(&self) -> Test {
        CatalogSources::new(self.state().join("marketplace"))
            .add(package::source(&self.lab.directory)?)?;
        Ok(())
    }

    fn state(&self) -> PathBuf {
        self.home.join("state")
    }
    fn active(&self) -> PathBuf {
        self.home.join("native/bin/ix")
    }

    fn run(&self, host: &Path, args: &[&str]) -> Test<Output> {
        let path = std::env::join_paths([
            self.home.join("tools"),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
        ])?;
        let output = run(command(&self.home, host)
            .env("PATH", path)
            .env("IX_WINDOW_SENTINEL", "synthetic")
            .args(args))?;
        assert!(!self.home.join("broker-effect").try_exists()?);
        Ok(output)
    }

    fn approve(&self, host: &Path, args: &[&str]) {
        let mut invocation = command(&self.home, host);
        invocation.args(args);
        let output = approval::answer(invocation, "y");
        println!("{} {args:?}: {output:?}", host.display());
        success(&output);
    }

    fn install(&self, name: &str) -> Test<Output> {
        run(command(&self.home, &self.lab.dist)
            .arg("install")
            .arg("--dir")
            .arg(self.lab.directory.join(name))
            .arg("--root")
            .arg(self.home.join("native")))
    }

    fn rollback(&self, revision: &str) -> Test<Output> {
        run(command(&self.home, &self.lab.dist)
            .args(["rollback", "--revision", revision])
            .arg("--root")
            .arg(self.home.join("native")))
    }

    fn link(&self, host: &Path) {
        self.approve(host, &["link", self.home.join("demo").to_str().unwrap()]);
    }
}

fn main() -> Test {
    cases::qualify(&Lab::prepare(Inputs::parse())?)
}
