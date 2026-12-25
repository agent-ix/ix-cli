---
id: FR-124
title: "Remove only the selected cloudflared installation"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-038"
    type: requires
---
# FR-124: Remove only the selected cloudflared installation

## Description

When `ix tunnel down` is invoked, the controller SHALL remove only the verified target's cloudflared installation.

## Behavior

Resolve authoritative Helm absence separately from denied or unavailable observation. Before uninstall, durably record `ConnectorCleanup` for any eligible chart-external credential. The marker binds the verified cluster, connector release and the exact native Secret identity and resource version. If marker publication fails, stop before uninstall. A fresh invocation seeing release absence resumes any matching marker. Release absence without a marker succeeds without searching for credentials to delete.

After confirmed release absence, require provider-enforced exclusion of new consumers from the final reference check through deletion. Delete only with preconditions on both the recorded Secret identity and version. Retain the credential and marker with a deferred cleanup result if the fence or required preconditions are unavailable, ownership or version changed, or a consumer remains. Clear the marker after confirmed absence of the original credential. Kubernetes offers no exclusion of new Secret consumers, so the production distribution always retains the credential and reports the deferral. A later up reuses the retained credential and withdraws the marker. A provider-managed or shared Secret is ineligible for automatic deletion. Keep application exposure intent, application releases, ingress rules and LAN settings so a later up can reconcile them.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-124-AC-1 | Confirmed release absence succeeds without uninstall. A denied or malformed read does not imply absence and makes zero destructive calls. | Test |
| FR-124-AC-2 | A removal affects only `platform/cloudflared` and its independently verified, unreferenced and fenced native credential. Application ingress, intent and a same-name sentinel cluster stay unchanged. Failure to persist the marker causes zero uninstall calls. | Test |
| FR-124-AC-3 | After interruption with Helm already removed, a fresh down resumes the exact durable marker, issues zero uninstall calls and leaves other Secrets untouched. Confirmed release absence with no marker issues zero credential deletion calls. | Test |
| FR-124-AC-4 | A new consumer racing deletion is either excluded by the provider or causes deferred cleanup with the Secret and marker retained. An unsupported fence, surviving consumer, replacement Secret or version change also retains the credential. | Test |

## Dependencies

- [FR-038](./FR-038-cloudflare-tunnel-exposure.md) supplies the existing local contract.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.
