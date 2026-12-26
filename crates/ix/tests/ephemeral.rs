// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Cleanup of throwaway clusters against scripted Docker and kind programs (FR-185).

#![cfg(unix)]

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::{Command, Output};

use ix_trace_rs::trace;
use serde_json::json;
use tempfile::TempDir;

type Test = Result<(), Box<dyn Error>>;

const NAME: &str = "ix-e2e-0123456789ab";
const ENDPOINT: &str = "unix:///recorded/docker.sock";

/// `docker inspect` of the one node that `kind get nodes` names.
const INSPECT: &str = r#"case "$*" in
*'{{.Image}}'*) echo sha256:node ;;
*) printf '[{"Id":"%064d","Name":"/%s-control-plane","State":{"Running":true},"Config":{"Labels":{"io.x-k8s.kind.cluster":"%s"}},"Mounts":[]}]' 1 NAME NAME ;;
esac"#;

/// One recorded cluster of an ended run, and the programs that answer for its daemon.
struct Site(TempDir);

impl Site {
    /// `docker` answers `info` as the daemon `id` and runs `container` for `docker run`.
    fn new(id: &str, container: &str) -> Result<Self, Box<dyn Error>> {
        let site = Self(TempDir::new()?);
        for directory in ["tools", "home", "data"] {
            fs::create_dir(site.path(directory))?;
        }
        site.docker(id, container)?;
        // The cluster exists until the deletion.
        fs::write(site.path("cluster"), NAME)?;
        site.program(
            "kind",
            "case \"$1 $2\" in\n\"get clusters\") cat \"$SITE/cluster\" ;;\n\
             \"get nodes\") echo \"$4-control-plane\" ;;\n\
             \"delete cluster\") : > \"$SITE/cluster\" ;;\nesac",
        )?;
        let record = site.record();
        fs::create_dir_all(record.parent().ok_or("record directory")?)?;
        fs::write(
            record,
            json!({
                "name": NAME, "endpoint": ENDPOINT, "daemon": "recorded",
                "node_image": "sha256:node",
            })
            .to_string(),
        )?;
        fs::create_dir_all(site.data().join("vault-keys"))?;
        fs::write(site.data().join("vault-keys/key"), "key")?;
        Ok(site)
    }

    /// Script the daemon `id`, which has the node and runs `container` for `docker run`.
    fn docker(&self, id: &str, container: &str) -> Test {
        self.program(
            "docker",
            &format!(
                "case \"$1\" in\ninfo) echo {id} ;;\ninspect) {} ;;\nrun) {container} ;;\n*) exit 1 ;;\nesac",
                INSPECT.replace("NAME", NAME)
            ),
        )
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.0.path().join(relative)
    }

    fn record(&self) -> PathBuf {
        self.path("home/.cache/ix/ephemeral")
            .join(NAME)
            .join("record.json")
    }

    fn data(&self) -> PathBuf {
        self.path("home/.ix/clusters").join(NAME)
    }

    /// Write a program that logs its Docker address and arguments.
    ///
    /// Another process writes the executable. A write handle in this one could leak into
    /// a concurrent child and make the new file busy.
    fn program(&self, name: &str, body: &str) -> Test {
        let source = self.path("script");
        fs::write(
            &source,
            format!(
                "#!/bin/sh\necho \"{name} $DOCKER_HOST $DOCKER_CONTEXT $*\" >> \"$SITE/calls\"\n{body}\n"
            ),
        )?;
        let installed = Command::new("/usr/bin/install")
            .args(["-m", "700"])
            .args([source, self.path("tools").join(name)])
            .status()?;
        assert!(installed.success());
        Ok(())
    }

    fn cleanup(&self) -> Result<Output, Box<dyn Error>> {
        Ok(Command::new(env!("CARGO_BIN_EXE_ix"))
            .args(["local", "ephemeral", "cleanup"])
            .env("HOME", self.path("home"))
            .env("SITE", self.0.path())
            .env(
                "PATH",
                std::env::join_paths([
                    self.path("tools"),
                    PathBuf::from("/usr/bin"),
                    PathBuf::from("/bin"),
                ])?,
            )
            // Another daemon is selected now.
            .env("DOCKER_HOST", "unix:///other/docker.sock")
            .env("DOCKER_CONTEXT", "other")
            .output()?)
    }

    fn calls(&self) -> Result<String, Box<dyn Error>> {
        Ok(fs::read_to_string(self.path("calls"))?)
    }

    fn exists(&self) -> Result<bool, Box<dyn Error>> {
        Ok(!fs::read(self.path("cluster"))?.is_empty())
    }

    /// Whether this user can be kept out of a directory by its mode.
    fn can_be_refused(&self) -> Result<bool, Box<dyn Error>> {
        let closed = self.data().join("vault-keys");
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000))?;
        Ok(fs::read_dir(closed).is_err())
    }
}

#[trace("FR-185-AC-6")]
#[test]
fn cleanup_uses_the_recorded_address_and_removes_everything() -> Test {
    let site = Site::new("recorded", "exit 1")?;
    let output = site.cleanup()?;
    assert!(output.status.success(), "{output:?} {}", site.calls()?);
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!("{NAME}: deleted\n")
    );
    assert!(!site.exists()? && !site.record().exists() && !site.data().exists());
    let calls = site.calls()?;
    for call in calls.lines() {
        // The empty second word is the Docker context.
        assert!(
            call.starts_with(&format!("docker {ENDPOINT}  "))
                || call.starts_with(&format!("kind {ENDPOINT}  ")),
            "{call}"
        );
    }
    assert!(calls.contains("delete cluster"), "{calls}");
    Ok(())
}

#[trace("FR-185-AC-6", "FR-185-AC-3")]
#[test]
fn cleanup_keeps_the_record_when_another_daemon_answers() -> Test {
    let site = Site::new("another", "exit 1")?;
    // The other daemon has no such cluster, which proves nothing.
    fs::write(site.path("cluster"), "")?;
    let output = site.cleanup()?;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let line = String::from_utf8(output.stdout)?;
    assert!(
        line.starts_with(&format!("{NAME}: not deleted: ")),
        "{line}"
    );
    assert!(site.record().exists() && site.data().exists());
    assert!(!site.calls()?.contains("delete cluster"));

    // Without an answer nothing is proven either.
    site.program("docker", "exit 1")?;
    let output = site.cleanup()?;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(site.record().exists() && site.data().exists());
    Ok(())
}

#[trace("FR-185-AC-7")]
#[test]
fn host_data_that_remains_keeps_the_record_until_a_container_removes_it() -> Test {
    let site = Site::new("recorded", "exit 1")?;
    if !site.can_be_refused()? {
        return Ok(());
    }
    let output = site.cleanup()?;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let line = String::from_utf8(output.stdout)?;
    assert!(
        line.contains("not deleted") && line.contains(&site.data().display().to_string()),
        "{line}"
    );
    assert!(!site.exists()? && site.record().exists());

    // The cluster is gone now, so only the recorded image can name the container.
    let data = site.data().display().to_string();
    site.docker(
        "recorded",
        &format!("chmod 700 '{data}/vault-keys' && rm -r '{data}/vault-keys'"),
    )?;
    let output = site.cleanup()?;
    assert!(output.status.success(), "{output:?}");
    assert!(!site.record().exists() && !site.data().exists());
    let calls = site.calls()?;
    let container = calls
        .lines()
        .rfind(|call| call.contains(" run "))
        .ok_or("no container")?;
    for part in [
        "--network=none",
        "--pull=never",
        &format!("{data}:/data sha256:node "),
    ] {
        assert!(container.contains(part), "{container}");
    }
    Ok(())
}
