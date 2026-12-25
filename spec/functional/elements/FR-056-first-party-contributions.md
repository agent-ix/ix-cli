---
id: FR-056
title: "Repository templates, profiles and optional tools"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-011"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/core/FR-021"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: requires
---

## Description

IX shall resolve first-party contributions through the same registry and trusted references as other contributions, with independent activation of optional service login and flow.

## Behavior

The elements controller reads the npm tap file as its source selections, retaining the root tap, duplicate handling and offline cache. Resolve an element to a trusted repository and revision, check the destination, stage and validate generated files, and publish only the requested project directory. Marketplace templates use the typed contribution reference and matching `ReceiptLease` from FR-052. The scaffold action retains the verified receipt, scope and activation and obtains current authorization before staging. Preserve existing Git and GitHub switches. An approved local cached template can scaffold offline. A retry after publication failure reports the staged or completed local state rather than replacing an existing project. The `ix-module` repository template has its own conformance fixtures.

A profile and bundle resolve pinned contributions and defaults with no cluster mutation. Explicit deployment uses the same contribution reference and receipt lease for the profile and the selected contribution set. The planner applies contributed defaults below operator overrides and resolves local credentials through the configured provider.

A service login operation validates the discovered endpoint and audience before polling. On success publish credentials and matching per-host metadata in an order that leaves incomplete state visibly unauthenticated. Failed or interrupted writes leave either the previous usable session or a recoverable incomplete record. `whoami` reads metadata and reports absence and expiry without exposing tokens. `logout` clears the selected host or all hosts deterministically and distinguishes a failed clear from successful logout. Local identity operations remain standard installed commands independently of optional service login.

An enabled flow route resolves an admitted adapter that its receipt pins. The adapter runs the `ix-flow` executable that the operator installed. It forwards native arguments, working directory and declared runtime settings, reports the child status through the passthrough rules and never installs a missing executable implicitly.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-056-AC-1 | Legacy taps retain root and duplicate semantics. An explicit trusted pinned template scaffolds offline from cache. A stale or wrong-scope marketplace reference fails before staging. An escaping or occupied destination fails before publication. Git and GitHub calls honor legacy switches. | bdd-spec-by-example |
| FR-056-AC-2 | Installing and listing a profile or bundle creates zero cluster operations. Explicit local apply resolves its pinned services, keeps user overrides and uses only the selected credential provider. | e2e-testing |
| FR-056-AC-3 | Optional login is absent until enabled. Fixture service login, denial, expiry, partial persistence, per-host reporting and targeted logout leave unrelated hosts and local administration usable. | bdd-spec-by-example |
| FR-056-AC-4 | Optional flow advertises its admitted help and forwards native argv and cwd to the verified fixture. Missing flow returns the inactive-provider diagnostic and performs zero install calls. | bdd-spec-by-example |

## Dependencies

- [Elements discovery, tap and template requirements](./index.md)
- [Tap sources](./FR-144-element-tap-sources.md), [listing](./FR-145-element-listing.md), [template pinning](./FR-146-pinned-element-templates.md), [scaffolding](./FR-147-scaffold-element-repositories.md) and [built-in templates](./FR-148-built-in-repository-templates.md) refine FR-056-AC-1
- [Module deployment definitions](../modules/FR-170-module-deployment-definitions.md) and [profile plans](../local/FR-171-plan-installed-profiles.md) refine FR-056-AC-2
- [Device login](../core/FR-021-ix-login.md), [whoami](../core/FR-022-ix-whoami.md), [logout](../core/FR-023-ix-logout.md)
- [Optional modules](../optional/index.md) refine FR-056-AC-3 and FR-056-AC-4
- [Verified marketplace contribution handoff](../host/FR-052-module-contribution-integration.md)
