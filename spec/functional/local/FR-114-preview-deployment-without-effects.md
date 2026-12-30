---
id: FR-114
title: "Preview deployments without applying effects"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-105"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-112"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-054"
    type: derives_from
---

# Preview deployments without applying effects

## Description

When the operator asks for plan, diff or dry-run, IX shall return a redacted
deployment preview without starting deployment effects.

## Behavior

Plan describes desired releases in validated dependency order, with exact
artifact provenance, bound namespaces, input sources and unresolved
prerequisites. Diff compares that intent against a read-only observation of
the exact release and reports prospective install, upgrade, unchanged or
indeterminate. Dry-run validates all checks available without apply and reports
the validated action and every unresolved prerequisite. Output marks the live
comparison as advisory because state can change before apply. An unavailable
release observation cannot be rendered as absent or unchanged. Compare the
chart rendered in upgrade context with the manifest and applicable hooks stored
for the exact observed revision. A chart that generates a value on each render
reports an upgrade. Missing verified
chart bytes or unavailable render evidence results in a typed prerequisite
diagnostic. An offline preview makes zero remote calls outside the verified
local environment.
A preview opens the Kubernetes API of the verified context only when a selected
release needs the served API versions of the cluster to render. Other previews
have no prerequisite on the API principal or trust that only apply uses.

Support Helm 3 and Helm 4. Pass only commands and flags that both accept. Observe
a release in every state, because Helm 3 hides pending releases by default.

Use already admitted local artifacts for credential-free chart rendering. These
modes may consume an independently requested discovery result according to the
discovery policy. They do not look up deployment credentials, populate a
registry login store, create namespaces, apply Secrets, run build or kind-load,
mutate Helm state, delete hook Jobs, or restart workloads. Redact provider
payloads and emit a typed projection of results. Keep raw Helm values, rendered
manifest content, live Secret contents and diagnostic streams out of previews.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-114-AC-1 | The same inputs and observations produce stable plan, diff and dry-run reports. A present changed release, matching release, absent release and unreadable release report upgrade, unchanged, install and indeterminate respectively. An uncached private chart reports its unavailable prerequisite without a deployment credential lookup. | Test |
| FR-114-AC-2 | Across all three previews the effect recorder sees zero namespace, Secret, build, load, registry login, Helm mutation, hook cleanup and restart calls. Offline fixtures also see zero remote calls, both for a complete local plan and for missing local chart bytes. | Test |
| FR-114-AC-3 | A chart and an observed release each contain a sentinel in Secret data and an arbitrary value. A Helm render failure echoes those values on stderr. Neither sentinel appears in any preview output, including the failure path. | Test |
| FR-114-AC-4 | Every Helm command that IX builds uses only flags that Helm 3 and Helm 4 both accept. A pending release is reported as indeterminate under either version, never as absent. | Test |
| FR-114-AC-5 | A preview of releases that need no served API versions succeeds without opening the Kubernetes API, including when the verified context cannot open one. | Test |

## Dependencies

- [Typed deployment plan](./FR-105-typed-deployment-plan.md)
- [Deployment effect admission](./FR-112-admit-deployment-effects.md)
- [Deployment planning and recovery](./FR-054-deployment-planning-and-recovery.md)
