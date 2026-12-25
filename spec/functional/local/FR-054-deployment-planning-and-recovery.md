---
id: FR-054
title: "Deployment discovery, planning and execution"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-031"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-046"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: requires
---

## Description

The local deployment controller shall normalize discovered inputs into a validated plan before performing cluster changes.

## Behavior

An OCI entry, source checkout or admitted marketplace server becomes a typed deployable, carrying origin, immutable chart or source revision, declared namespace, tags, and service or umbrella role. A marketplace server or profile reaches the explicit deployment action through the typed contribution reference and matching `ReceiptLease` from FR-052. Preserve the receipt, installation scope and activation through plan and apply. At apply, obtain current authorization before starting work for the pinned contribution. A stale or wrong-scope plan fails before credential lookup and Helm mutation. Honor the legacy GHCR annotation rules, refresh and TTL. Select by qualified source when names collide. Offline mode uses trusted cached metadata and verified local artifacts. Snapshot the selected cluster and derive release keys before resolving credentials or invoking Helm.

Planning validates source paths, dependencies, site values, tag filters, namespace overrides, chart contracts and tunnel overlays. Build an ordered plan from the selected defaults, profile, chart values, operator YAML and command options using baseline precedence. Explicit settings win over contributed defaults. Plan, diff and dry-run end before mutating state. For image-mode umbrella deployment invoke one Helm install and observe child workloads. For standalone and source-mode services preserve the configured dependencies, bounded concurrency and existing refresh rules. Scope materialized chart secrets and GHCR pull credentials to required namespaces. Release- and workload-level transitions feed progress and a complete partial-failure report.

`local up` and `local refresh` retain canonical targeting and changed output. `local halt` selects existing releases, honors confirmation and source mode, and supports halt-all without deleting the cluster. Retry observes actual release and workload states and applies remaining actions. It does not infer a rollback from an incomplete progress report.

### Deployment during init

`ix local init` runs this sequence. Every step before the first cluster effect
is a preflight, and a refusal there leaves the cluster and its releases unchanged.

1. Resolve the settings, the mount profile and the registry credential.
2. Load the chart catalog and select the [default releases](./FR-067-cluster-default-services-and-admin.md)
   and, unless `--skip-auth` is given, the `auth` chart for the identity stage.
3. Read the operator values of every selected release, acquire every chart, and
   render each one locally with those values.
4. Converge the [infrastructure](./FR-066-cluster-infrastructure-bootstrap.md).
5. Deploy the default releases as one plan, in plan order, and stop at the first
   release that does not converge.
6. Deploy the identity release as its own plan.

The [apply guard](./FR-109-guard-cluster-and-release-apply.md) of both deployment
steps is a scoped borrow of the exclusion that init already holds. Both steps
act on the kind instance that init observed after its infrastructure step.
Recorded tunnel exposures are kept as in `ix local up`.

When the default selection is empty, init SHALL skip step 5 without a Helm call.

After success init prints one dnsmasq rule, `address=/.<host>/<node address>`,
for each configured LAN suffix. When no node address is observed, init SHALL
report that the address is unknown and print no rule.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-054-AC-1 | OCI and admitted marketplace entries produce the same plan model for equivalent inputs. TTL, explicit refresh, collision and offline cache-miss fixtures preserve source and namespace identity. | bdd-spec-by-example |
| FR-054-AC-2 | Plan, diff and dry-run show deterministic actions. Invalid site values, dependency cycles or missing offline artifacts result in zero mutating calls. Explicit namespace, tag and values inputs take precedence at the documented stage. A stale or wrong-scope marketplace contribution fails before credential lookup or Helm mutation. | bdd-spec-by-example |
| FR-054-AC-3 | An image umbrella uses one Helm install, scoped registry and chart credentials, and per-workload readiness. Source mode preserves its refresh/restart behavior. A failed service reports partial results under the baseline policy and retry reuses successful releases. | fault-injection |
| FR-054-AC-4 | `up`, `down` and `list` produce the same results and effects as their canonical routes. Halt-all removes the selected releases without deleting the cluster. Refresh surfaces the changed set. | bdd-spec-by-example |
| FR-054-AC-5 | Native `ix local init` composes the admitted profile mounts and the deployment provider with the [bootstrap controller](./FR-066-cluster-infrastructure-bootstrap.md). Fresh init deploys the default service profile under exact release keys into the namespaces selected by chart annotations and prints the DNS guidance for the observed node address. Invalid selected site values cause zero release writes. After one healthy release and one failed release, retry retains the healthy release and completes the failed release before the identity stage. | fault-injection |
| FR-054-AC-6 | Native `ix local init --reconfigure-credentials` with a writable backend prompts once through masked input despite an existing environment or backend value and stores the replacement. Nested deployment receives the new secret reference. Process arguments, progress rows and diagnostics contain zero secret material. | bdd-spec-by-example |

[AGE-2351](https://linear.app/agent-ix/issue/AGE-2351) owns FR-054-AC-5 and FR-054-AC-6, which compose the live release provider from [AGE-2352](https://linear.app/agent-ix/issue/AGE-2352).

## Dependencies

- [Source refresh](./FR-030-up-refresh.md), [umbrella installs](./FR-031-umbrella-install.md), [registry credentials](./FR-032-ghcr-creds-autoprovision.md), [chart secrets](./FR-033-image-mode-secrets-from-chart.md)
- [Refresh output](./FR-034-refresh-changed-output.md), [halt all](./FR-035-halt-all-image-mode.md), [site values](./FR-046-site-values-per-app.md)
- [Verified marketplace contribution handoff](../host/FR-052-module-contribution-integration.md)
