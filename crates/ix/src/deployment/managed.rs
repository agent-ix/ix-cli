// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Linux machine policy for local up. No user or project path participates.
use super::{
    BTreeMap, ContributionKey, ContributionKind, DeployError, ModuleServers, Namespace, Selected,
    invalid,
};
use ix_marketplace::ArtifactDigest;
use ix_trace_rs::implements;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Policy {
    schema: u8,
    profiles: BTreeMap<String, Rule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rule {
    digest: ArtifactDigest,
    servers: BTreeMap<String, ix_deploy::ProfilePin>,
    namespace: String,
    pub(super) tag: String,
    pub(super) settings: BTreeMap<String, String>,
}

pub(super) fn denied() -> DeployError {
    invalid("The machine policy does not permit this local up request.")
}

#[cfg(not(target_os = "linux"))]
pub(super) fn system() -> Result<Option<Policy>, DeployError> {
    Ok(None)
}

#[cfg(target_os = "linux")]
pub(super) fn system() -> Result<Option<Policy>, DeployError> {
    load(std::path::Path::new("/etc/ix-managed"), 0)
}

/// Absence of the dedicated directory is the only unmanaged case. Both
/// objects must be administered by the expected owner. Read the opened
/// file under the pinned directory descriptor, once per invocation.
#[cfg(target_os = "linux")]
#[implements("FR-181-AC-12")]
pub(super) fn load(dir: &std::path::Path, uid: u32) -> Result<Option<Policy>, DeployError> {
    use rustix::fs::{Mode, OFlags, open, openat};
    use std::{fs::File, io::Read as _, os::unix::fs::MetadataExt as _};
    let safe = |file: &File| {
        file.metadata()
            .is_ok_and(|m| m.uid() == uid && m.mode() & 0o022 == 0)
    };
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let directory = match open(dir, flags | OFlags::DIRECTORY, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(_) => return Err(denied()),
    };
    if !safe(&directory) {
        return Err(denied());
    }
    let file = File::from(
        openat(&directory, "local-up.toml", flags, Mode::empty()).map_err(|_| denied())?,
    );
    if !safe(&file) || !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(denied());
    }
    let mut text = String::new();
    file.take(65537)
        .read_to_string(&mut text)
        .map_err(|_| denied())?;
    if text.len() > 65536 {
        return Err(denied());
    }
    let policy: Policy = toml::from_str(&text).map_err(|_| denied())?;
    if policy.schema != 1
        || policy.profiles.iter().any(|(name, r)| {
            ContributionKey::qualified(ContributionKind::Profile, name).is_none()
                || Namespace::try_new(&r.namespace).is_err()
                || r.tag.is_empty()
                || r.tag == "latest"
                || r.tag.trim() != r.tag
                || r.settings
                    .get("global.imageRegistry")
                    .is_none_or(|v| v.trim().is_empty())
                || r.settings.keys().any(|key| {
                    key == "global.imageTag"
                        || key.starts_with("ix-service.image.")
                        || key.starts_with("global.hostMounts")
                })
        })
    {
        return Err(denied());
    }
    Ok(Some(policy))
}

impl Policy {
    #[implements("FR-181-AC-12", "FR-181-AC-13")]
    pub(super) fn enforce(
        mut self,
        selected: &mut Selected<'_>,
        project: bool,
    ) -> Result<(), DeployError> {
        let (_, key) = selected.module.as_ref().ok_or_else(denied)?;
        let rule = self.profiles.remove(&selected.title()).ok_or_else(denied)?;
        if key.kind != ContributionKind::Profile
            || selected.from_source
            || !selected.names.is_empty()
            || project
            || selected.latest
            || selected.expose
            || !selected.tags.include.is_empty()
            || !selected.tags.exclude.is_empty()
            || selected.image_tag.is_some_and(|tag| tag != rule.tag)
            || selected
                .namespace
                .as_ref()
                .is_some_and(|ns| ns.as_str() != rule.namespace)
        {
            return Err(denied());
        }
        selected.namespace = Some(Namespace::try_new(&rule.namespace).map_err(|_| denied())?);
        selected.rule = Some(rule);
        Ok(())
    }
}

impl Rule {
    #[implements("FR-181-AC-13")]
    pub(super) fn verify(
        &self,
        servers: &mut ModuleServers,
        computed: &BTreeMap<String, String>,
    ) -> Result<(), DeployError> {
        if servers.profile_digest() != Some(&self.digest)
            || self
                .settings
                .iter()
                .any(|(key, value)| computed.get(key).is_some_and(|current| current != value))
        {
            return Err(denied());
        }
        servers.require_pins(&self.servers)
    }
}
