// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! The executable signals readiness before it touches its companion file.
//! The operator removes the receipt while the child is waiting for one byte.

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixListener;
use std::process::Child;
use std::time::{Duration, Instant};

use nix::poll::{PollFd, PollFlags, poll};

use super::{
    Command, Distribution, Error, ReceiptId, Stdio, Test, Value, approval, fs, success, trace,
};

const FIXTURE: &str = r#"
fn main() -> std::io::Result<()> {
    use std::{env, fs, io::{Read, Write}, os::unix::net::UnixStream, time::Duration};
    let socket = env::args_os().nth(1).expect("socket path");
    let mut gate = UnixStream::connect(socket)?;
    gate.set_read_timeout(Some(Duration::from_secs(30)))?;
    gate.write_all(b"+")?;
    let mut byte = [0];
    gate.read_exact(&mut byte)?;
    assert_eq!(byte, *b"!");
    let executable = fs::canonicalize(env::current_exe()?)?;
    let data = fs::read(executable.with_file_name("message"))?;
    std::io::stdout().write_all(&data)
}
"#;

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        // The actor also times out if the host stops forwarding cancellation.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Running {
    fn complete(&mut self) -> Test {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.0.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                return Err("admitted command did not exit".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut reply = String::new();
        self.0
            .stdout
            .take()
            .ok_or("actor stdout")?
            .read_to_string(&mut reply)?;
        assert!(self.0.wait()?.success());
        assert_eq!(reply, "pinned payload");
        Ok(())
    }
}

fn link(site: &Distribution) -> Result<ReceiptId, Box<dyn Error>> {
    let tree = site.root.path().join("fixture");
    fs::create_dir_all(tree.join("bin"))?;
    let source = site.root.path().join("reader.rs");
    fs::write(&source, FIXTURE)?;
    success(
        Command::new("rustc")
            .arg(&source)
            .args(["-C", "strip=symbols", "-o"])
            .arg(tree.join("bin/read"))
            .output()?,
    );
    fs::write(tree.join("bin/message"), "pinned payload")?;
    fs::write(
        tree.join("ix-module.toml"),
        r#"
manifest_version = 1
id = "agent-ix/reader"
version = "1.0.0"
[compatibility]
host = "*"
[[commands]]
root = "reader"
routes = [{path = [], help = "Read after removal", executable = {entrypoint = "bin/read", mode = "passthrough"}}]
"#,
    )?;
    let link = ["link", tree.to_str().ok_or("link path")?];
    let refused = site
        .command(&link)
        .env("IX_APPROVED_RELEASE", "agent-ix/reader@1.0.0")
        .stdin(Stdio::null())
        .output()?;
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("approval"),
        "{refused:?}"
    );
    success(approval::answer(site.command(&link), "y"));
    fs::remove_dir_all(tree)?;
    let rows: Vec<Value> = serde_json::from_str(&site.run(&["modules", "--json"])?)?;
    let [row] = rows.as_slice() else {
        return Err("expected only the linked tool".into());
    };
    assert_eq!(
        row.pointer("/artifact/module").and_then(Value::as_str),
        Some("agent-ix/reader")
    );
    Ok(serde_json::from_value(
        row.get("receipt").ok_or("missing receipt")?.clone(),
    )?)
}

#[test]
#[trace("FR-064-AC-2", "FR-131-AC-1", "FR-131-AC-3", "FR-187-AC-2")]
fn removal_ends_new_dispatch_but_the_started_reader_keeps_its_files() -> Test {
    let site = Distribution::new(None)?;
    let receipt = link(&site)?;
    let socket = tempfile::tempdir_in("/tmp")?;
    let address = socket.path().join("ready");
    let listener = UnixListener::bind(&address)?;
    let mut child = Running(
        site.command(&["reader"])
            .arg(&address)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let mut pending = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
    assert_eq!(poll(&mut pending, 10_000u16)?, 1, "reader did not start");
    let (mut gate, _) = listener.accept()?;
    gate.set_read_timeout(Some(Duration::from_secs(5)))?;
    gate.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut ready = [0];
    gate.read_exact(&mut ready)?;
    assert_eq!(ready, *b"+");
    success(approval::answer(
        site.command(&["uninstall", &receipt.to_string()]),
        "y",
    ));
    let other = site
        .command(&["reader"])
        .arg(&address)
        .stdin(Stdio::null())
        .output()?;
    assert!(!other.status.success(), "{other:?}");
    listener.set_nonblocking(true)?;
    assert_eq!(
        listener
            .accept()
            .err()
            .ok_or("unexpected second child")?
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(child.0.try_wait()?.is_none());
    gate.write_all(b"!")?;
    child.complete()
}

#[test]
#[cfg(not(feature = "catalog-writer"))]
#[trace("FR-060-AC-7")]
fn pinned_host_refuses_catalog_setup_before_creating_state() -> Test {
    let site = Distribution::new(None)?;
    let state = site.root.path().join("state");
    let refused = site
        .command(&[
            "--diagnostics-format=json",
            "install",
            "agent-ix/starter",
            "--offline",
        ])
        .env(
            "IX_APPROVED_RELEASE",
            "agent-ix/starter@0.0.138+local.g603f0d612",
        )
        .stdin(Stdio::null())
        .output()?;
    let denial: Value = serde_json::from_slice(&refused.stderr)?;
    assert_eq!(
        denial.get("kind").and_then(Value::as_str),
        Some("rollback_incompatible")
    );
    assert_eq!(
        refused.status.code(),
        Some(i32::from(ix_cli_kit::Outcome::Refused.code()))
    );
    assert!(!state.try_exists()?);
    Ok(())
}
