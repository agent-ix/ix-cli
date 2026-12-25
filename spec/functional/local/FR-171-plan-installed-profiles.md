---
id: FR-171
title: "Plan installed profiles and bundles"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-056"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-064"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-170"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-105"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-108"
    type: requires
---

# Plan installed profiles and bundles

## Description

When the operator selects an installed profile or bundle for local deployment,
IX shall plan its pinned servers with the contributed defaults below the
operator settings.

## Behavior

### Selection

`ix local up --profile <publisher>/<module>:<name>` selects a profile, and
`--bundle` selects a bundle. An invocation has one such selection, and it
excludes service names, source mode and `--latest`. The module must be
installed and active in the selected scope. The user scope is the default, and
`--project` selects the scope of the current project. Installing, linking,
rolling back, uninstalling and listing modules makes no call to a container
runtime, kind, kubectl or Helm, and changes no operator values file,
configuration or secret.

### Members

IX resolves members under one observation of the scope. A member in the
selected module uses the selected receipt. A member in another module uses the
receipt that the dependency closure pins, never another installed version. A
bundle includes the members of its profiles. A server that is named more than
once is planned once. Members that are not servers are active after
installation and have no deployment. A selection without a server is invalid.

The [admitted definition](../modules/FR-170-module-deployment-definitions.md) of
each member's artifact supplies its chart. A member without a chart makes the
plan unavailable. The role, namespace, tags and entry come from the chart's own
`org.agent-ix` annotations, with the rules for a
[published chart](./FR-091-ghcr-deployable-discovery.md). A chart without a
deployable role is invalid.

`--include-tag` and `--exclude-tag` select among the servers by those tags. A
filter that leaves no server is invalid.

### Values

The values keep the [declared precedence](./FR-108-resolve-deployment-values.md).
Chart defaults come first, then the profile's defaults, then
`values.d/<server>.yaml`, then computed settings and explicit options. IX reads
the operator's file for every member before it opens a chart. When a bundle
contains two profiles that both give defaults to one server, the plan is
refused as a conflict, because neither has precedence.

Installing another version of a profile replaces only the contributed defaults.
The operator's files are never copied, merged or rewritten.

### Authority and credentials

Each planned release keeps the exact bindings that produced it, which are the
selection, each profile that named the server and the server itself. A binding
holds the scope, receipt and activation. When an operation on the plan starts,
IX authorizes every binding again and keeps the leases until the operation has
started. An inactive, replaced, removed or untrusted binding refuses the whole
plan before any credential lookup or Helm mutation. A release that carries
another kind of handoff is refused too.

The plan holds credential references from the charts and no credential value.
[Credential preflight](./FR-113-preflight-deployment-credentials.md) resolves
them at apply through the selected provider. The `requires_config` and
`requires_secrets` of a server belong to its executable, which a chart
deployment does not start.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-171-AC-1 | Installing, listing, upgrading and uninstalling a module with a profile and a bundle records zero container runtime, kind, kubectl and Helm calls. Existing `values.d` files, configuration and secret files keep their exact bytes. | Test |
| FR-171-AC-2 | A profile with members in its own and another module plans each server once, from the receipts pinned by the closure. A bundle that contains the profile and names one of its servers directly gives the same servers. An unknown name, a selection without a server and a member without a chart are refused with no Helm call. | Test |
| FR-171-AC-3 | Distinct values in the chart, the profile defaults, the site file and a computed setting reach Helm in that order. A malformed site file of the last member is reported by path before any chart is opened. Defaults that are not a mapping, and two profiles with defaults for one server, are refused. | Test |
| FR-171-AC-4 | Tag filters select servers by chart annotations, and a filter that matches none is refused. `--namespace` and `--tag` apply to the selected servers. Combining a profile with a bundle, a service name or source mode is an invalid invocation. | Test |
| FR-171-AC-5 | Authorization of a plan returns one lease for each distinct binding while its receipts are current. After the profile's module is replaced or uninstalled, or trust in a member's module is revoked, authorization returns a typed refusal and no lease. A project-scope plan is refused by a user-scope installer. | Test |
| FR-171-AC-6 | Plan and diff previews of a profile with a declared chart credential make zero credential lookups and writes. The report contains no value from the defaults or the site file. | Test |

## Dependencies

- [Repository templates, profiles and optional tools](../elements/FR-056-first-party-contributions.md)
- [Authorize module use](../modules/FR-064-authorize-module-use.md)
- [Module deployment definition](../modules/FR-170-module-deployment-definitions.md)
- [Typed deployment plan](./FR-105-typed-deployment-plan.md)
- [Preview without effects](./FR-114-preview-deployment-without-effects.md)
