// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Proven removal of one recorded cluster and its host data (FR-185).

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use ix_cluster::{
    Cancellation, Cluster, DownReport, Environment, Error, Executor, Program, PromptReply,
    SystemExecutor, Target,
};
use ix_trace_rs::implements;

use super::record::Claim;
use super::session::Remaining;

const LIMIT: Duration = Duration::from_secs(120);

/// Host directories that a removal uses.
pub(super) struct Places<'a> {
    /// Locks of cluster changes.
    pub(super) locks: &'a Path,
    /// Host data of the cluster.
    pub(super) data: &'a Path,
}

/// Remove the recorded cluster, its host data and then its record.
///
/// Nothing of the caller's Docker environment selects the daemon. Interrupts do not
/// stop the removal.
#[implements("FR-185-AC-3", "FR-185-AC-6", "FR-185-AC-7")]
pub(super) fn remove(claim: &mut Claim, places: &Places<'_>) -> Result<(), Remaining> {
    let unproven = |error: Error| Remaining::Cluster(error.to_string());
    let executor = SystemExecutor::new(Cancellation::default());
    let kubeconfig = claim.kubeconfig();
    let endpoint = OsString::from(&claim.record.endpoint);
    let target = Target::try_new(Some(OsStr::new(&claim.record.name))).map_err(unproven)?;
    let cluster = Cluster::connect(
        &executor,
        target,
        Environment {
            docker_context: None,
            docker_host: Some(&endpoint),
            kubeconfig: Some(kubeconfig.as_os_str()),
            lock_root: places.locks,
        },
    )
    .map_err(unproven)?;
    if cluster.daemon_id() != claim.record.daemon {
        return Err(Remaining::OtherDaemon);
    }
    if let Some(image) = node_image(&cluster) {
        // Without a stored image only a later cleanup of foreign files is lost.
        let _ = claim.keep_node_image(image);
    }
    match cluster
        .down(true, |_| Ok(PromptReply::Cancelled))
        .map_err(unproven)?
    {
        DownReport::Deleted | DownReport::Absent => {}
        DownReport::Cancelled => {
            return Err(Remaining::Cluster("the deletion was not approved".into()));
        }
    }
    if !remove_tree(places.data) {
        if let Some(image) = &claim.record.node_image {
            empty_in_container(&cluster, image, places.data);
        }
        if !remove_tree(places.data) {
            return Err(Remaining::HostData(places.data.to_owned()));
        }
    }
    claim.release().map_err(|_| Remaining::Record)
}

/// Image of the control plane node, while the cluster still exists.
fn node_image(cluster: &Cluster<'_, impl Executor>) -> Option<String> {
    let mut args: Vec<OsString> = [
        "inspect",
        "--type=container",
        "--format",
        "{{.Image}}",
        "--",
    ]
    .map(OsString::from)
    .to_vec();
    args.push(format!("{}-control-plane", cluster.target().name()).into());
    let result = cluster.command(Program::Docker, &args, LIMIT).ok()?;
    let image = String::from_utf8(result.stdout.clone()).ok()?;
    let image = image.trim();
    (result.code == Some(0) && !image.is_empty()).then(|| image.to_owned())
}

/// Whether nothing exists at `path` after an attempt to remove it.
fn remove_tree(path: &Path) -> bool {
    let _ = fs::remove_dir_all(path);
    matches!(fs::symlink_metadata(path), Err(error) if error.kind() == ErrorKind::NotFound)
}

/// Remove the files that a container wrote as another user, which only a container can.
///
/// The caller checks the result, so a failure needs no report here.
fn empty_in_container(cluster: &Cluster<'_, impl Executor>, image: &str, data: &Path) {
    let mut volume = data.as_os_str().to_owned();
    volume.push(":/data");
    let mut args: Vec<OsString> = [
        "run",
        "--rm",
        "--network=none",
        "--pull=never",
        "--entrypoint=find",
        "--volume",
    ]
    .map(OsString::from)
    .to_vec();
    args.push(volume);
    args.push(image.into());
    args.extend(["/data", "-mindepth", "1", "-delete"].map(OsString::from));
    let _ = cluster.command(Program::Docker, &args, LIMIT);
}
