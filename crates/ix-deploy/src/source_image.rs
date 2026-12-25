// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Build source images and load their exact bytes into bound nodes (FR-106 and FR-110).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aws_lc_rs::digest::{Context as Digest, SHA256};
use ix_cluster::{Cluster, DeploymentContext, ErrorCode, Executor, Program};
use ix_marketplace::ArtifactDigest;
use ix_trace_rs::implements;
use serde::Deserialize;

use crate::error::{conflict, unavailable};
use crate::plan::{LocalBuild, add_part};
use crate::{
    DeployError, DeployErrorCode, DesiredRelease, LocalImageRuntime, NodeImage, NodeLoadReport,
    reconcile_local_image,
};

const BUILD_LIMIT: Duration = Duration::from_hours(1);
const TRANSFER_LIMIT: Duration = Duration::from_mins(15);
const READ_LIMIT: Duration = Duration::from_secs(60);

/// Image identities by normalized reference.
type Images = BTreeMap<String, String>;

/// Loaded images of one release with the evidence of each node.
pub(crate) struct Loaded {
    pub(crate) identity: ArtifactDigest,
    pub(crate) nodes: Vec<NodeLoadReport>,
}

/// Build the captured source and reconcile its images on every bound node.
#[implements("FR-106-AC-3", "FR-110-AC-4", "FR-110-AC-5")]
pub(crate) fn build_and_load<E: Executor>(
    cluster: &Cluster<'_, E>,
    bound: &DeploymentContext,
    release: &DesiredRelease,
) -> Result<Loaded, DeployError> {
    let build = release.local_build.as_ref().ok_or_else(|| {
        unavailable("The load recipe of a source names no comparable image identity.")
    })?;
    if fs::read(build.checkout.join("Makefile")).ok().as_deref() != Some(&*build.makefile) {
        return Err(conflict("The source Makefile changed after its capture."));
    }
    let nodes = cluster
        .deployment_nodes(bound)
        .map_err(|error| provider(&error))?;
    make(cluster, build)?;
    let references = build
        .images
        .references
        .iter()
        .map(|reference| normalized(reference))
        .collect::<BTreeSet<_>>();
    let mut runtime = Nodes {
        cluster,
        bound,
        archive: release.staging.path().join("images.tar"),
        images: daemon_images(cluster, &references)?,
    };
    let expected = identity(&runtime.images)?;
    let loaded = nodes.iter().all(
        |node| matches!(runtime.observe(node), Ok(NodeImage::Present(actual)) if actual == expected),
    );
    if !loaded {
        // An image store can name an image by its manifest. The archive always holds the
        // configuration digest that the node runtime reports.
        save(cluster, &references, &runtime.archive)?;
        runtime.images = archived_images(&runtime.archive, &references)?;
    }
    let identity = identity(&runtime.images)?;
    let reports = reconcile_local_image(&mut runtime, &nodes, &identity);
    let _ = fs::remove_file(&runtime.archive);
    Ok(Loaded {
        identity,
        nodes: reports?,
    })
}

fn provider(error: &ix_cluster::Error) -> DeployError {
    match error.code() {
        ErrorCode::Interrupted => DeployError::new(
            DeployErrorCode::Interrupted,
            "The source image operation was interrupted.",
        ),
        _ => DeployError::new(DeployErrorCode::Indeterminate, error.to_string()),
    }
}

fn args<const N: usize>(parts: [&str; N]) -> Vec<OsString> {
    parts.into_iter().map(OsString::from).collect()
}

fn run<E: Executor>(
    cluster: &Cluster<'_, E>,
    program: Program,
    args: &[OsString],
    limit: Duration,
    message: &'static str,
) -> Result<Vec<u8>, DeployError> {
    let output = cluster
        .command(program, args, limit)
        .map_err(|error| provider(&error))?;
    if output.code == Some(0) {
        Ok(output.stdout)
    } else {
        Err(DeployError::new(DeployErrorCode::Provider, message))
    }
}

fn make<E: Executor>(cluster: &Cluster<'_, E>, build: &LocalBuild) -> Result<(), DeployError> {
    let mut command = args(["-C"]);
    command.push(build.checkout.as_os_str().to_owned());
    // Make reads another default file name before the captured one.
    command.extend(args(["-f", "Makefile", "build"]));
    // The command line fixes each image name that the load uses.
    command.extend(
        build
            .images
            .variables
            .iter()
            .map(|(name, value)| OsString::from(format!("{name}={value}"))),
    );
    run(
        cluster,
        Program::Make,
        &command,
        BUILD_LIMIT,
        "The source build failed. Run make build in the checkout to read its output.",
    )
    .map(drop)
}

/// Reference in the full form that a node runtime reports.
fn normalized(reference: &str) -> String {
    let (host, rest) = reference.split_once('/').unwrap_or(("", reference));
    let mut full = if host.contains(['.', ':']) || host == "localhost" {
        reference.to_owned()
    } else if host.is_empty() {
        format!("docker.io/library/{rest}")
    } else {
        format!("docker.io/{reference}")
    };
    if !full.contains('@')
        && !full
            .rsplit_once('/')
            .is_some_and(|(_, name)| name.contains(':'))
    {
        full.push_str(":latest");
    }
    full
}

fn unverified() -> DeployError {
    DeployError::new(
        DeployErrorCode::Indeterminate,
        "The identity of a built image could not be verified.",
    )
}

fn daemon_images<E: Executor>(
    cluster: &Cluster<'_, E>,
    references: &BTreeSet<String>,
) -> Result<Images, DeployError> {
    references
        .iter()
        .map(|reference| {
            let mut command = args(["image", "inspect", "--format", "{{.Id}}", "--"]);
            command.push(reference.into());
            let output = run(
                cluster,
                Program::Docker,
                &command,
                READ_LIMIT,
                "The source build did not produce the image that its load recipe names.",
            )?;
            let id = String::from_utf8(output).map_err(|_| unverified())?;
            Ok((reference.clone(), id.trim().to_owned()))
        })
        .collect()
}

/// One identity for all images of a release.
fn identity(images: &Images) -> Result<ArtifactDigest, DeployError> {
    let mut digest = Digest::new(&SHA256);
    for (reference, id) in images {
        ArtifactDigest::try_new(id).map_err(|_| unverified())?;
        add_part(&mut digest, reference.as_bytes());
        add_part(&mut digest, id.as_bytes());
    }
    let mut value = "sha256:".to_owned();
    for byte in digest.finish().as_ref() {
        let _ = write!(value, "{byte:02x}");
    }
    ArtifactDigest::try_new(&value).map_err(|_| unverified())
}

fn save<E: Executor>(
    cluster: &Cluster<'_, E>,
    references: &BTreeSet<String>,
    archive: &Path,
) -> Result<(), DeployError> {
    let mut command = args(["image", "save", "--output"]);
    command.push(archive.as_os_str().to_owned());
    command.extend(references.iter().map(OsString::from));
    run(
        cluster,
        Program::Docker,
        &command,
        TRANSFER_LIMIT,
        "The built images could not be saved for the bound nodes.",
    )
    .map(drop)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ArchivedImage {
    config: String,
    repo_tags: Option<Vec<String>>,
}

/// Configuration digest of each reference in a saved image archive.
fn archived_images(archive: &Path, references: &BTreeSet<String>) -> Result<Images, DeployError> {
    let failure = |_| unverified();
    let mut archive = tar::Archive::new(fs::File::open(archive).map_err(failure)?);
    let mut found = Images::new();
    for entry in archive.entries_with_seek().map_err(failure)? {
        let entry = entry.map_err(failure)?;
        if entry.path().map_err(failure)?.as_ref() != Path::new("manifest.json") {
            continue;
        }
        let images: Vec<ArchivedImage> =
            serde_json::from_reader(entry).map_err(|_| unverified())?;
        for image in images {
            let digest = image
                .config
                .rsplit('/')
                .next()
                .map(|name| name.trim_end_matches(".json"))
                .unwrap_or_default();
            for tag in image.repo_tags.into_iter().flatten() {
                found.insert(normalized(&tag), format!("sha256:{digest}"));
            }
        }
        break;
    }
    found.retain(|reference, _| references.contains(reference));
    if found.len() == references.len() {
        Ok(found)
    } else {
        Err(unverified())
    }
}

#[derive(Deserialize)]
struct NodeImages {
    images: Vec<NodeImageRow>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NodeImageRow {
    id: String,
    #[serde(default)]
    repo_tags: Vec<String>,
}

struct Nodes<'a, 'c, E: Executor> {
    cluster: &'a Cluster<'c, E>,
    bound: &'a DeploymentContext,
    archive: PathBuf,
    images: Images,
}

impl<E: Executor> LocalImageRuntime for Nodes<'_, '_, E> {
    fn nodes(&mut self) -> Result<BTreeSet<String>, DeployError> {
        self.cluster
            .deployment_nodes(self.bound)
            .map_err(|error| provider(&error))
    }

    fn observe(&mut self, node: &str) -> Result<NodeImage, DeployError> {
        let output = run(
            self.cluster,
            Program::Docker,
            &args(["exec", node, "crictl", "images", "--output", "json"]),
            READ_LIMIT,
            "The image runtime of a bound node could not be read.",
        )?;
        let listed: NodeImages = serde_json::from_slice(&output).map_err(|_| unverified())?;
        let found = self
            .images
            .keys()
            .filter_map(|reference| {
                let row = listed
                    .images
                    .iter()
                    .find(|row| row.repo_tags.contains(reference))?;
                Some((reference.clone(), row.id.clone()))
            })
            .collect::<Images>();
        if found.len() == self.images.len() {
            identity(&found).map(NodeImage::Present)
        } else {
            Ok(NodeImage::Absent)
        }
    }

    fn import(&mut self, node: &str, _image: &ArtifactDigest) -> Result<(), DeployError> {
        let mut command = args(["load", "image-archive"]);
        command.push(self.archive.as_os_str().to_owned());
        command.extend(args([
            "--name",
            self.cluster.target().name(),
            "--nodes",
            node,
        ]));
        run(
            self.cluster,
            Program::Kind,
            &command,
            TRANSFER_LIMIT,
            "kind could not load the built images into a bound node.",
        )
        .map(drop)
    }
}
