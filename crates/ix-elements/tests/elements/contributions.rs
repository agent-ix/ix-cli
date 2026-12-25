// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use ix_elements::{
    ContributionError, ElementErrorCode, RepositorySteps, SelectedContribution, Template,
    TemplateAccess, TemplateStore, element_selector,
};
use ix_marketplace::lifecycle::{
    Admission, AdmissionContext, Admitted, ArtifactAccess, ArtifactLimits, ArtifactRequest,
    Authority, AuthorityRead, ContributionBinding, Installer, LifecycleCode, LifecycleError,
    LocalArtifacts, Publication, ReceiptAction, TrustId, Uninterrupted,
};
use ix_marketplace::{ArtifactIdentity, InstallScope, ResolutionLock};
use ix_module::manifest::{self, MANIFEST_FILE, ModuleId, ModuleManifest, admit_artifact};
use ix_trace_rs::trace;
use semver::Version;
use serde_json::json;

use super::repositories::{TEMPLATE, entries};
use super::{Fixture, NO_CALLS};

const REPOSITORY: &str = "vendor/templates";
const SELECTOR: &str = "fixture/kit:service";

/// Admits element-only artifacts with the public module contract.
struct ContractAdmission;

impl Admission for ContractAdmission {
    type Manifest = ModuleManifest;

    fn admit(
        &self,
        _context: AdmissionContext<'_>,
        identity: &ArtifactIdentity,
        sealed: &Path,
    ) -> Result<Admitted<Self::Manifest>, LifecycleError> {
        let module = &identity.module;
        let admitted = admit_artifact(&manifest::AdmissionContext {
            host_version: &Version::new(1, 0, 0),
            platform: "linux/x86_64",
            protocols: &[],
            artifact_root: sealed,
            verified_id: &ModuleId::try_new(module.publisher.as_str(), module.name.as_str())
                .unwrap(),
            reserved_roots: &BTreeSet::new(),
            reserved_routes: &BTreeMap::new(),
            root_owners: &BTreeMap::new(),
            storage_owners: &BTreeMap::new(),
            reserved_storage: &BTreeSet::new(),
        })
        .map_err(|_| {
            LifecycleError::new(LifecycleCode::AdmissionRejected, "Synthetic rejection.")
        })?;
        let manifest = admitted.manifest().clone();
        let contributions = manifest
            .elements
            .iter()
            .map(|element| {
                serde_json::from_value(
                    json!({"key": {"kind": "element", "name": element.name}, "members": []}),
                )
                .unwrap()
            })
            .collect();
        Ok(Admitted {
            manifest,
            contributions,
        })
    }
}

#[derive(Default)]
struct Trust {
    revoked: Cell<bool>,
}

impl Authority for Trust {
    fn read(&self) -> Result<Box<dyn AuthorityRead + '_>, LifecycleError> {
        Ok(Box::new(TrustRead(self.revoked.get())))
    }
}

struct TrustRead(bool);

impl AuthorityRead for TrustRead {
    fn authorization(&self, _request: ArtifactRequest<'_>) -> Result<TrustId, LifecycleError> {
        if self.0 {
            Err(LifecycleError::new(
                LifecycleCode::TrustDenied,
                "Synthetic trust was revoked.",
            ))
        } else {
            Ok(TrustId(1))
        }
    }

    fn broker(
        &self,
        _binding: &ContributionBinding,
        _grant: &str,
        _operation: &str,
    ) -> Result<(), LifecycleError> {
        Err(LifecycleError::new(
            LifecycleCode::CapabilityDenied,
            "Synthetic grants are absent.",
        ))
    }
}

/// One state root whose linked module declares the `service` element.
struct Modules {
    fixture: Fixture,
    trust: Trust,
    artifacts: LocalArtifacts<'static>,
    reservations: BTreeSet<ix_marketplace::ContributionName>,
}

impl Modules {
    fn new() -> Self {
        let fixture = Fixture::new();
        fs::create_dir(fixture.repositories.path("state")).unwrap();
        Self {
            fixture,
            trust: Trust::default(),
            artifacts: LocalArtifacts::new(&[]),
            reservations: BTreeSet::new(),
        }
    }

    fn scope(&self, project: Option<&str>) -> InstallScope {
        let state = self.fixture.repositories.path("state");
        match project {
            Some(name) => {
                let project = self.fixture.repositories.path(name);
                fs::create_dir_all(&project).unwrap();
                InstallScope::project(&state, &project).unwrap()
            }
            None => InstallScope::user(&state).unwrap(),
        }
    }

    fn installer(&self, scope: InstallScope) -> Installer<'_, ContractAdmission> {
        Installer::new(
            scope,
            &self.artifacts,
            &self.trust,
            Some(&ContractAdmission),
            &self.reservations,
            ArtifactLimits::default(),
        )
        .unwrap()
    }

    /// Links `fixture/kit` at one version with a template in `templates/service`.
    fn link(
        &self,
        installer: &Installer<'_, ContractAdmission>,
        scope: &InstallScope,
        version: &str,
        revision: &str,
        activate: bool,
    ) -> Publication {
        let directory = self.fixture.repositories.path("kit");
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join(MANIFEST_FILE),
            format!(
                r#"
                manifest_version = 1
                id = "fixture/kit"
                version = "{version}"
                [compatibility]
                host = "^1.0"
                [[elements]]
                name = "service"
                repository = "https://github.com/{REPOSITORY}"
                revision = "{revision}"
                directory = "templates/service"
                "#
            ),
        )
        .unwrap();
        let link = installer.capture_link(&directory, &Uninterrupted).unwrap();
        let module = json!({"publisher": "fixture", "name": "kit"});
        let document = json!({
            "schema_version": 1, "scope": scope, "platform": "linux/x86_64",
            "roots": [module],
            "artifacts": [{
                "artifact": {
                    "source": "fixture", "module": module, "version": version,
                    "platform": "linux/x86_64", "digest": link.digest(),
                },
                "dependencies": [],
                "contributions": [
                    {"key": {"kind": "element", "name": "service"}, "members": []}
                ],
            }],
        });
        let lock = ResolutionLock::decode(document.to_string().as_bytes(), scope).unwrap();
        let plan = installer.plan(lock, activate, Some(&link)).unwrap();
        let approval = plan.authorize(|_| true).unwrap();
        installer
            .install(
                &plan,
                &approval,
                Some(link),
                ArtifactAccess::Offline,
                &Uninterrupted,
            )
            .unwrap()
    }

    fn commit(&self) -> String {
        let files = TEMPLATE.map(|(path, content)| (format!("templates/service/{path}"), content));
        let files: Vec<_> = files
            .iter()
            .map(|(path, content)| (path.as_str(), *content))
            .collect();
        self.fixture.repositories.commit(REPOSITORY, &files)
    }

    fn template(&self, selected: &SelectedContribution, access: TemplateAccess) -> Template {
        let tools = self.fixture.tools();
        let store = TemplateStore::new(&self.fixture.cache(), &tools);
        Template::Repository {
            element_type: selected.element().name.clone(),
            checkout: store.checkout(selected.element(), access).unwrap(),
        }
    }

    fn scaffold(
        &self,
        installer: &Installer<'_, ContractAdmission>,
        selected: &SelectedContribution,
        template: &Template,
    ) -> Result<std::path::PathBuf, ContributionError> {
        let project = self.fixture.project("My App", RepositorySteps::None);
        selected.scaffold(installer, &project, template, &self.fixture.tools())
    }

    /// Requires a lifecycle denial with no stage and no renderer start.
    fn denied(&self, result: Result<std::path::PathBuf, ContributionError>, code: LifecycleCode) {
        let Err(ContributionError::Lifecycle(error)) = result else {
            panic!("expected {code:?}");
        };
        assert_eq!(error.code(), code);
        assert!(!self.fixture.output().exists());
        assert_eq!(self.fixture.repositories.calls("cookiecutter"), NO_CALLS);
    }
}

#[test]
#[trace("FR-146-AC-4", "FR-056-AC-1")]
fn an_active_element_scaffolds_its_declared_revision_from_cache() {
    let modules = Modules::new();
    let revision = modules.commit();
    let scope = modules.scope(None);
    let installer = modules.installer(scope.clone());
    modules.link(&installer, &scope, "1.0.0", &revision, true);
    // The declared revision stays selected when the default branch moves.
    modules
        .fixture
        .repositories
        .commit(REPOSITORY, &[("README.md", "moved")]);

    let selector = element_selector(SELECTOR).unwrap();
    let selected = SelectedContribution::select(&installer, &selector).unwrap();
    assert_eq!(selected.element().revision, revision);
    modules.template(&selected, TemplateAccess::Online);
    modules.fixture.repositories.disconnect();
    let template = modules.template(&selected, TemplateAccess::Offline);
    let path = modules.scaffold(&installer, &selected, &template).unwrap();
    assert_eq!(
        fs::read_to_string(path.join("README.md")).unwrap(),
        "# My App by fixture-org\n"
    );
    assert_eq!(entries(&modules.fixture.output()), ["my-app"]);
}

#[test]
#[trace("FR-146-AC-4", "FR-056-AC-1")]
fn changed_or_foreign_bindings_stage_nothing() {
    let modules = Modules::new();
    let revision = modules.commit();
    let scope = modules.scope(None);
    let installer = modules.installer(scope.clone());
    let selector = element_selector(SELECTOR).unwrap();
    let absent = SelectedContribution::select(&installer, &selector).unwrap_err();
    assert_eq!(absent.code(), LifecycleCode::ReceiptMissing);

    modules.link(&installer, &scope, "1.0.0", &revision, false);
    let inactive = SelectedContribution::select(&installer, &selector).unwrap_err();
    assert_eq!(inactive.code(), LifecycleCode::ModuleInactive);

    modules.link(&installer, &scope, "1.0.0", &revision, true);
    let selected = SelectedContribution::select(&installer, &selector).unwrap();
    let template = modules.template(&selected, TemplateAccess::Online);

    let other = modules.installer(modules.scope(Some("project")));
    modules.denied(
        modules.scaffold(&other, &selected, &template),
        LifecycleCode::ActivationStale,
    );

    modules.trust.revoked.set(true);
    modules.denied(
        modules.scaffold(&installer, &selected, &template),
        LifecycleCode::TrustDenied,
    );
    modules.trust.revoked.set(false);

    let replaced = modules.link(&installer, &scope, "2.0.0", &revision, true);
    modules.denied(
        modules.scaffold(&installer, &selected, &template),
        LifecycleCode::ActivationStale,
    );

    let current = SelectedContribution::select(&installer, &selector).unwrap();
    let plan = installer
        .receipt_plan(ReceiptAction::Uninstall, &replaced.receipts)
        .unwrap();
    let approval = plan.authorize(|_| true).unwrap();
    installer
        .uninstall(&plan, &approval, &Uninterrupted)
        .unwrap();
    modules.denied(
        modules.scaffold(&installer, &current, &template),
        LifecycleCode::ActivationStale,
    );
}

#[test]
#[trace("FR-146-AC-4")]
fn marketplace_selectors_name_one_element() {
    let selector = element_selector("agent-ix/kit:service").unwrap();
    assert_eq!(selector.module.to_string(), "agent-ix/kit");
    assert_eq!(selector.key.name.as_str(), "service");
    for text in ["a/b", "a:b", "a/b:", "/b:c", "a/b/c:d", "A/b:c", "a/b:c:d"] {
        let error = element_selector(text).unwrap_err();
        assert_eq!(error.code(), ElementErrorCode::NameInvalid, "{text}");
    }
}
