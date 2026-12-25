// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Synthetic modules and host invocations for the authoring tests.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

/// Test directories beside the `module-fixture` example, so that it can be linked.
pub(super) struct Workspace {
    directory: TempDir,
}

impl Workspace {
    pub(super) fn new() -> Self {
        let tests = std::env::current_exe().expect("test binary");
        let tests = tests.parent().expect("test directory");
        let directory = tempfile::tempdir_in(tests).expect("workspace");
        for name in ["out", "root"] {
            fs::create_dir(directory.path().join(name)).expect("workspace directory");
        }
        Self { directory }
    }

    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    pub(super) fn out(&self) -> PathBuf {
        self.path("out")
    }

    pub(super) fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ix"));
        command
            .args(["--diagnostics-format=json", "--config-root"])
            .arg(self.path("root"));
        command
    }

    pub(super) fn ix<S: AsRef<OsStr>>(&self, args: impl IntoIterator<Item = S>) -> Output {
        self.command().args(args).output().expect("run native ix")
    }

    pub(super) fn module(&self, action: &str, path: &Path, options: &[&str]) -> Output {
        self.ix([OsStr::new("module"), OsStr::new(action), path.as_os_str()]
            .into_iter()
            .chain(options.iter().map(OsStr::new)))
    }

    pub(super) fn package(&self, path: &Path, options: &[&str]) -> Output {
        let out = self.out();
        let out = out.to_str().expect("UTF-8 workspace");
        let options: Vec<_> = ["--output-dir", out, "--json"]
            .into_iter()
            .chain(options.iter().copied())
            .collect();
        self.module("package", path, &options)
    }

    /// Writes a module whose executable is the shared synthetic fixture.
    pub(super) fn executable(&self, name: &str, cases: &str) -> PathBuf {
        let module = self.path(name);
        fs::create_dir_all(module.join("bin")).expect("module directory");
        let fixture = std::env::current_exe()
            .expect("test binary")
            .parent()
            .expect("test directory")
            .with_file_name("examples")
            .join("module-fixture");
        // A hard link gives an executable that is never open for writing.
        fs::hard_link(&fixture, module.join("bin/demo")).unwrap_or_else(|error| {
            panic!(
                "run `cargo test -p ix` to build {}: {error}",
                fixture.display()
            )
        });
        fs::write(module.join("ix-module.toml"), EXECUTABLE).expect("manifest");
        fs::write(module.join("ix-module-test.toml"), cases).expect("fixtures");
        module
    }

    /// Writes a module whose only route runs `program` as a passthrough script.
    pub(super) fn script(&self, name: &str, program: &str, cases: &str) -> PathBuf {
        let module = self.path(name);
        fs::create_dir_all(module.join("bin")).expect("module directory");
        fs::write(module.join("bin/demo"), program).expect("program");
        set_mode(&module.join("bin/demo"), 0o755);
        let split = "[[commands.routes]]";
        let (header, _) = EXECUTABLE.split_once(split).expect("header");
        let (_, raw) = EXECUTABLE.rsplit_once(split).expect("route");
        fs::write(
            module.join("ix-module.toml"),
            format!("{header}{split}{raw}"),
        )
        .expect("manifest");
        fs::write(module.join("ix-module-test.toml"), cases).expect("fixtures");
        module
    }

    /// Writes a module whose server start target records that it ran.
    pub(super) fn declarative(&self, name: &str) -> PathBuf {
        let module = self.path(name);
        fs::create_dir_all(module.join("bin")).expect("module directory");
        fs::write(module.join("ix-module.toml"), DECLARATIVE).expect("manifest");
        let started = self.path("started");
        let script = format!("#!/bin/sh\n: > '{}'\n", started.display());
        fs::write(module.join("bin/server"), script).expect("server");
        set_mode(&module.join("bin/server"), 0o755);
        module
    }
}

pub(super) const EXECUTABLE: &str = r#"
manifest_version = 1
id = "acme/demo"
version = "1.2.0"

[compatibility]
host = ">=0.1.0"
protocols = [1]

[[commands]]
root = "demo"

[[commands.routes]]
path = ["ask"]
help = "Serve one structured exchange"
executable = { entrypoint = "bin/demo", mode = "structured" }
arguments = [{ name = "scenario", kind = "positional", help = "Scenario" }]

[[commands.routes]]
path = ["raw"]
help = "Run a passthrough scenario"
executable = { entrypoint = "bin/demo", mode = "passthrough" }
"#;

pub(super) const DECLARATIVE: &str = r#"
manifest_version = 1
id = "acme/api"
version = "1.0.0"

[compatibility]
host = ">=0.1.0"

[[servers]]
name = "api"
start = { entrypoint = "bin/server", mode = "passthrough" }
requires_config = ["port"]

[[config]]
name = "port"
kind = "integer"

[[elements]]
name = "starter"
repository = "https://example.com/acme/starter.git"
revision = "0123456789abcdef0123456789abcdef01234567"

[[profiles]]
name = "dev"
members = [
  { module = "acme/api", kind = "server", name = "api" },
  { module = "acme/api", kind = "element", name = "starter" },
]
"#;

/// Cases that cover both routes of [`EXECUTABLE`].
pub(super) const CASES: &str = r#"
[[cases]]
name = "answers"
command = ["demo", "ask"]
arguments = ["ok"]
expect = { report = "ok" }

[[cases]]
name = "refuses"
command = ["demo", "ask"]
arguments = ["refused"]
expect = { report = "refused" }

[[cases]]
name = "exits"
command = ["demo", "raw"]
arguments = ["exit", "7"]
expect = { exit = 7 }
"#;

pub(super) fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("file mode");
}

pub(super) fn success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

pub(super) fn result(output: &Output) -> Value {
    success(output);
    assert_eq!(output.stderr, b"");
    serde_json::from_slice(&output.stdout).expect("JSON result")
}

/// Every path below a directory with the bytes of its files.
pub(super) fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).expect("directory") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                pending.push(path.clone());
                found.insert(path, None);
            } else {
                let bytes = fs::read(&path).expect("file");
                found.insert(path, Some(bytes));
            }
        }
    }
    found
}
