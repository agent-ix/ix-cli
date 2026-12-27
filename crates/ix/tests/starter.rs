// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! FR-187 through a staged Linux distribution. Each tool module contains its own program.
//! The synthetic set runs on the current host.
//!
//! The ignored replay of recorded catalogs needs reviewed local inputs. Set
//! `IX_TEST_STARTER` to a directory with the clean db77890 ix binary (`ix`),
//! the locked runner (`ix-flow`), `a/ix-catalog` and `b/ix-catalog` from the
//! AGE-2377 operator run. No downloads.
//! Live acceptance and source pins: AGE-2377 comment 43508eee.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

#[allow(
    clippy::panic,
    clippy::unwrap_used,
    reason = "the shared PTY harness fails on terminal setup errors"
)]
#[path = "support/approval.rs"]
mod approval;
#[path = "support/package.rs"]
mod package;

#[path = "starter/catalog.rs"]
mod catalog;
#[path = "starter/dispatch.rs"]
mod dispatch;
use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ix_marketplace::lifecycle::ReceiptId;
use ix_trace_rs::trace;
use serde_json::Value;
use tempfile::TempDir;

type Test = Result<(), Box<dyn Error>>;
const IX: &str = env!("CARGO_BIN_EXE_ix");
const TOOLS: [&str; 3] = ["flow", "quire", "quoin"];

fn success(output: Output) -> Output {
    assert!(output.status.success(), "{output:?}");
    output
}

/// Compile a small program for the synthetic command packages. It reports its version, and like
/// Quire it validates only with a specification module in its search path, which it prints.
fn reporter(root: &Path, version: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let source = root.join("tool.rs");
    fs::write(
        &source,
        r#"fn main() {
        let command = std::env::args().nth(1);
        if command.as_deref() == Some("validate") {
            let path = std::env::var("IX_FILAMENT_MODULES_PATH").unwrap_or_default();
            println!("{path}");
            let entries = std::fs::read_dir(path).into_iter().flatten().flatten();
            let modules = entries.filter(|entry| entry.path().join("manifest.yaml").is_file());
            std::process::exit(if modules.count() == 0 { 3 } else { 0 });
        }
        assert_eq!(command.as_deref(), Some("--version"));
        println!("{}", env!("TOOL_VERSION"));
    }"#,
    )?;
    let binary = root.join("tool");
    success(
        Command::new("rustc")
            .env("TOOL_VERSION", version)
            .arg(source)
            .arg("-o")
            .arg(&binary)
            .output()?,
    );
    Ok(fs::read(binary)?)
}

struct Distribution {
    root: TempDir,
    bin: PathBuf,
}

impl Distribution {
    fn new(resources: Option<&Path>) -> Result<Self, Box<dyn Error>> {
        let target = Path::new(IX).parent().ok_or("missing host directory")?;
        let root = tempfile::tempdir_in(target)?;
        let bin = root.path().join("bin");
        fs::create_dir_all(bin.join("ix-catalog"))?;
        fs::create_dir(root.path().join("home"))?;
        let host = bin.join("ix");
        if let Some(inputs) = resources {
            fs::copy(inputs.join("ix"), &host)?;
            catalog::qualify_host(&host)?;
        } else {
            fs::hard_link(IX, &host)?;
        }
        Ok(Self { root, bin })
    }

    fn publish(&self, version: &str) -> Test {
        let catalog = self.bin.join("ix-catalog");
        let program = reporter(self.root.path(), version)?;
        for name in TOOLS {
            let manifest = format!(
                r#"
                manifest_version = 1
                id = "agent-ix/{name}"
                version = "{version}"
                [compatibility]
                host = "*"
                [[commands]]
                root = "{name}"
                routes = [{{path = [], help = "Version fixture", executable = {{entrypoint = "bin/tool", mode = "passthrough"}}}}]
            "#
            );
            package::publish_files(&catalog, &manifest, &[("bin/tool", &program, 0o500)], &[])?;
        }
        let members = TOOLS
            .map(|name| format!(r#"{{module="agent-ix/{name}",kind="command",name="{name}"}}"#));
        let manifest = format!(
            "manifest_version = 1\nid = \"agent-ix/starter\"\nversion = \"{version}\"\n\
             [compatibility]\nhost = \"*\"\n[[bundles]]\nname = \"starter\"\nmembers = [{}]\n",
            members.join(", ")
        );
        let exact = TOOLS.map(|name| format!("agent-ix/{name}@={version}"));
        package::publish_files(
            &catalog,
            &manifest,
            &[],
            &exact.each_ref().map(String::as_str),
        )?;
        Ok(())
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(self.bin.join("ix"));
        command
            .current_dir(self.root.path())
            .env_clear()
            .env("HOME", self.root.path().join("home"))
            .env("PATH", &self.bin)
            .env("IX_UPDATE_CHECK", "false")
            .env("IX_OFFICIAL_CATALOG", "on")
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .arg("--no-project-config")
            .arg("--config-root")
            .arg(self.root.path().join("state"))
            .args(args);
        command
    }

    fn run(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let output = success(self.command(args).stdin(Stdio::null()).output()?);
        Ok(String::from_utf8(output.stdout)?)
    }

    fn active(&self, expected: &[&str], version: &str) -> Result<Vec<Value>, Box<dyn Error>> {
        let mut rows: Vec<Value> = serde_json::from_str(&self.run(&["modules", "--json"])?)?;
        rows.retain(|row| row.get("activation").is_some_and(|id| !id.is_null()));
        assert_eq!(rows.len(), expected.len(), "{rows:?}");
        for name in expected {
            let id = format!("agent-ix/{name}");
            let row = rows
                .iter()
                .find(|row| {
                    row.pointer("/artifact/module").and_then(Value::as_str) == Some(id.as_str())
                })
                .ok_or_else(|| format!("missing {id}"))?;
            assert_eq!(
                row.pointer("/artifact/version").and_then(Value::as_str),
                Some(version)
            );
            assert_eq!(
                row.pointer("/artifact/source").and_then(Value::as_str),
                Some("official")
            );
        }
        Ok(rows)
    }
}

#[trace("FR-187-AC-1", "FR-187-AC-3", "FR-187-AC-4", "FR-173-AC-4")]
#[test]
fn offline_starter_moves_together_and_respects_standalone_tools() -> Test {
    let site = Distribution::new(None)?;
    let standalone = reporter(site.root.path(), "standalone")?;
    for name in ["quire", "quoin"] {
        let path = site.bin.join(name);
        fs::write(&path, &standalone)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    site.publish("1.0.0")?;
    let install = ["install", "agent-ix/starter", "--offline"];
    let refused = site
        .command(&install)
        .env("IX_APPROVED_RELEASE", "agent-ix/starter@1.1.0")
        .stdin(Stdio::null())
        .output()?;
    assert!(!refused.status.success());
    site.active(&[], "1.0.0")?;
    let installed = success(approval::answer(site.command(&install), "y"));
    // Terminal wrapping can split a long path even in the middle of a component.
    let plan = String::from_utf8(installed.stderr)?
        .split_whitespace()
        .collect::<String>();
    for name in ["quire", "quoin"] {
        let path = site.bin.join(name);
        assert!(
            plan.contains(&format!("{name}isalreadyinstalledat{}", path.display())),
            "{plan}"
        );
        assert_eq!(site.run(&[name, "--version"])?.trim(), "1.0.0");
    }
    // `PATH` has no `ix-flow`, so only the module can answer.
    assert!(!site.bin.join("ix-flow").exists());
    assert_eq!(site.run(&["flow", "--version"])?.trim(), "1.0.0");
    let set = ["flow", "quire", "quoin", "starter"];
    let first = site.active(&set, "1.0.0")?;
    site.publish("1.1.0")?;
    let update = success(approval::answer(
        site.command(&["update", "--modules", "--offline"]),
        "y",
    ));
    let second = site.active(&set, "1.1.0")?;
    let generation = second
        .first()
        .ok_or("empty update")?
        .pointer("/activation/generation")
        .ok_or("missing generation")?;
    assert!(
        second
            .iter()
            .all(|row| row.pointer("/activation/generation") == Some(generation))
    );
    let report = String::from_utf8(update.stdout)?;
    let rollback = report
        .lines()
        .find_map(|line| line.trim().strip_prefix("ix rollback "))
        .ok_or("no rollback command")?;
    let args: Vec<_> = std::iter::once("rollback")
        .chain(rollback.split_whitespace())
        .collect();
    success(approval::answer(site.command(&args), "y"));
    let restored = site.active(&set, "1.0.0")?;
    for row in &first {
        assert!(
            restored
                .iter()
                .any(|active| active.get("receipt") == row.get("receipt")
                    && row.get("receipt").is_some())
        );
    }
    let quoin = restored
        .iter()
        .find(|row| {
            row.pointer("/artifact/module").and_then(Value::as_str) == Some("agent-ix/quoin")
        })
        .ok_or("missing quoin")?;
    let receipt: ReceiptId =
        serde_json::from_value(quoin.get("receipt").ok_or("missing receipt")?.clone())?;
    success(approval::answer(
        site.command(&["uninstall", &receipt.to_string()]),
        "y",
    ));
    site.active(&["flow", "quire"], "1.0.0")?;
    success(approval::answer(
        site.command(&["update", "--modules", "--offline"]),
        "y",
    ));
    site.active(&["flow", "quire"], "1.1.0")?;
    for name in ["quire", "quoin"] {
        assert_eq!(fs::read(site.bin.join(name))?, standalone);
    }
    Ok(())
}

#[trace("FR-187-AC-5")]
#[test]
fn an_offline_setup_validates_with_the_carried_specification_modules() -> Test {
    let site = Distribution::new(None)?;
    site.publish("1.0.0")?;
    let install = ["install", "agent-ix/starter", "--offline"];
    success(approval::answer(site.command(&install), "y"));
    let validate = |root: &str, settings: &[(&str, &str)]| -> Result<_, Box<dyn Error>> {
        let mut command = site.command(&[root, "validate"]);
        let output = command.envs(settings.iter().copied()).output()?;
        let path = String::from_utf8(output.stdout)?.trim().to_owned();
        Ok((output.status.code(), path))
    };
    let none = (Some(3), String::new());
    let module = |directory: &Path| -> Test {
        fs::create_dir_all(directory.join("spec-artifacts-iso"))?;
        fs::write(directory.join("spec-artifacts-iso/manifest.yaml"), "")?;
        Ok(())
    };

    // A distribution without the modules, such as the small download, sets nothing.
    assert_eq!(validate("quire", &[])?, none);

    let carried = site.bin.canonicalize()?.join("ix-catalog/spec-modules");
    module(&carried)?;
    let carried = (Some(0), carried.display().to_string());
    assert_eq!(validate("quire", &[])?, carried);
    let empty = [("IX_FILAMENT_MODULES_PATH", ""), ("IX_SCHEMA_PATH", "")];
    assert_eq!(validate("quire", &empty)?, carried);
    assert_eq!(validate("quoin", &[])?, none);

    // A setting of the operator is passed on as it is.
    let own = [("IX_FILAMENT_MODULES_PATH", "/own")];
    assert_eq!(validate("quire", &own)?, (Some(3), "/own".into()));
    assert_eq!(validate("quire", &[("IX_SCHEMA_PATH", "/own")])?, none);

    // Only an installed module, in the config root that Quire reads, replaces the carried ones.
    let other = site.root.path().join("other");
    module(&other.join("filament/modules"))?;
    let other = other.display().to_string();
    assert_eq!(validate("quire", &[("IX_HOME", &other)])?, none);
    let installed = site.root.path().join("home/.ix/filament/modules");
    fs::create_dir_all(installed.join("interrupted"))?;
    assert_eq!(validate("quire", &[])?, carried);
    module(&installed)?;
    assert_eq!(validate("quire", &[])?, none);
    Ok(())
}
