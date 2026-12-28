// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! A real service in a throwaway cluster, on a machine whose only cluster program is Docker.
//!
//! Set `IX_REDIS_CHART` to the unchanged `helm/redis` directory of the platform's data
//! services. The test packages it as the profile of a module. The programs under test get
//! a `PATH` that holds only `docker`, and an empty home, so `ix` has to supply the others.
//! The test starts no other installed program. It can run in a container that has the
//! Docker client, the Docker socket, the host network and `TMPDIR` at the same path as
//! on the host, because kind mounts directories of the host.

#![forbid(unsafe_code)]
#![cfg(target_os = "linux")]

#[path = "support/approval.rs"]
#[allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "failed fixture IO fails the test"
)]
mod approval;
#[path = "support/no_charts.rs"]
mod no_charts;
#[path = "support/package.rs"]
mod package;
#[path = "support/stack.rs"]
#[allow(dead_code, reason = "only the manifest of one server is used")]
mod stack;

use std::env;
use std::error::Error;
use std::fs;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::Duration;

use ix_marketplace::CatalogSources;
use ix_programs::find_program;
use ix_trace_rs::trace;
use tempfile::TempDir;

type Test<T = ()> = Result<T, Box<dyn Error>>;

const MODULE: &str = "agent-ix/data";

/// Uses the service with the programs of its own `PATH`.
const CHECK: &str = r#"set -eu
echo "$IX_KIND_CLUSTER_NAME" > name
for program in docker kind kubectl helm; do command -v "$program"; done > programs
kind get clusters > clusters
helm --kube-context "$IX_KUBE_CONTEXT" list -A -q > releases
redis() { kubectl --context "$IX_KUBE_CONTEXT" -n platform exec deployment/redis -- redis-cli "$@"; }
kubectl --context "$IX_KUBE_CONTEXT" -n platform rollout status deployment/redis --timeout=600s
redis set turbine ready
redis get turbine > value"#;

fn text(output: &Output) -> String {
    format!(
        "{}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The home, configuration and only installed program of one operator.
struct Machine {
    root: TempDir,
}

impl Machine {
    fn create() -> Test<Self> {
        let machine = Self {
            root: TempDir::new()?,
        };
        for directory in ["bin", "home", "work"] {
            fs::create_dir(machine.path(directory))?;
        }
        let path = env::var_os("PATH").ok_or("PATH is not set")?;
        let docker = find_program("docker", &path).ok_or("docker is not installed")?;
        symlink(docker, machine.path("bin/docker"))?;
        // ix refuses a configuration that others can write.
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(machine.path("state/config.d"))?;
        let settings = machine.path("state/config.d/local.yaml");
        fs::write(&settings, "cluster:\n  defaultTags: []\n")?;
        fs::set_permissions(settings, fs::Permissions::from_mode(0o600))?;
        no_charts::store(&machine.path("state/cache"))?;
        Ok(machine)
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    fn ix(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ix"));
        command
            .env_clear()
            .arg("--config-root")
            .arg(self.path("state"))
            .arg("--no-project-config")
            .args(args)
            .current_dir(self.path("work"))
            .stdin(Stdio::null())
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("TMPDIR", env::temp_dir())
            .env("IX_OFFICIAL_CATALOG", "off")
            // The value has the form of a token and opens nothing.
            .env("IX_GHCR_TOKEN", "synthetic")
            .env("NO_COLOR", "1")
            // A busy host pulls and starts the infrastructure images slowly.
            .env("IX_CERT_MANAGER_TIMEOUT_SECONDS", "900")
            .env("IX_INGRESS_NGINX_TIMEOUT_SECONDS", "900")
            .env("IX_CERT_WAIT_TIMEOUT_SECONDS", "600");
        command
    }

    /// Install a module whose profile `redis` is the given chart.
    fn install(&self, chart: &Path) -> Test {
        let compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut archive = tar::Builder::new(compressed);
        archive.append_dir_all("redis", chart)?;
        let archive = archive.into_inner()?.finish()?;
        let manifest = format!(
            "{}[[profiles]]\nname = \"redis\"\nmembers = [{{ module = \"{MODULE}\", kind = \"server\", name = \"redis\" }}]\n",
            stack::manifest(MODULE, "1.0.0", &["redis"])
        );
        let catalog = self.path("catalog");
        fs::create_dir(&catalog)?;
        package::publish_files(
            &catalog,
            &manifest,
            &[
                ("bin/demo", b"#!/bin/sh\n", 0o500),
                ("charts/redis.tgz", &archive, 0o400),
                (
                    "ix-deploy.toml",
                    stack::definition(&["redis"]).as_bytes(),
                    0o400,
                ),
            ],
            &[],
        )?;
        CatalogSources::new(self.path("state/marketplace")).add(package::source(&catalog)?)?;
        let installed = approval::answer(self.ix(&["install", MODULE]), "y");
        if !installed.status.success() {
            return Err(text(&installed).into());
        }
        Ok(())
    }

    /// One file that the command wrote.
    fn wrote(&self, name: &str) -> Test<String> {
        Ok(fs::read_to_string(self.path("work").join(name))?)
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        // Docker on a busy host can fail to stop a node that it stops a moment later.
        for _ in 0..5 {
            let cleaned = self.ix(&["local", "ephemeral", "cleanup"]).status();
            if cleaned.is_ok_and(|status| status.success()) {
                return;
            }
            thread::sleep(Duration::from_secs(15));
        }
        eprintln!("delete the throwaway test cluster by hand");
    }
}

#[test]
#[ignore = "needs Docker, network access and IX_REDIS_CHART; creates one throwaway cluster"]
#[trace("FR-216-AC-7", "FR-185-AC-1")]
fn a_service_runs_where_docker_is_the_only_cluster_program() -> Test {
    let chart = env::var_os("IX_REDIS_CHART").ok_or("set IX_REDIS_CHART to the chart directory")?;
    let machine = Machine::create()?;
    machine.install(Path::new(&chart))?;

    let output = machine
        .ix(&["local", "ephemeral", "run", "--skip-auth"])
        .args([
            "--logs-dir",
            "logs",
            "--profile",
            &format!("{MODULE}:redis"),
        ])
        .args(["--", "/bin/sh", "-c", CHECK])
        .output()?;
    eprintln!("{}", text(&output));
    if !output.status.success() {
        let pods = machine.wrote("logs/pods.txt").unwrap_or_default();
        return Err(format!("the run ended with {}\n{pods}", output.status).into());
    }

    let programs = machine.wrote("programs")?;
    eprintln!("programs of the command:\n{programs}");
    let programs: Vec<_> = programs.lines().map(Path::new).collect();
    let (docker, supplied) = programs.split_first().ok_or("no program was found")?;
    assert_eq!(*docker, machine.path("bin/docker"));
    let tools = machine.path("home/.cache/ix/tools");
    assert_eq!(supplied.len(), 3);
    assert!(supplied.iter().all(|path| path.starts_with(&tools)));

    assert_eq!(machine.wrote("releases")?, "redis\n");
    assert_eq!(machine.wrote("value")?, "ready\n");
    let name = machine.wrote("name")?;
    let name = name.trim();
    assert!(name.starts_with("ix-e2e-"), "{name}");
    assert!(machine.wrote("clusters")?.lines().any(|line| line == name));
    let nodes = Command::new(machine.path("bin/docker"))
        .args(["ps", "--all", "--quiet", "--filter"])
        .arg(format!("label=io.x-k8s.kind.cluster={name}"))
        .output()?;
    assert!(
        nodes.status.success() && nodes.stdout.is_empty(),
        "{nodes:?}"
    );
    for place in ["home/.ix/clusters", "home/.cache/ix/ephemeral"] {
        assert!(!machine.path(place).join(name).exists(), "{place}");
    }
    Ok(())
}
