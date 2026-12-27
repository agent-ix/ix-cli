// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! IT-003-SC-08: only an exact confirmation or the bypass deletes the cluster.

use std::fs;
use std::process::Command;

use ix_trace_rs::trace;

use super::terminal::Terminal;
use super::{Lab, Test, host_turn, run, text};

const DOWN: [&str; 3] = ["local", "cluster", "down"];
const CONFIRM: &str = "This will destroy all cluster state and cannot be undone.";
const NAME: &str = "to confirm deletion:";

#[test]
#[ignore = "needs Docker, kind, kubectl and Helm; creates two disposable clusters"]
#[trace("FR-069-AC-2", "FR-069-AC-3", "FR-069-AC-5", "IT-003-SC-08")]
fn only_an_exact_confirmation_or_the_bypass_deletes_the_target() -> Test {
    let _turn = host_turn()?;
    let lab = Lab::without_target()?;
    let bound = lab.path("bound");
    fs::create_dir(&bound)?;
    fs::write(bound.join("marker"), "kept")?;
    let config = lab.path("target.yaml");
    fs::write(
        &config,
        format!(
            "kind: Cluster\napiVersion: kind.x-k8s.io/v1alpha4\nnodes:\n  - role: control-plane\n    \
             extraMounts: [{{hostPath: {}, containerPath: /bound}}]\n",
            bound.display()
        ),
    )?;
    lab.cluster(&lab.target, &["--config", config.to_str().ok_or("path")?])?;
    let node_name = format!("{}-control-plane", lab.target);
    let inside = run(Command::new("docker").args(["exec", &node_name, "cat", "/bound/marker"]))?;
    assert_eq!(inside, "kept");
    lab.use_context(&lab.sentinel)?;
    let node = Lab::node_id(&lab.target)?;
    let sentinel = (
        Lab::node_id(&lab.sentinel)?,
        lab.kubectl(&lab.sentinel, &["get", "namespaces", "-o", "name"])?,
    );

    let capital = format!("{}\r", lab.target.to_uppercase());
    let refusals: [(&[(&str, &str)], bool); 3] = [
        (&[(CONFIRM, "n")], true),
        (&[(CONFIRM, "y"), (NAME, "\u{1b}")], true),
        (&[(CONFIRM, "y"), (NAME, &capital)], false),
    ];
    for (answers, succeeds) in refusals {
        let mut terminal = Terminal::start(lab.command(&DOWN))?;
        for (question, keys) in answers {
            terminal.answer(question, keys)?;
        }
        let (status, shown) = terminal.finish()?;
        assert_eq!(status.success(), succeeds, "{status}: {shown}");
        assert_eq!(Lab::node_id(&lab.target)?, node, "{shown}");
    }

    // A provider that cannot answer is not an absent cluster.
    let unavailable = lab
        .command(&DOWN)
        .arg("--yes")
        .env("DOCKER_HOST", "tcp://127.0.0.1:9")
        .output()?;
    assert!(!unavailable.status.success(), "{}", text(&unavailable));
    assert_eq!(Lab::node_id(&lab.target)?, node);

    let clusters = || run(Command::new("kind").args(["get", "clusters"]));
    let before = clusters()?;
    let deleted = lab.ix(&["local", "cluster", "down", "--yes"])?;
    assert!(
        deleted.contains(&format!("Cluster {} deleted.", lab.target)),
        "{deleted}"
    );
    let after = clusters()?;
    let lost: Vec<_> = before
        .lines()
        .filter(|name| name.starts_with("ix-it-") && !after.lines().any(|left| left == *name))
        .collect();
    assert_eq!(lost, [lab.target.as_str()]);

    let repeated = lab.command(&DOWN).arg("--yes").output()?;
    assert!(repeated.status.success(), "{}", text(&repeated));
    assert!(
        text(&repeated).contains("does not exist. Nothing to delete."),
        "{}",
        text(&repeated)
    );
    assert_eq!(fs::read_to_string(bound.join("marker"))?, "kept");
    assert_eq!(
        (
            Lab::node_id(&lab.sentinel)?,
            lab.kubectl(&lab.sentinel, &["get", "namespaces", "-o", "name"])?
        ),
        sentinel
    );
    Ok(())
}
