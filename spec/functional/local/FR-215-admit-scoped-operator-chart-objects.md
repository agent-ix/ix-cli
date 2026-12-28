---
id: FR-215
title: "Admit the scoped operator objects of the auth chart"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-112"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-150"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-151"
    type: requires
---

# Admit the scoped operator objects of the auth chart

## Description

When the `auth` release renders the `ix-operator/1` profile, IX shall admit exactly the objects of that profile beside the workload namespace of the release.

## Behavior

This is the specific local deployment capability that [FR-112](./FR-112-admit-deployment-effects.md) requires for an additional namespace and for a cluster-scoped object. It belongs only to the release `auth` in the namespace `auth`. A release of an installed module never holds it, also under that name. The chart must also meet the chart rule of [FR-217](./FR-217-admit-shared-objects-of-default-charts.md).

The capability is this closed set of objects:

| Scope | Object | Authority |
|---|---|---|
| `system` | ServiceAccount `ix-cli-admin` | None |
| `system` | Secret `ix-cli-admin-token` | Type `kubernetes.io/service-account-token` for `ix-cli-admin`, without data |
| `system` | Role and RoleBinding `ix-cli-operator-token` | The `serviceaccounts/token` rule of [FR-150](./FR-150-verify-operator-kubernetes-profile.md), bound to `system/ix-cli-admin` |
| `auth` | Role and RoleBinding `ix-cli-operator-proxy` | The two `services/proxy` rules of FR-150, bound to `system/ix-cli-admin` |
| `auth` | ServiceAccount `auth-service-operator-exchange` | Mounts its token |
| Cluster | ClusterRole and ClusterRoleBinding `auth-service-operator-234d8e2970ba` | `create` on `tokenreviews` in `authentication.k8s.io`, bound to `auth/auth-service-operator-exchange` |

The suffix of the cluster-scoped name is the first 12 hexadecimal digits of the SHA-256 digest of `auth/auth`, the namespace and name of the release.

IX shall compare every top-level field of such an object except its identity and metadata. The order of a list has no meaning in this comparison. The metadata holds only the name, the namespace of a namespaced object, and optional labels and annotations below `app.kubernetes.io/` or `agent-ix.org/`. The token Secret also carries the annotation that names its ServiceAccount. An object of the profile is therefore never a Helm hook, never survives a halt through a resource policy and never joins an aggregated ClusterRole.

If a listed object differs, then IX shall refuse the plan. If a render contains some objects of the profile but not all of them, then IX shall refuse the plan. Every other Role, RoleBinding, ClusterRole, ClusterRoleBinding and foreign namespace stays refused. Each refusal leaves the cluster without a write.

The admitted objects follow the same ownership, precondition, prune, request and halt rules as every other object of the release. When an admitted namespace is absent, IX shall create it ahead of the Helm command.

IX admits the profile by these objects and not by a chart version. A chart with the earlier pod exec role is refused. A chart that renders a Kyverno `ClusterPolicy` is refused too: that policy guarded only the pod exec role, and the identity chart no longer ships either of them. Admission of the chart does not enable a sign-in route: the routine routes still require the contract reply of [FR-152](./FR-152-admit-scoped-identity-provider.md).

### Replace a release with the earlier pod exec role

An `auth` release can record the earlier Role `auth/identity-admin-exec` and RoleBinding `auth/ix-cli-admin-exec`. The Role names its pods with a pattern, which RBAC treats as a literal name, so it matches no pod and grants no access. IX reads the objects of a release from its deployed Helm revision, so it shall refuse to upgrade or halt such a release. The refusal stays after a manual deletion of the two objects, because the revision still names them.

The supported route is one upgrade with Helm itself, under an elevated context:

1. Upgrade the release `auth` in the namespace `auth` to a chart, with values that render the complete profile. A chart can leave the profile off by default, and Helm then also removes the operator ServiceAccount. Keep the release. Helm removes the two earlier objects and adds the profile.
2. Repeat a failed upgrade with Helm until the new revision is deployed. Until then the older revision decides.
3. Restart `deployment/identity` in `auth`. The upgrade enables the operator contract in a ConfigMap, which a running pod does not read again. Until the restart the operator exchange answers 503.
4. Replace the operator ServiceAccount with [`ix local auth kubeconfig rotate`](./FR-045-auth-kubeconfig-rotate.md), because the ServiceAccount and its earlier tokens survive the upgrade.
5. Apply the same chart and values with `ix local up auth`. Helm creates none of the keys that the chart declares in `ix-local.secrets.yaml`, and this step adds the missing ones under [FR-113](./FR-113-preflight-deployment-credentials.md). A Secret without the owner annotation of the release is refused, and the message names the annotation to set.

When the deployed revision renders the complete profile, IX shall upgrade and halt the release as usual, also when an older revision names the earlier objects. IX has no admission for the earlier role and does not convert the release.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-215-AC-1 | The release `auth/auth` with the complete profile installs every listed object under its exact scope through the gated Helm path. A second apply makes no write. A halt removes every listed object. | Test |
| FR-215-AC-2 | A listed object with an added or changed rule, subject, role reference, Secret type, Secret data, hook, resource policy or aggregation label refuses the plan with zero writes. | Test |
| FR-215-AC-3 | A render without any one listed object, and with the others, refuses the plan with zero writes. | Test |
| FR-215-AC-4 | The complete profile under another release name or namespace, and under a module release named `auth/auth`, is refused. A chart that fails the chart rule of FR-217 is refused. An unlisted Role, ClusterRole or `system` object in the release `auth/auth` is refused. The earlier pod exec role is refused. | Test |
| FR-215-AC-5 | An existing listed object that another owner created survives, and the plan makes zero writes. | Test |
| FR-215-AC-6 | With a deployed revision that records the earlier pod exec role, an apply of the complete profile and a halt are each refused with zero writes, also after the Role is deleted. After Helm deploys a revision with the complete profile, an apply and a halt succeed. | Test |

## Dependencies

- [Deployment effects](./FR-112-admit-deployment-effects.md) define the general admission and ownership rules.
- [Helm request gate](./FR-160-gate-helm-api-requests.md) applies the admission to each request.
- [Operator profile](./FR-150-verify-operator-kubernetes-profile.md) verifies the resulting rights at issuance.
- [Kubeconfig rotation](./FR-045-auth-kubeconfig-rotate.md) ends the upgrade route.
- [ADR-003](../../architecture/ADR-003-scoped-operator-identity.md) records the transport and the separation.
