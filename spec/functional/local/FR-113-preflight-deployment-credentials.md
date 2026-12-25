---
id: FR-113
title: "Preflight deployment credential requirements"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-105"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-032"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-033"
    type: derives_from
---

# Preflight deployment credential requirements

## Description

When IX prepares a valid deployment for apply, IX shall preflight every
determinable credential requirement before the first deployment effect.

## Behavior

Read chart credential declarations as references during planning. Use the
verified chart package's `ix-local.secrets.yaml` for image mode, including
bundled subcharts in directories or archives. For source mode use the local
chart or repository contract and require a rendered consumer scope for a
shared app contract. An absent optional file is valid. An unreadable or
malformed contract, an ambiguous destination, or a missing declaration for a
required managed Secret is an input failure. An explicit external Secret
dependency remains external. Derive its exact source namespace, name and key
from its declaration and validate the access under the selected cluster.

Validate the target, selections and authority before any deployment credential
lookup. Then ask the provider about every required credential of every planned
release, and stop the plan at the first one that no declared source can satisfy.
A key that its chart generates, or that its chart marks as not required, needs
no answer. A marketplace receipt is reauthorized by the host for the exact
artifact, contribution, install scope, activation, action and destination at
operation start. A rejected binding stops before credential lookup and Helm.
Acquire an artifact transport credential only for a required permitted chart
read, after local input and authority checks. Artifact credentials confer no
permission to write Kubernetes Secrets. After the chart and effect checks pass,
preflight every required Secret source and namespace, including those of later
releases. A required reference that is known to be unsatisfied stops the plan.
Defer a reference only if its planned producer must first commit. The consumer
remains blocked until IX can verify the exact source.

Resolve all managed Secret writes by cluster instance, namespace and name.
Bind each destination to its admitted owner, type and writable key set.
Distinguish read-only external references from managed destinations. Preflight
refuses external, foreign or ambiguous owners and incompatible declarations
for one destination, including different sources for the same key. Check for
collisions with Secret writes from the rendered chart, its hooks and Helm
release storage. Combine equivalent declarations only under the same
authorized owner and key set. A namespace's standard `ghcr-creds` is one
shared managed destination with an admitted registry owner and
`.dockerconfigjson` key. Its consumers share the declaration. An arbitrary
same-named existing Secret cannot establish that
ownership. Coordinated ownership with the bootstrap provider or explicit
migration admission can establish it for existing managed state.

Create a managed Secret only if the exact name is absent. Update only after
confirming the admitted owner and with server-enforced matching identity and
revision. Preserve keys outside the admitted write set. If concurrent state
changes invalidate the observed precondition, refuse the write and keep the
changed object intact. Refuse a value for a key outside the admitted set without
calling the API. Use a new guarded preflight before retry. Skip an
equivalent write when the observed managed keys already contain the desired
values. Never resolve a source conflict by silently choosing the later release.

During apply, keep existing source priority for chart key resolution. Use the
authorized environment alternatives, then an admitted cluster reference, then
the declared generator or optional absence or required prompt according to the
contract. A declaration conveys no authority to read arbitrary host or cluster
credentials. A chart from a marketplace module has no authority for any source,
so its [plan is refused](./FR-181-plan-installed-profiles.md#authority-and-credentials)
when it declares one. Resolve and materialize only scoped credentials in
protected memory or over protected provider input. Materialize `ghcr-creds` once
per distinct validated image workload namespace that requires GHCR pulls. Source
dependency authentication alone does not justify a Kubernetes pull Secret. Keep raw
values out of plans, reports, protocol identifiers, subprocess arguments and
durable deployment records. Provider login, if needed, uses an isolated
invocation-owned store and a protected input channel.

A module chart is written by the module's publisher, not by the operator. Its
declarations SHALL NOT read the operator's environment, a cluster Secret or the
registry token without an explicit operator grant. No grant exists, so IX
refuses a plan in which a marketplace release declares an environment name, a
cluster reference or a registry login, or renders a pod that needs the managed
`ghcr-creds`. The refusal names the destination Secret and comes before any
credential lookup or write of the plan. It also applies to an optional key.
Generated keys and values that the operator enters at the prompt stay allowed.

The same rule covers the rendered objects of a module chart. A pod or a service
account SHALL NOT name a Secret that its release does not create. IX reads each
Secret name in a key reference, an environment source, a volume, a driver
reference and a pull Secret list of every rendered document, also of a hook that
the present operation does not run. A Secret counts as created when the release
renders it as a regular object or as a hook of the present operation, or when IX
writes it for this release from an admitted declaration, each in the namespace of
the reference. Another Secret refuses the whole plan before its first effect, also
when the reference is optional and when the Secret does not exist. The TLS Secret
of an Ingress is not refused, because only the ingress controller reads it.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-113-AC-1 | Invalid local input or a stale marketplace receipt results in zero deployment credential lookups and zero Helm mutations. A plan with two valid charts where the second has an unresolved required credential fails before writes for either release. | Test |
| FR-113-AC-2 | Bundled directory and archive fixtures discover the same declarations. A missing optional contract succeeds, a malformed contract fails, and a known required managed Secret with no declaration fails before effects. A reference generated by a planned producer is verified before its dependent can proceed. | Test |
| FR-113-AC-3 | With two consumers in one image namespace, one in a second, and a source release that needs only registry dependency authentication, materialization creates one `ghcr-creds` per required image namespace and none for the source release. A fixture token and chart Secret bytes are absent from argv, plan output, diagnostics and durable records. | Test |
| FR-113-AC-4 | Two planned releases with incompatible owners or credential sources for one Secret key fail before any deployment write. The same refusal applies to a conflict with a chart, a hook, Helm release storage, or an existing external Secret. Identical authorized `ghcr-creds` declarations coalesce by namespace. | Test |
| FR-113-AC-5 | Replacing an owned Secret or changing its resource version after observation refuses the conditional write with all replacement values intact. Creating a competing object in a name observed absent causes the conditional create to refuse. An unchanged owned Secret may update only its admitted keys. | Test |
| FR-113-AC-6 | A plan whose marketplace release declares an environment name, a cluster Secret reference or a registry login, required or optional, or needs `ghcr-creds`, is refused with zero credential lookups, zero cluster Secret reads and zero writes, also for a second release that is not from a module. A marketplace release with only generated and prompted keys passes this check. | Test |
| FR-113-AC-7 | A marketplace release whose container, init container, projected or driver volume, pull Secret list, service account, cron job or inactive hook names a Secret that the release does not create is refused with zero writes, and the refusal names that Secret. A reference to a rendered regular Secret or to a declared Secret of the release passes, and so does the TLS Secret of an Ingress. A release that is not from a module is not refused. | Test |

## Dependencies

- [Typed deployment plan](./FR-105-typed-deployment-plan.md)
- [Host receipt lease and authorized operations](../host/FR-052-module-contribution-integration.md)
- [GHCR namespace credentials](./FR-032-ghcr-creds-autoprovision.md)
- [Published chart Secret contracts](./FR-033-image-mode-secrets-from-chart.md)
