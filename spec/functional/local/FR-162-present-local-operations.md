---
id: FR-162
title: "Present local deployment progress, inventory and catalog changes"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-111"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-091"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-129"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-092"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-054"
    type: derives_from
---

# Present local deployment progress, inventory and catalog changes

## Description

While a local operation runs, IX shall show the observed state of each selected
item, and IX shall end the operation with one result that agrees with its report.

## Behavior

`ix local up` shows one row for each release, or for each selected child of an
umbrella release. A row moves through image pull, secrets, install and readiness.
A release that waits for its turn is queued. Helm commands run one at a time
under one cluster guard. The workloads of a release are observed at the same
time, up to the configured `concurrency.kubectlWatch` bound, and each workload
changes only the row of its child or release. `IX_ROLLOUT_TIMEOUT_SECONDS` limits
the rollout of one workload and has the default 300.

Read and verify every selected chart before the first effect. Then reconcile the
cluster certificates when they do not cover the configured hosts. A failure of
that step is a warning, and the deployment continues.

Under the cluster guard, add the recorded tunnel exposure of each release to its
values before the render, and confirm the observed exposure after Helm, as
[FR-129](./FR-129-reconcile-tunnel-on-restart-and-deploy.md) requires. An exposure
that is not confirmed makes the command fail and does not change the outcome of
the release.

`--expose` publishes each named image release. It needs an admitted connector chart from the routing profile of [FR-183](./FR-183-admit-tunnel-from-approved-profile.md).
Refuse it before an effect in source mode or without that admission. Expose the
releases only after all of them converged or were unchanged. When an exposure
fails, the release stays deployed and the command fails.

Derive a readiness detail only from an observed controller state. No pod is
scheduled, an init container runs, a container starts, or all containers are
ready while the controller has not yet confirmed the rollout. Show these states
with the ready and total counts. A terminal waiting reason ends the observation of
that workload as failed.

After a successful apply, print the hosts of the Ingress objects that this
invocation rendered for the successful releases, each once and with its observed
scheme. When the cluster publishes that scheme on another host port than 80 for
HTTP or 443 for HTTPS, the address names the port. Name the cluster in this
result. Print no host that no rendered object declares and no wildcard host. With
`--json` the result is the outcome record of
[FR-111](./FR-111-report-partial-deployments.md), and progress goes only to the
diagnostic stream. The command succeeds only when every release converged or was
unchanged.

`ix local list` shows the known deployables by category in name order, with the
role, version, title and tags. It also shows the age of the catalog. The role,
category and tag filters combine. An empty selection is a warning and not a
failure.

`ix local catalog` uses the same discovery, selection and refresh options.
With `--json`, it writes a `deployables` array whose rows contain `name`,
`version`, `role` and `tags`. It uses the cached catalog by default and
refreshes it when asked. An empty selection writes an empty array. The
response contains neither registry credentials nor cluster inventory.

Both commands also show the servers that the registered marketplace sources
advertise, as [FR-092](./FR-092-select-discovered-servers.md) discovers them. The
text has a second table with the server, module, source, version and metadata
age. The JSON has a `servers` array whose rows contain `name`, `module`, `source`,
`version`, `origin` and `age_seconds`. An advertised server has no role, category
or tag, so a filtered view has none. A source that cannot be read adds a
diagnostic and makes the exit code that of a partial result.

`ix local refresh` reads the registry again and shows the catalog changes. A new
deployable shows its version. A changed deployable shows its former and its
present version. Without a change, show the number of known deployables. A failed
read keeps the former catalog. With `--json`, write the total catalog size as
`count` and the refresh report as `message`.

`ix local cluster create` creates the selected kind cluster and verifies API
readiness under the cluster lease. It uses the target selected by `--name` or by
the existing environment and verifies the same instance after the readiness
check. It installs no default applications, ingress or identity. With `--json`,
the result names the `cluster` and its `created` or `already_exists` status.
When the same existing instance is verified but its API readiness cannot be
confirmed, the command reports `present_unready` and exits with failure.

`ix local release remove RELEASE` selects one Helm release in the given
`--namespace` (default `default`). It uses the release's recorded revision under
the cluster guard and removes the release's own objects. It never selects other
releases from the catalog or performs complete-halt storage cleanup. With
`--json`, the result has a `removed` or `absent` status and a human message.
An identified pending revision can be removed through the same guarded recovery
path as a regular halt.

`ix up`, `ix down` and `ix list` use the same handlers and arguments as
`ix local up`, `ix local halt` and `ix local list`.

Read a private chart or catalog with the first token that is set among
`IX_GHCR_TOKEN`, `GITHUB_TOKEN`, `GH_TOKEN`, `GHCR_TOKEN` and `CR_PAT`, then with
the stored `local.ghcr-token`. Look up a token only when the operation needs a
registry read or a pull Secret.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-162-AC-1 | Two releases show queued, active and finished phases in the order of the observed events. Two workloads of one release are observed at the same time and a slow workload does not delay the row of its sibling. | Test |
| FR-162-AC-2 | Pod and controller snapshots without a pod, with an init container, with a starting container, with ready containers and an unfinished rollout, with a terminal waiting reason and with a finished rollout each give their own detail or result. | Test |
| FR-162-AC-3 | A successful apply prints each rendered Ingress host once with its scheme. A failed release prints no address and the command exits with a failure. The JSON result names every release and contains no progress text. | Test |
| FR-162-AC-4 | List groups by category, sorts by name and combines its filters. An empty selection warns and exits with success. | Test |
| FR-162-AC-5 | Refresh shows a new and a changed deployable with versions, shows no change for an equal catalog, and keeps the former catalog after a failed read. | Test |
| FR-162-AC-6 | `ix up`, `ix down` and `ix list` select the canonical handler with identical validated arguments. | Test |
| FR-162-AC-7 | The registry token comes from the first declared source that is set. A list from the cache and an offline preview look up no token. No output contains the token. | Test |
| FR-162-AC-9 | On a cluster that publishes other host ports than 80 and 443, each printed address names the port of its scheme. The text result names the cluster. | Test |
| FR-162-AC-8 | `--expose` with source mode or without an admitted connector chart is refused before cluster access. With an admission, each deployed release is exposed once, and a failed deployment exposes none. A failed exposure keeps the deployment and fails the command. | Test |
| FR-162-AC-10 | `ix local catalog --json` returns selected catalog names, versions, roles and tags. Cache and refresh requests observe the same discovery rules as the text catalog and never query the cluster. An empty selection returns an empty array. | Test |
| FR-162-AC-11 | `ix local refresh --json` returns the total number of deployables even when only one chart has changed. Its message includes the chart version change shown by the text report. | Test |
| FR-162-AC-12 | `ix local cluster create --json` creates the exact selected kind cluster and confirms API readiness. Repeating it on the ready cluster reports `already_exists`. An unready existing cluster reports `present_unready` with a failed exit. No default applications are installed. | Test |
| FR-162-AC-13 | `ix local release remove RELEASE --namespace NAMESPACE --json` removes only that exact Helm release, including a pending revision identified for recovery. Other releases, including catalog children and namesakes in another namespace, are unchanged. A repeated removal reports `absent`. | Test |
| FR-162-AC-14 | An unfiltered text and JSON catalog has each advertised server. A role filter omits servers. With one unreadable source the other rows remain, the diagnostic names the failure and the exit code is that of a partial result. | Test |

## Dependencies

- [Deployment outcomes](./FR-111-report-partial-deployments.md)
- [Catalog discovery](./FR-091-ghcr-deployable-discovery.md)
- [Tunnel reconciliation](./FR-129-reconcile-tunnel-on-restart-and-deploy.md)
