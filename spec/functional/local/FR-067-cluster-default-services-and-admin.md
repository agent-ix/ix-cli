---
id: FR-067
title: "Select default releases and gate administrator bootstrap"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-003"
    type: satisfies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-009"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-046"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-066"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-051"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-080"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-054"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-055"
    type: requires
---

## Description

The init controller SHALL resolve an ordered default release set and run only the administrator bootstrap path selected by the invocation.

## Inputs

`InitOptions` contains the shipped optional single include-tag and exclude-tag values, reconfigure-credentials flag and skip-auth flag. The shared settings snapshot provides `defaultTags` (default `ix-core`), `extraApps` and `skipApps`. The deployment catalog supplies checked app references, tags and namespace metadata. `ReleaseKey` binds cluster, namespace and name. Required credentials are bound through the shared secret service before the first cluster mutation. A fully local offline plan has no remote credential prerequisite.

## Behavior

When resolving GHCR credentials in normal mode, the credential service SHALL check `IX_GHCR_TOKEN`, then `GITHUB_TOKEN`, `GH_TOKEN`, `GHCR_TOKEN`, `CR_PAT`, then the active secret backend before prompting. When `--reconfigure-credentials` is set, the controller SHALL obtain a fresh credential via masked input, store it in the active writable backend and bind that value for the entire init, including nested deployments. If the input is refused, cancelled or unusable, then the controller SHALL stop before cluster mutation. A credential entered because no source supplied one is stored in the same way.

A forced replacement is stored even while a credential variable is set. That variable still ranks first for later commands, so the controller SHALL warn once and name it.

When credential setup would write to a shared legacy age store, the controller SHALL refuse before prompting or mutating the cluster. Read-only shared-store access follows the [settings and credential contract](../host/FR-051-settings-credentials-and-observability.md) and the [shared-age write preflight](../secrets/FR-080-shared-age-store.md).

The controller SHALL pass credential values only through protected input channels and redact them from process arguments, progress rows and diagnostics.

The controller SHALL select registry entries with role app and all required tags. A supplied include-tag replaces `defaultTags`. Append resolved `extraApps` in configured order, deduplicate by resolved deployable name keeping the first, subtract exact-name `skipApps`, then remove entries carrying the supplied exclude-tag. An unresolvable extra is a preflight failure. Validate selected site values before the first release mutation. Apply the normal namespace annotation or the `apps` default. The shipped init route has no `--namespace` override.

| Option | Default deployment set | Dedicated identity stage |
|---|---|---|
| `--skip-auth` omitted | Remove the `auth` app from the normal core set. | After required default releases are healthy, reconcile the `auth` app and invoke the normal init path against the selected `auth/identity` deployment. Dedicated deployment runs regardless of whether tags or `skipApps` exclude `auth` from the default set. |
| `--skip-auth` supplied | Use the supplied defaults and filters, including `auth` when they select it. | Skip the dedicated deployment, seed and scoped-kubeconfig hint. |

When the identity stage runs, the controller SHALL seed through the established in-pod identity bootstrap command and its `system/admin-bootstrap` contract. The [administrator bootstrap evidence contract](./FR-096-seed-local-identity-after-readiness.md) governs whether an existing administrator is a successful no-op or requires an unresolved publication result. When identity commits a seed but Secret publication fails, the controller SHALL report incomplete bootstrap and point to explicit administrator recovery. A retry SHALL reconcile identity before deciding whether to seed. The successful and confirmed already-initialized paths SHALL show the scoped-kubeconfig next step.

The controller SHALL report completed, failed, skipped and interrupted stages through the host's progress interface. Init returns failure when a required stage fails or has an unresolved effect. Release retry SHALL observe Helm and workloads, leave a matching healthy release in place and reconcile missing or changed work under the deployment contract. Cancellation applies the [shared target contract](./FR-065-cluster-target-authority.md).

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-067-AC-1 | Selection of tagged apps with a duplicate extra and skipped app preserves registry then configured-extra order and filters by the supplied tags. An unknown extra is refused, and a deployment preflight refusal causes zero cluster and release writes. | Test |
| FR-067-AC-2 | The controller requests the credential once per invocation with the forced flag and passes the returned reference to deployment preflight. Cancellation, unavailable protected input or a shared legacy age backend causes zero cluster mutations. | Test |
| FR-067-AC-3 | Even when filters select `auth` with `--skip-auth`, only its normal default deploy runs and in-pod seed is never called. Without the flag and with an empty default set, dedicated deployment runs once, seed runs only after health, and the result requests the scoped handoff. | Test |
| FR-067-AC-4 | A failed release stage stops init before the identity stage, and retry reconciles the release stage again before identity. A failed administrator seed reports the administrator stage as failed with the provider's recovery diagnostic, and retry reconciles identity before the seed stage. | Test |
| FR-067-AC-5 | With `IX_GHCR_TOKEN` set, a forced replacement is stored and every registry read and pull Secret of that init uses it. One warning names the variable and no output contains either value. Without a terminal, forced replacement and a missing credential are both refused before a cluster provider effect. | Test |

## Dependencies

[FR-054-AC-5 and FR-054-AC-6](./FR-054-deployment-planning-and-recovery.md) own release retention, namespace annotations, site values and credential provisioning in the composed route. [FR-055-AC-6](./FR-055-identity-and-tunnel-reconciliation.md) owns the identity seed, its Secret publication recovery and the printed handoff.

The npm behavior comes from `apps/ix/src/commands/local/init.ts`, `commands/cluster-up.ts`, `credentials.tsx` and `commands/auth-init.tsx`. The npm flag for credential reconfiguration reaches an unused parameter and normal credential lookup runs after infrastructure setup. Rust honors the documented flag and checks the prerequisites before cluster mutation. [The identity namespace contract](./auth.md) owns the in-pod seed protocol, Secret custody and recovery operation.
