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
declared namespace. Resolve an app to its umbrella release and to the older
separate releases of its children in the namespace of the umbrella. Read the
children from the verified chart package. When that package cannot be read, warn
and halt the umbrella release alone. Use the recorded chart catalog at any age,
and read the registry only when no valid catalog is recorded. In source mode use
the selected checkouts, dependents first. Source mode needs explicit names,
because no checkout defines a complete selection. Use each release and namespace once. Order a complete halt by
namespace so that application releases stop before identity and platform
releases.

Before a complete halt, list every selected release and ask for confirmation
with the default answer no. A refused or canceled confirmation ends the command
with success and without an effect. `--yes` replaces the confirmation. Without a
terminal and without `--yes`, refuse the complete halt before an effect. A halt
of named services needs no confirmation.

Hold the cluster mutation guard for the whole halt. Observe each release under
the guard. An absent release is complete and starts no Helm command. For another
release, admit deletion only for objects of its recorded revision that carry the
ownership evidence of this release. An object that belongs to another owner
survives and is reported. Run Helm uninstall through the
[request gate](./FR-160-gate-helm-api-requests.md) with its deletion hooks. A
release that an interrupted command left in a pending state may be halted. That
is the recovery path for a pending release.

A failed release does not stop the halt of the other selected releases. Report
every release as removed, absent or failed. A complete halt then deletes the
persistent volume claims in the namespaces of the removed or absent releases and
clears the claim reference of each released volume that a claim in one of these
namespaces used. Keep the claims of a namespace in which a release failed. Use
the observed UID and resource version for each of these writes.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-161-AC-1 | A named app halts its umbrella release and each older child release once. An absent release is reported as absent and starts no uninstall. `all` with a name, and a source halt without a name, are refused before cluster access. | Test |
| FR-161-AC-2 | A complete halt lists every release first. A refused confirmation and a missing terminal without `--yes` cause no effect. `--yes` starts the halt without a question. | Test |
| FR-161-AC-3 | Uninstall removes the owned objects and revision Secrets of the selected release. A foreign object with a recorded name, a sibling release and the cluster survive. | Test |
| FR-161-AC-4 | When one of two releases fails, the other release is removed, the report names both, the command fails, and the claims in the namespace of the failed release survive. | Test |
| FR-161-AC-5 | After a complete halt the claims in the halted namespaces are deleted, released volumes of those namespaces have no claim reference, and volumes of other namespaces are unchanged. | Test |
| FR-161-AC-6 | `ix down` and `ix local halt` give the same result and the same effects for the same arguments. | Test |

## Dependencies

- [Request gate](./FR-160-gate-helm-api-requests.md)
- [Baseline complete halt](./FR-035-halt-all-image-mode.md)
