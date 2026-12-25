---
id: FR-161
title: "Halt selected local releases"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-160"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-054"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-035"
    type: derives_from
---

# Halt selected local releases

## Description

When the operator halts local services, IX shall remove exactly the selected
releases from the bound cluster and keep the cluster itself.

## Behavior

Without a service name, or with only `all`, select every known deployable.
Refuse `all` together with a name. Resolve a service to its release in its
declared namespace. `--namespace` selects a service release in the namespace of an
earlier `up --namespace` instead. An app keeps its declared namespace, as in `up`.
With `--namespace`, a name that the catalog does not contain and an
`oci://ghcr.io/<organization>/<repository>` selection each name one release
directly. Without it, refuse them, because no record tells their namespace.
Refuse `--namespace` with a complete halt. Resolve an app to its umbrella release
and to the older separate releases of its children in the namespace of the
umbrella. Read the children from the verified chart package. When that package cannot be read, warn
and halt the umbrella release alone. Use the recorded chart catalog at any age,
and read the registry only when no valid catalog is recorded. In source mode use
the selected checkouts, dependents first. Source mode needs explicit names,
because no checkout defines a complete selection. Use each release and namespace
once. Order a complete halt by namespace so that application releases stop before
identity and platform releases.

Before a complete halt, list every selected release and ask for confirmation
with the default answer no. A refused or canceled confirmation ends the command
with success and without an effect. `--yes` replaces the confirmation. Without a
terminal and without `--yes`, refuse the complete halt before an effect. A halt
of named services needs no confirmation.

Hold the cluster mutation guard for the whole halt. Observe each release under
the guard. An absent release is complete and starts no Helm command. A selection
names the release and the chart that it expects. A release whose last revision
records another chart is foreign. Report it as failed and change nothing of it.

For another release, admit deletion only for objects of its recorded revisions
that carry the ownership evidence of this release. Read the last revision, the
last deployed one and every revision between them, or all when none is deployed.
A failed upgrade keeps an object that only the deployed revision records.
Delete such a remaining object before the Helm uninstall, so that a failure keeps
the recorded revisions for a retry. An object that belongs to another owner and an
object with the Helm resource policy `keep` survive and are reported. Run Helm
uninstall through the [request gate](./FR-160-gate-helm-api-requests.md) with its
deletion hooks. A
release that an interrupted command left in a pending state may be halted. That
is the recovery path for a pending release.

A failed release does not stop the halt of the other selected releases. Report
every release as removed, absent or failed. A complete halt then deletes the
persistent volume claims in the namespaces of the removed or absent releases and
clears the claim reference of each released volume that a claim in one of these
namespaces used. Every claim of such a namespace is deleted, also one that no release or
another owner created. The confirmation states this. Report each object once, so a
deleted claim is not also reported as kept. Keep the claims of a namespace in
which a release failed. Use the observed UID and resource version for each of
these writes.

An interruption starts no further release and no further deletion of a claim or
change of a volume. The command then ends as interrupted and reports what it
removed.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-161-AC-1 | A named app halts its umbrella release and each older child release once. An absent release is reported as absent and starts no uninstall. `all` with a name, `--namespace` with a complete halt, and a source halt without a name, are refused before cluster access. | Test |
| FR-161-AC-2 | A complete halt lists every release first. A refused confirmation and a missing terminal without `--yes` cause no effect. `--yes` starts the halt without a question. | Test |
| FR-161-AC-3 | Uninstall removes the owned objects and revision Secrets of the selected release. An owned object that only an earlier revision records is also removed. A foreign object with a recorded name, an object with the `keep` policy, a sibling release and the cluster survive. | Test |
| FR-161-AC-4 | When one of two releases fails, the other release is removed, the report names both, the command fails, and the claims in the namespace of the failed release survive. | Test |
| FR-161-AC-5 | After a complete halt the claims in the halted namespaces are deleted, released volumes of those namespaces have no claim reference, and volumes of other namespaces are unchanged. A deleted claim that a release recorded and another owner replaced is reported as deleted and not as kept. | Test |
| FR-161-AC-6 | `ix down` and `ix local halt` give the same result and the same effects for the same arguments. | Test |
| FR-161-AC-7 | A service that `up --namespace` deployed is halted with the same `--namespace` and not without it. With `--namespace`, an uncataloged name and an `oci://` selection halt their release. Without it, they are refused before cluster access. | Test |
| FR-161-AC-8 | A selected name whose recorded revision has another chart is reported as failed. Its objects, its revisions and the claims of its namespace survive. | Test |
| FR-161-AC-9 | An interruption during a complete halt keeps every claim that was not yet deleted, also in the namespace of a release that was removed before. | Test |

## Dependencies

- [Request gate](./FR-160-gate-helm-api-requests.md)
- [Baseline complete halt](./FR-035-halt-all-image-mode.md)
