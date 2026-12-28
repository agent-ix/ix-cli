---
id: FR-181
title: "Plan installed profiles and bundles"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-056"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-064"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-180"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-105"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-108"
    type: requires
---

# Plan installed profiles and bundles

## Description

When the operator selects an installed profile, bundle or server for local
deployment, IX shall plan its pinned servers with the contributed defaults below the
operator settings.

## Behavior

### Selection

`ix local up --profile <publisher>/<module>:<name>` selects a profile,
`--bundle` selects a bundle and `--server` selects one server. An invocation has one such selection, and it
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
bundle includes the members of its profiles. A server is identified by its
module and name. One that is named more than once is planned once. Two servers
of different modules that share a name are a conflict, and the selection is
refused before IX reads a values file or a chart. They would share one
`values.d/<server>.yaml` and one release name.

A selected server is its own only member. No profile supplies defaults to it, so
its values start from the chart defaults.

Members that are not servers are active after installation and have no
deployment. A selection without a server is invalid.

The [admitted definition](../modules/FR-180-module-deployment-definitions.md) of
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
Contributed files stay within the
[expansion limit of a values file](./FR-108-resolve-deployment-values.md).

### Authority and credentials

Each planned release keeps the exact bindings that produced it, which are the
selection, each profile that named the server and the server itself. A binding
holds the scope, receipt and activation. When an operation on the plan starts,
IX authorizes every binding again and keeps the leases until the operation has
started. An inactive, replaced, removed or untrusted binding refuses the whole
plan before any credential lookup or Helm mutation. A release that carries
another kind of handoff is refused too. The operation has started when its first
Helm command returned. Until then, a change of the scope or of its trust waits.
Afterwards such a change does not stop the operation.

Installation trusts a module's content. It grants the module's charts no host or
cluster credential. A selected chart, or a chart bundled in it, that declares a
managed Secret in `ix-local.secrets.yaml` is refused before Helm starts.

A chart that renders an object with a value equal to `ghcr-creds`, the name of
the managed registry Secret, is refused after the local render. The field that
holds the value does not matter, so image pulls from any registry, volumes,
environment references and an object with that name are all refused. The rule
also covers a hook that the planned operation would not run, because a later
operation can run it.

A pod or a service account of a module chart SHALL NOT name any other Secret that
its release does not create. The namespace can hold Secrets of the operator or of
another release, and a name is no authority to read them. IX reads each Secret
name in a key reference, an environment source, a volume, a driver reference and
a pull Secret list of every rendered object, a hook that the planned operation
would not run included. A Secret counts as created when the release renders it,
as a regular object or as a hook of the planned operation, in the namespace of
the reference. An optional reference and a Secret that does not exist are refused
too. The TLS Secret of an Ingress stays allowed, because only the ingress
controller reads it.

A pod of a module chart SHALL NOT run as a service account that its release does
not create. A service account carries the permissions and Secrets that others
bound to it, and a name is no authority to use them. IX reads
`serviceAccountName` and `serviceAccount` of every rendered pod specification, a
hook that the planned operation would not run included. A service account counts
as created under the same rule as a Secret. A pod that names no service account,
or names `default`, is allowed, because both select the namespace default.

These refusals make the whole plan unavailable. IX offers no
operator grant for these sources. A later grant must name the exact artifact,
server, source and destination, as
[credential preflight](./FR-113-preflight-deployment-credentials.md) requires.

The `requires_config` and `requires_secrets` of a server belong to its
executable, which a chart deployment does not start.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-181-AC-1 | Installing, listing, upgrading and uninstalling a module with a profile and a bundle records zero container runtime, kind, kubectl and Helm calls. Existing `values.d` files, configuration and secret files keep their exact bytes. | Test |
| FR-181-AC-2 | A profile with members in its own and another module plans each server once, from the receipts pinned by the closure. A bundle that contains the profile and names one of its servers directly gives the same servers. An unknown name, a selection without a server, a member without a chart, and two servers of different modules with one name are refused with no Helm call. | Test |
| FR-181-AC-3 | Distinct values in the chart, the profile defaults, the site file and a computed setting reach Helm in that order. A malformed site file of the last member is reported by path before any chart is opened. Defaults that are not a mapping, a small defaults file whose aliases expand past the limit, and two profiles with defaults for one server are refused. | Test |
| FR-181-AC-4 | Tag filters select servers by chart annotations, and a filter that matches none is refused. `--namespace` and `--tag` apply to the selected servers. Combining a profile with a bundle, a service name or source mode is an invalid invocation. | Test |
| FR-181-AC-5 | Authorization of a plan returns one lease for each distinct binding while its receipts are current. After the profile's module is replaced or uninstalled, or trust in a member's module is revoked, authorization returns a typed refusal and no lease. A project-scope plan is refused by a user-scope installer. | Test |
| FR-181-AC-6 | Plan and diff previews of a profile make zero credential lookups and zero writes. The report contains no value from the defaults or the site file. | Test |
| FR-181-AC-7 | A selected module chart that declares a credential from an environment name, a cluster Secret or a generator, itself or in a bundled chart, is refused with no Helm call and no credential lookup. One that renders `ghcr-creds` as an image pull secret of a service account or a workload, with an image of any registry, in a Secret or projected volume, in `secretKeyRef` or `envFrom`, as an Ingress TLS secret, as the name of an object, or in a Pod that is an inactive hook is refused after the render. One that names only another Secret of its own is planned. The same module installs, and a filter that excludes the server plans the others. | Test |
| FR-181-AC-8 | A module chart whose container, init container, Secret, projected or driver volume, pull Secret list, service account, scheduled job or inactive hook names a Secret that the release does not render is refused after the render, and the refusal names that Secret. The same chart is planned when it also renders the Secret. An Ingress TLS secret of another name is planned. A workload, scheduled job or inactive hook pod that runs as a service account that the release does not render in that namespace is refused after the render, and the refusal names the account. The same chart is planned when it renders the account, names `default` or names none. | Test |
| FR-181-AC-9 | `ix local up --profile` deploys the servers of a current profile. When trust in an artifact is revoked after the plan and before the start, the command is refused with zero writes. A revocation that begins after the first write waits for the first Helm command, and the deployment completes. A module release without a receipt authority is refused. | Test |
| FR-181-AC-10 | `ix local up --server` deploys the one named server of an active module from its pinned receipt, without defaults from a profile that also names it. An inactive or unknown server is refused with no Helm call. Combining `--server` with a profile, a bundle, a service name or source mode is an invalid invocation. | Test |
| FR-181-AC-11 | A linked profile installed inactive refuses planning across host restarts. After activation and upgrade, rollback restores its original defaults. Removing all receipts makes the selection unavailable again. No lifecycle operation deploys a release. | Test |
| FR-181-AC-12 | On Linux, a managed host admits only administrator-listed local up profiles at their exact self-contained artifact digest and independently approved server set, chart bytes and optional defaults bytes. CLI and broker refuse other entry points, filters and exposure. A missing or invalid file inside a managed directory fails closed. Unmanaged hosts retain normal selection. | Test |
| FR-181-AC-13 | Enforce each profile’s namespace, image tag and individual Helm settings on both preview and apply. Refuse conflicting overrides and site values before Helm. Reopening the host preserves the restriction. An administrator can withdraw and restore a profile without changing module trust. | Test |

## Dependencies

- [Repository templates, profiles and optional tools](../elements/FR-056-first-party-contributions.md)
- [Authorize module use](../modules/FR-064-authorize-module-use.md)
- [Module deployment definition](../modules/FR-180-module-deployment-definitions.md)
- [Typed deployment plan](./FR-105-typed-deployment-plan.md)
- [Preview without effects](./FR-114-preview-deployment-without-effects.md)
