---
id: FR-163
title: "Provide local operations to granted modules"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-049"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-130"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-161"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-162"
    type: requires
---

# Provide local operations to granted modules

## Description

When a structured module requests a local operation that the operator granted to
its command, IX shall run the canonical local handler and return only a bounded
projection of its result.

## Behavior

The base distribution registers one provider for each of these operations. Each
has schema version 1 and the audience `ix-local`. That audience is the local
cluster and the chart registry that the settings of the invocation select. A
module cannot name another cluster, registry or configuration root.

| Operation | Parameters | Result |
|---|---|---|
| `ix.local.list` | none | `deployables`: `name`, `role`, `version`, `namespace` |
| `ix.local.refresh` | none | `deployables`: the number of charts. `changes`: `name`, `role`, `former`, `current` |
| `ix.local.status` | none | `nodes`: `name`, `control_plane`, `ready`. `unhealthy_pods`: `namespace`, `name`, `phase`, `restarts` |
| `ix.local.up` | `services`, optional `namespace` | `complete`. `releases`: `namespace`, `name`, `outcome` |
| `ix.local.halt` | `services`, optional `namespace` | `complete`. `releases`: `namespace`, `name`, `outcome` |

An operator permits an operation for one command of one module with
[`ix modules grant`](../modules/FR-133-manage-operator-authority.md). Without that
grant the host denies the request before a provider sees it.

The status result keeps these fields. Its `unhealthy_pods` follow the pod rule of
[FR-209](./FR-209-report-cluster-state.md).

Decode the parameters into a closed type before the operation starts. `services`
holds 1 to 64 release names. Refuse an unknown or repeated field, an option, an
`oci://` selection, the name `all` and an invalid namespace. A module therefore
cannot start a complete halt, delete the volume claims of a namespace, build a
source checkout or expose a release.

An operation needs no module secret. Deny a grant that names one. The host reads
its own registry token as for the same command, and no result contains it.

Run the operation with the configuration root and the project selection of the
invocation, without a prompt, and write nothing to the streams of the host. A
missing credential fails the operation as it does without a terminal. `complete`
is true only when the same command would exit with success. A partial failure
returns its release rows with `complete` set to false.

Return `operation_failed` without a detail when the operation ends without a
report or when its result does not fit into one frame. The operator runs the same
`ix local` command to read the reason. An operation that is still running when the
host ends stops with the host. The next `ix local up` or `ix local halt` observes
what it left, as [FR-110](./FR-110-reconcile-deployment-retries.md) requires.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-163-AC-1 | The base distribution registers a provider for each listed operation, version and audience. Another version and an unlisted operation have no provider. | Test |
| FR-163-AC-2 | Without a grant, with a grant that names a module secret, and with invalid parameters, the request is denied without cluster or registry access. The invalid parameters include an unknown field, no service, `all`, an option, an `oci://` selection and an invalid namespace. | Test |
| FR-163-AC-3 | A granted deployment and a granted halt change the bound cluster as the command does and return the outcome of each release. A partial deployment returns `complete` as false and names the release that failed. | Test |
| FR-163-AC-4 | A granted list, refresh and status return only the listed fields, so none returns the registry token. A refresh returns the former and the present version of a changed chart. | Test |
| FR-163-AC-5 | An operation that ends without a report returns `operation_failed` without a message. | Test |

## Dependencies

- [Host dispatch and mediated operations](../host/FR-049-host-dispatch-lifecycle.md)
- [Operator grants](../modules/FR-130-persist-operator-authority.md)
- [Halt](./FR-161-halt-local-releases.md)
- [Local operations](./FR-162-present-local-operations.md)
