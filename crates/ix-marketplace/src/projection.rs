// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Projection of the canonical module manifest onto catalog release metadata.

use ix_module::manifest::{self, ModuleManifest};
use ix_trace_rs::implements;

use crate::index::index_invalid;
use crate::release::canonicalize_contributions;
use crate::{
    CatalogError, ContributionDeclaration, ContributionKey, ContributionKind, ContributionName,
    ContributionRef, ModuleId, ModuleName, PublisherId,
};

impl TryFrom<&manifest::ModuleId> for ModuleId {
    type Error = CatalogError;

    fn try_from(id: &manifest::ModuleId) -> Result<Self, Self::Error> {
        Ok(Self {
            publisher: PublisherId::try_new(id.publisher())?,
            name: ModuleName::try_new(id.name())?,
        })
    }
}

/// Returns the contributions of a manifest in the catalog's canonical order.
///
/// Compare this value with the declarations in a resolution lock, or publish it
/// in a catalog release. It confers no admission.
///
/// # Errors
/// Returns `catalog_index_invalid` when the manifest declares no contribution or
/// when a release cannot represent a declaration.
#[implements("FR-117-AC-1", "FR-136-AC-4")]
pub fn manifest_contributions(
    manifest: &ModuleManifest,
) -> Result<Vec<ContributionDeclaration>, CatalogError> {
    let leaves = manifest
        .commands
        .iter()
        .map(|command| (ContributionKind::Command, &command.root))
        .chain(
            manifest
                .servers
                .iter()
                .map(|server| (ContributionKind::Server, &server.name)),
        )
        .chain(
            manifest
                .elements
                .iter()
                .map(|element| (ContributionKind::Element, &element.name)),
        )
        .map(|(kind, name)| (kind, name, &[][..]));
    let selections = manifest
        .profiles
        .iter()
        .map(|profile| (ContributionKind::Profile, &profile.name, &*profile.members))
        .chain(
            manifest
                .bundles
                .iter()
                .map(|bundle| (ContributionKind::Bundle, &bundle.name, &*bundle.members)),
        );
    let mut contributions = leaves
        .chain(selections)
        .map(|(kind, name, members)| {
            Ok(ContributionDeclaration {
                key: key(kind, name)?,
                members: members.iter().map(member).collect::<Result<_, _>>()?,
            })
        })
        .collect::<Result<Vec<_>, CatalogError>>()?;
    if !canonicalize_contributions(&mut contributions) {
        return Err(index_invalid(
            "a module release requires distinct contributions with valid members",
        ));
    }
    Ok(contributions)
}

fn key(kind: ContributionKind, name: &str) -> Result<ContributionKey, CatalogError> {
    Ok(ContributionKey {
        kind,
        name: ContributionName::try_new(name)?,
    })
}

fn member(member: &manifest::ContributionRef) -> Result<ContributionRef, CatalogError> {
    let kind = match member.kind {
        manifest::ContributionKind::Command => ContributionKind::Command,
        manifest::ContributionKind::Server => ContributionKind::Server,
        manifest::ContributionKind::Element => ContributionKind::Element,
        manifest::ContributionKind::Profile => ContributionKind::Profile,
    };
    Ok(ContributionRef {
        module: (&member.module).try_into()?,
        key: key(kind, &member.name)?,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use ix_trace_rs::trace;
    use serde_json::json;

    use super::*;
    use crate::CatalogErrorCode;

    const HEADER: &str = "manifest_version = 1\nid = \"acme/tools\"\nversion = \"1.0.0\"\n\
                          [compatibility]\nhost = \"*\"\n";

    fn manifest(body: &str) -> ModuleManifest {
        ModuleManifest::parse(&format!("{HEADER}{body}")).unwrap()
    }

    #[trace("FR-117-AC-1", "FR-136-AC-4")]
    #[test]
    fn every_contribution_kind_projects_with_its_members_in_canonical_order() {
        let source = r#"
            [[bundles]]
            name = "all"
            members = [
              { module = "acme/tools", kind = "profile", name = "dev" },
              { module = "acme/tools", kind = "command", name = "zed" },
            ]
            [[profiles]]
            name = "dev"
            members = [
              { module = "other/extra", kind = "server", name = "api" },
              { module = "acme/tools", kind = "element", name = "starter" },
            ]
            [[elements]]
            name = "starter"
            repository = "https://example.com/acme/starter.git"
            revision = "0123456789abcdef0123456789abcdef01234567"
            [[servers]]
            name = "api"
            start = { entrypoint = "bin/api", mode = "passthrough" }
            [[commands]]
            root = "zed"
            routes = [{ path = [], help = "Zed", executable = { entrypoint = "bin/zed", mode = "structured" } }]
            [[commands]]
            root = "abc"
            routes = [{ path = [], help = "Abc", executable = { entrypoint = "bin/zed", mode = "structured" } }]
        "#;
        let own = json!({"publisher": "acme", "name": "tools"});
        let member = |module: &serde_json::Value, kind: &str, name: &str| json!({"module": module, "key": {"kind": kind, "name": name}});
        assert_eq!(
            serde_json::to_value(manifest_contributions(&manifest(source)).unwrap()).unwrap(),
            json!([
                {"key": {"kind": "command", "name": "abc"}, "members": []},
                {"key": {"kind": "command", "name": "zed"}, "members": []},
                {"key": {"kind": "server", "name": "api"}, "members": []},
                {"key": {"kind": "element", "name": "starter"}, "members": []},
                {"key": {"kind": "profile", "name": "dev"}, "members": [
                    member(&own, "element", "starter"),
                    member(&json!({"publisher": "other", "name": "extra"}), "server", "api"),
                ]},
                {"key": {"kind": "bundle", "name": "all"}, "members": [
                    member(&own, "command", "zed"),
                    member(&own, "profile", "dev"),
                ]},
            ])
        );
    }

    #[trace("FR-136-AC-4")]
    #[test]
    fn a_manifest_without_a_representable_contribution_is_refused() {
        let long = format!(
            "[[servers]]\nname = \"{}\"\nstart = {{ entrypoint = \"bin/a\", mode = \"passthrough\" }}\n",
            "a".repeat(65)
        );
        for body in ["[[config]]\nname = \"port\"\nkind = \"integer\"\n", &long] {
            let error = manifest_contributions(&manifest(body)).unwrap_err();
            assert_eq!(error.code(), CatalogErrorCode::IndexInvalid, "{body}");
        }
    }
}
