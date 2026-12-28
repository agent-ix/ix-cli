// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Archive a built binary with a record of its source.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::Path;
use std::process::{Command, Output};

use ix_trace_rs::implements;
use serde::Deserialize;

use crate::record::{BINARY, CATALOG, INDEX, Platform, stem};
use crate::{
    Artifact, Code, Error, Inputs, Inventory, MAX_ARCHIVE_MEMBER, OptionalModule, Record, Result,
    digest, output, pack, publish, read, read_bounded,
};

/// The `version --json` report. A later binary may add members.
#[derive(Debug, Deserialize)]
pub(crate) struct Identity {
    pub(crate) version: String,
    pub(crate) revision: String,
    pub(crate) source_state: String,
    #[serde(default)]
    pub(crate) state_formats: BTreeMap<String, u8>,
}

/// Runs a binary without operator settings or modules.
fn isolated(binary: &Path, args: &[&str]) -> Result<Output> {
    let home = tempfile::tempdir().map_err(Error::storage(binary))?;
    let mut command = Command::new(binary);
    command
        .args(args)
        .env_clear()
        .env("HOME", home.path())
        .env("IX_CONFIG_ROOT", home.path().join("config"))
        .current_dir(home.path());
    output(&mut command).map_err(Error::storage(binary))
}

fn ask(binary: &Path, args: &[&str]) -> Result<String> {
    let output = isolated(binary, args)?;
    if !output.status.success() {
        let message = format!("{} {} failed", binary.display(), args.join(" "));
        return Err(Error::new(Code::Identity, message));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| Error::new(Code::Identity, "the binary printed text that is not UTF-8"))
}

pub(crate) fn identity(binary: &Path) -> Result<Identity> {
    serde_json::from_str(&ask(binary, &["version", "--json"])?)
        .map_err(|error| Error::new(Code::Identity, format!("{}: {error}", binary.display())))
}

pub(crate) fn git(repository: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(args)
        .output()
        .map_err(Error::storage(repository))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        let reason = String::from_utf8_lossy(&output.stderr);
        Err(Error::new(Code::Inputs, reason.trim()))
    }
}

/// Text of a file as committed.
fn committed(repository: &Path, revision: &str, file: &str) -> Result<String> {
    String::from_utf8(git(repository, &["show", &format!("{revision}:{file}")])?)
        .map_err(|_| Error::new(Code::Inputs, format!("{file} is not UTF-8")))
}

fn parse(file: &str, text: &str) -> Result<toml::Table> {
    toml::from_str(text).map_err(|error| Error::new(Code::Inputs, format!("{file}: {error}")))
}

/// Every file of a catalog directory by its name within it, in name order.
#[implements("FR-214-AC-8")]
fn catalog_files(directory: &Path) -> Result<Vec<(String, Vec<u8>)>> {
    let mut found = BTreeMap::new();
    let mut pending = vec![directory.to_owned()];
    while let Some(current) = pending.pop() {
        for entry in current.read_dir().map_err(Error::storage(&current))? {
            let entry = entry.map_err(Error::storage(&current))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(Error::storage(&path))?;
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            let name = path
                .strip_prefix(directory)
                .ok()
                .and_then(Path::to_str)
                .filter(|_| kind.is_file());
            let Some(name) = name else {
                let message = format!("{} is not a regular file", path.display());
                return Err(Error::new(Code::Inputs, message));
            };
            if entry.metadata().map_err(Error::storage(&path))?.len() > MAX_ARCHIVE_MEMBER {
                return Err(Error::new(
                    Code::Inputs,
                    format!("{} exceeds the catalog file size limit", path.display()),
                ));
            }
            let file = File::open(&path).map_err(Error::storage(&path))?;
            let bytes = read_bounded(file, MAX_ARCHIVE_MEMBER).map_err(|error| {
                if error.kind() == std::io::ErrorKind::InvalidData {
                    Error::new(
                        Code::Inputs,
                        format!("{} exceeds the catalog file size limit", path.display()),
                    )
                } else {
                    Error::storage(&path)(error)
                }
            })?;
            found.insert(name.to_owned(), bytes);
        }
    }
    if !found.contains_key(INDEX) {
        let message = format!("{} has no {INDEX}", directory.display());
        return Err(Error::new(Code::Inputs, message));
    }
    Ok(found.into_iter().collect())
}

/// Archives `binary` into `output` with a record of the commit it was built from. With a
/// `catalog` directory the archive is the standard download, else it holds `ix` alone.
///
/// # Errors
/// Refuses a binary that does not name a clean commit of `repository`, a catalog without
/// an index or with another entry than files, and an archive that already exists.
#[implements("FR-214-AC-1", "FR-214-AC-8", "FR-057-AC-2")]
pub fn archive(
    repository: &Path,
    binary: &Path,
    catalog: Option<&Path>,
    output: &Path,
) -> Result<Record> {
    let platform = Platform::host()?;
    let binary = binary.canonicalize().map_err(Error::storage(binary))?;
    let identity = identity(&binary)?;
    let revision = &identity.revision;
    if identity.source_state != "clean" {
        let message = format!(
            "the binary was built from a {} source",
            identity.source_state
        );
        return Err(Error::new(Code::Identity, message));
    }
    if revision.len() != 40 || !revision.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::new(Code::Identity, "the binary names no commit"));
    }

    let lock = committed(repository, revision, "Cargo.lock")?;
    let license_text = committed(repository, revision, "LICENSE")?;
    let manifest = parse(
        "Cargo.toml",
        &committed(repository, revision, "Cargo.toml")?,
    )?;
    let license = ["workspace", "package", "license"]
        .iter()
        .try_fold(&toml::Value::Table(manifest), |value, key| value.get(key))
        .and_then(toml::Value::as_str)
        .ok_or_else(|| Error::new(Code::Inputs, "Cargo.toml names no license"))?
        .to_owned();

    let bytes = read(&binary)?;
    let catalog = catalog.map(catalog_files).transpose()?.unwrap_or_default();
    let beside: Vec<_> = catalog
        .iter()
        .map(|(name, bytes)| (format!("{CATALOG}/{name}"), bytes))
        .collect();
    let mut files: Vec<(&str, &[u8], u32)> = vec![
        (BINARY, &bytes, 0o755),
        ("LICENSE", license_text.as_bytes(), 0o644),
    ];
    files.extend(
        beside
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice(), 0o644)),
    );
    let packed = pack(&files).map_err(Error::storage(output))?;
    let record = Record {
        archive: Artifact {
            file: format!(
                "{}.tar.gz",
                stem(&identity.version, platform.target, !catalog.is_empty())
            ),
            sha256: digest(&packed),
        },
        target: platform.target.to_owned(),
        catalog: catalog
            .iter()
            .map(|(name, bytes)| Artifact {
                file: name.clone(),
                sha256: digest(bytes),
            })
            .collect(),
        license,
        inputs: Inputs {
            cargo_lock_sha256: digest(lock.as_bytes()),
            git_sources: git_sources(&lock),
        },
        binary_sha256: digest(&bytes),
        glibc: (platform.npm_os == "linux")
            .then(|| glibc(&bytes))
            .flatten(),
        inventory: Inventory {
            standard: standard(&binary)?,
            optional: optional(repository, revision, &binary)?,
        },
        version: identity.version,
        revision: identity.revision,
        state_formats: identity.state_formats,
    };
    publish(&output.join(&record.archive.file), &packed)?;
    let json = serde_json::to_vec_pretty(&record)
        .map_err(|error| Error::new(Code::Storage, error.to_string()))?;
    publish(&output.join(record.file()), &json)?;
    Ok(record)
}

fn git_sources(lock: &str) -> Vec<String> {
    let sources: BTreeSet<_> = lock
        .lines()
        .filter_map(|line| line.strip_prefix("source = \"git+")?.strip_suffix('"'))
        .map(str::to_owned)
        .collect();
    sources.into_iter().collect()
}

/// The newest `GLIBC_2.<minor>` symbol version in the binary.
fn glibc(bytes: &[u8]) -> Option<String> {
    const PREFIX: &[u8] = b"GLIBC_2.";
    let minor = bytes
        .windows(PREFIX.len() + 3)
        .filter_map(|window| window.strip_prefix(PREFIX))
        .filter_map(|tail| {
            let digits: Vec<u8> = tail
                .iter()
                .copied()
                .take_while(u8::is_ascii_digit)
                .collect();
            std::str::from_utf8(&digits).ok()?.parse::<u16>().ok()
        })
        .max()?;
    Some(format!("2.{minor}"))
}

/// Every route in the help of the binary.
#[implements("FR-214-AC-1")]
fn standard(binary: &Path) -> Result<Vec<String>> {
    let mut routes = BTreeSet::new();
    let mut topics = vec![String::new()];
    while let Some(topic) = topics.pop() {
        let mut args: Vec<_> = topic.split_whitespace().collect();
        args.push("--help");
        let help = ask(binary, &args)?;
        let mut section = "";
        for line in help.lines() {
            // A description that continues on the next line has a deeper indent.
            match line.strip_prefix("  ").filter(|row| !row.starts_with(' ')) {
                None if !line.starts_with(' ') => section = line,
                Some(row) => {
                    let name = row.split("  ").next().unwrap_or(row).trim_end();
                    match section {
                        "TOPICS" => topics.push(name.to_owned()),
                        "COMMANDS" if name != "help" && !name.ends_with(" help") => {
                            routes.insert(name.to_owned());
                        }
                        _ => {}
                    }
                }
                None => {}
            }
        }
    }
    if routes.is_empty() {
        return Err(Error::new(Code::Identity, "the binary lists no commands"));
    }
    Ok(routes.into_iter().collect())
}

/// A reserved external root names its provider even when no module is installed.
#[implements("FR-214-AC-1")]
fn external_tool(root: &str, output: &Output) -> Result<Option<OptionalModule>> {
    let invalid = || {
        Error::new(
            Code::Identity,
            format!("the binary did not identify the status of {root}"),
        )
    };
    let record: serde_json::Value =
        serde_json::from_slice(&output.stderr).map_err(|_| invalid())?;
    let field = |name: &str| record.get(name).and_then(serde_json::Value::as_str);
    if !output.stdout.is_empty() || field("severity") != Some("error") {
        return Err(invalid());
    }
    // The pinned reader reports unknown command (5) for unreserved roots.
    // A host that names the provider refuses (2) with its install command.
    match (output.status.code(), field("kind")) {
        (Some(5), Some("command_not_found")) => Ok(None),
        (Some(2), Some("provider_unavailable")) => {
            let module = format!("agent-ix/{root}");
            let remedy = format!("ix install {module}");
            if field("subject") != Some(root) || field("remedy") != Some(remedy.as_str()) {
                return Err(invalid());
            }
            Ok(Some(OptionalModule {
                module,
                routes: vec![root.to_owned()],
            }))
        }
        _ => Err(invalid()),
    }
}

/// Committed module routes and external tool roots reserved by this binary.
#[implements("FR-214-AC-1")]
fn optional(repository: &Path, revision: &str, binary: &Path) -> Result<Vec<OptionalModule>> {
    #[derive(Deserialize)]
    struct Module {
        id: String,
        commands: Vec<Root>,
    }
    #[derive(Deserialize)]
    struct Root {
        root: String,
        routes: Vec<Route>,
    }
    #[derive(Deserialize)]
    struct Route {
        path: Vec<String>,
    }

    let files = git(
        repository,
        &["ls-tree", "-r", "--name-only", revision, "crates"],
    )?;
    let mut modules = Vec::new();
    for file in String::from_utf8_lossy(&files).lines() {
        let parts: Vec<_> = file.split('/').collect();
        if !matches!(parts.as_slice(), ["crates", _, "module", "ix-module.toml"]) {
            continue;
        }
        let module: Module = toml::from_str(&committed(repository, revision, file)?)
            .map_err(|error| Error::new(Code::Inputs, format!("{file}: {error}")))?;
        let routes = module.commands.iter().flat_map(|command| {
            command.routes.iter().map(|route| {
                [&[command.root.clone()][..], &route.path]
                    .concat()
                    .join(" ")
            })
        });
        modules.push(OptionalModule {
            routes: routes.collect(),
            module: module.id,
        });
    }
    // FR-200 lists planned roots too. Only the archived host decides which it names.
    // A root whose manifest is in this revision is already listed.
    for root in ["flow", "board", "relay"] {
        let id = format!("agent-ix/{root}");
        if modules.iter().any(|module| module.module == id) {
            continue;
        }
        let output = isolated(binary, &["--diagnostics-format=json", root])?;
        if let Some(tool) = external_tool(root, &output)? {
            modules.push(tool);
        }
    }
    Ok(modules)
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::{ExitStatus, Output};

    use ix_trace_rs::trace;
    use serde_json::json;

    use super::{OptionalModule, external_tool};

    #[test]
    #[trace("FR-214-AC-1")]
    fn external_roots_require_the_archived_hosts_matching_refusal() -> crate::Result<()> {
        for root in ["flow", "board", "relay"] {
            let module = format!("agent-ix/{root}");
            let mut output = Output {
                status: ExitStatus::from_raw(2 << 8),
                stdout: Vec::new(),
                stderr: json!({
                    "kind": "provider_unavailable", "subject": root,
                    "remedy": format!("ix install {module}"), "severity": "error"
                })
                .to_string()
                .into_bytes(),
            };
            assert_eq!(
                external_tool(root, &output)?,
                Some(OptionalModule {
                    module,
                    routes: vec![root.to_owned()]
                })
            );
            assert!(external_tool("other", &output).is_err());
            output.status = ExitStatus::from_raw(4 << 8);
            assert!(external_tool(root, &output).is_err());
            output.status = ExitStatus::from_raw(5 << 8);
            output.stderr =
                br#"{"kind":"command_not_found","severity":"error","remedy":"ix --help"}"#.to_vec();
            assert_eq!(external_tool(root, &output)?, None);
            output.stderr.clear();
            assert!(external_tool(root, &output).is_err());
        }
        Ok(())
    }
}
