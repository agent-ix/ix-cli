---
type: index
title: "Local"
description: "Index of artifacts in this directory."
---
# Local

## Retired workspace contracts

Under [FR-206](../host/FR-206-retire-typescript-packages.md), the following source-level checks
apply only to the [pinned baseline](../../../docs/compatibility.md). Keep the
original process diagrams and criterion IDs for the replay. The native contracts
below own the behavior. See the [disposition record](../../../plan/age-2382-retire-typescript.md)
for the reasons.

| Requirement | Disposition |
|---|---|
| FR-005-AC-7 | Moved to FR-048. Withdraw the npm import check because Rust renders through ix-ui. FR-066 and FR-067 own bootstrap. |
| FR-030-AC-1, AC-6 | Moved to FR-106 and FR-107. The parsed flag and plan replace checks of oclif declarations and file paths. |
| FR-030-AC-7 | Moved to FR-106-AC-3, FR-110-AC-3 and FR-110-AC-5. A Deployment, DaemonSet and StatefulSet still restart. Withdraw the restart of every workload with a `part-of` label because the native host restarts only a verified workload that still needs it. |
| FR-031-AC-3, AC-6, AC-15 and AC-16 | Moved to FR-107, FR-111 and FR-162. Withdraw the class, prop and hook names because the operator sees the rendered deployment and ingress. |
| FR-032-AC-1, AC-6 | Moved to FR-107 and FR-113. Withdraw the npm helper signature and file boundary because the contract covers registry credentials and their effect. |
| FR-033-AC-1 through AC-4 | Moved to FR-107 and FR-113. Withdraw the export, import and constant checks because the native plan reads the fetched chart before admission. |
| FR-034-AC-1, AC-2 | FR-048 and FR-162-AC-5/11 own the native report and versions. Withdraw the npm Listing methods and exact title-based layout. |
| FR-034-AC-3, AC-4 | FR-091-AC-3/4 owns the previous snapshot, organization isolation and comparison by full repository. Withdraw the loader names and chart-name-only identity. |
| FR-034-AC-5, AC-6 | FR-162-AC-5 owns an unchanged catalog and failure retention. FR-091-AC-3 preserves the old snapshot. Withdraw success and error callbacks and JavaScript rethrow because the Rust command reports an outcome. |
| FR-035-AC-8 | Moved to FR-161. Withdraw the TypeScript catch block check because the typed result controls diagnostics and status. |
| FR-036 | Moved to FR-068. Withdraw oclif registration because FR-050 owns the native registry. |
| [FR-046, site values](./FR-046-site-values-per-app.md), AC-2 through AC-5 | Moved to FR-108-AC-1. It owns the values order, the `global` and child projections and an absent site file for source and image releases. The original Helm argument checks were Vitest cases. AC-1, AC-6 and AC-7 stay in force. The other FR-046, in [auth](./auth.md), is not meant here. |
| FR-066 through FR-071 | Retain pinned npm path citations as compatibility references. The native behaviors are still required. |

## Contents

* [FR-001: Migrated Command Set from ix-local-cli](./FR-001-migrated-commands.md)
* [FR-002: Startup display and phase order](./FR-002-phase-table-integration.md)
* [FR-003: Concurrent Service Startup with Rate-Control Pools](./FR-003-concurrent-startup.md)
* [FR-004: ix local cluster Subcommand Group (up / down / status)](./FR-004-cluster-subcommand-group.md)
* [FR-005: Cluster Bring-Up — Init + Compute Effective Set + Deploy](./FR-005-cluster-up.md)
* [FR-006: Cluster Teardown with Confirmation Guard](./FR-006-cluster-down.md)
* [FR-007: Read-Only Cluster Health Summary (Nodes + Pods)](./FR-007-cluster-status.md)
* [FR-008: ix-core Tag Convention for Default Service Set](./FR-008-ix-core-tag-convention.md)
* [FR-009: ClusterConfig — Default Service Set from ~/.ix/config.yaml](./FR-009-cluster-default-configuration.md)
* [FR-030: ix up --refresh — Force Helm Dependency Re-Resolution](./FR-030-up-refresh.md)
* [FR-031: Umbrella App Install — Single Helm Release per App, Per-Subchart Watchers](./FR-031-umbrella-install.md)
* [FR-032: ghcr-creds Auto-Provisioning per Install Namespace](./FR-032-ghcr-creds-autoprovision.md)
* [FR-033: Image-Mode Secrets Contract Loaded from Published Chart Package](./FR-033-image-mode-secrets-from-chart.md)
* [FR-034: ix local refresh — Per-Chart Diff Output](./FR-034-refresh-changed-output.md)
* [FR-035: halt all (Image Mode) — Enumerate, List, Confirm, Uninstall](./FR-035-halt-all-image-mode.md)
* [FR-036: Cluster Stop / Start — Docker-Level Pause and Resume of Kind Nodes](./FR-036-cluster-stop-start.md)
* [FR-037: Multi-Host Ingress Config — domain.hosts + extraBaseDomains Fanout](./FR-037-multi-host-ingress-config.md)
* [FR-038: Cloudflare Tunnel Exposure — shared cloudflared + per-app expose/unexpose](./FR-038-cloudflare-tunnel-exposure.md)
* [FR-039: Auth Client Audience Allowlist Rendering](./FR-039-auth-client-audience-allowlist.md)
* [FR-040: ix local auth accept-invite — Headless invite acceptance](./FR-040-auth-accept-invite.md)
* [FR-041: ix local auth rotate-password — Headless must_rotate flow](./FR-041-auth-rotate-password.md)
* [FR-042: ix local auth tenant — Tenant membership CRUD](./FR-042-auth-tenant.md)
* [FR-043: ix local auth create-user — One-shot user creation](./FR-043-auth-create-user.md)
* [FR-044: ix local auth kubeconfig issue — Emit operator-scoped kubeconfig](./FR-044-auth-kubeconfig-issue.md)
* [FR-045: ix local auth kubeconfig rotate — Invalidate and reissue SA token](./FR-045-auth-kubeconfig-rotate.md)
* [FR-046: Operator Site Values — Optional Per-App Values File Applied by ix local up](./FR-046-site-values-per-app.md)
* [FR-053 Local cluster targeting, bootstrap and recovery](./FR-053-cluster-lifecycle.md)
* [FR-054 Deployment discovery, planning and execution](./FR-054-deployment-planning-and-recovery.md)
* [FR-055 Local identity and ingress reconciliation](./FR-055-identity-and-tunnel-reconciliation.md)
* [FR-065 Bind local cluster operations to one verified target](./FR-065-cluster-target-authority.md)
* [FR-066 Converge the selected kind cluster infrastructure](./FR-066-cluster-infrastructure-bootstrap.md)
* [FR-067 Select default releases and gate administrator bootstrap](./FR-067-cluster-default-services-and-admin.md)
* [FR-068 Pause and resume the selected kind nodes](./FR-068-cluster-node-power.md)
* [FR-069 Authorize deletion of exactly the selected kind cluster](./FR-069-cluster-teardown-authority.md)
* [FR-070 Reconcile the selected cluster's wildcard TLS certificates](./FR-070-cluster-certificate-refresh.md)
* [FR-071 Observe the selected cluster's health without mutation](./FR-071-cluster-health-observation.md)
* [FR-091 Discover and cache GHCR chart metadata](./FR-091-ghcr-deployable-discovery.md)
* [FR-092 Select discovered servers by provider identity](./FR-092-select-discovered-servers.md)
* [FR-095 Bind local identity operations to the selected authority](./FR-095-bind-local-identity-authority.md)
* [FR-096 Seed the local administrator after identity readiness](./FR-096-seed-local-identity-after-readiness.md)
* [FR-097 Recover the local administrator through explicit pod execution](./FR-097-recover-the-local-administrator.md)
* [FR-098 Issue and revoke local user invitations](./FR-098-invite-and-revoke-local-users.md)
* [FR-099 Claim invitations and create local users in the selected tenant](./FR-099-claim-or-create-local-users.md)
* [FR-100 Reset non-admin passwords and complete forced password rotation](./FR-100-reset-and-rotate-local-user-passwords.md)
* [FR-101 Administer local tenant membership with scoped authority](./FR-101-administer-local-tenant-membership.md)
* [FR-102 Issue an owner-only target-bound operator kubeconfig](./FR-102-issue-target-bound-operator-kubeconfig.md)
* [FR-103 Reconcile identity settings and their credential references](./FR-103-reconcile-local-identity-configuration.md)
* [FR-104 Protect identity credentials at process and terminal boundaries](./FR-104-protect-local-identity-secret-io.md)
* [FR-150 Verify the scoped operator Kubernetes profile](./FR-150-verify-operator-kubernetes-profile.md)
* [FR-151 Exchange the operator identity for one scoped tenant grant](./FR-151-exchange-scoped-operator-grant.md)
* [FR-152 Admit a scoped identity provider by contract version](./FR-152-admit-scoped-identity-provider.md)
* [FR-105 Bind a typed local deployment plan](./FR-105-typed-deployment-plan.md)
* [FR-106 Resolve source deployment inputs](./FR-106-plan-source-deployments.md)
* [FR-107 Resolve image deployment inputs](./FR-107-plan-image-deployments.md)
* [FR-108 Resolve deployment values and overrides](./FR-108-resolve-deployment-values.md)
* [FR-109 Serialize and reobserve deployment targets](./FR-109-serialize-deployment-apply.md)
* [FR-110 Reconcile deployment retries from observed state](./FR-110-reconcile-deployment-retries.md)
* [FR-111 Report partial deployment outcomes](./FR-111-report-partial-deployments.md)
* [FR-112 Admit Helm deployment effects before mutation](./FR-112-admit-deployment-effects.md)
* [FR-113 Preflight deployment credential requirements](./FR-113-preflight-deployment-credentials.md)
* [FR-114 Preview deployments without applying effects](./FR-114-preview-deployment-without-effects.md)
* [FR-160 Gate the Kubernetes requests of a Helm invocation](./FR-160-gate-helm-api-requests.md)
* [FR-161 Halt selected local releases](./FR-161-halt-local-releases.md)
* [FR-162 Present local deployment progress, inventory and catalog changes](./FR-162-present-local-operations.md)
* [FR-163 Provide local operations to granted modules](./FR-163-provide-local-operations.md)
* [FR-120 Project multi-host LAN ingress and wildcard trust](./FR-120-project-multi-host-lan-ingress.md)
* [FR-121 Read and change the tunnel base domain](./FR-121-configure-tunnel-domain.md)
* [FR-122 Admit Cloudflare and registry credentials before tunnel work](./FR-122-admit-tunnel-credentials.md)
* [FR-123 Reconcile the verified cloudflared workload](./FR-123-reconcile-cloudflared-workload.md)
* [FR-124 Remove only the selected cloudflared installation](./FR-124-stop-selected-tunnel.md)
* [FR-125 Observe cloudflared status and effective tunnel hosts](./FR-125-observe-tunnel-status.md)
* [FR-126 Bind tunnel intent to one exact release](./FR-126-bind-tunnel-intent-to-release.md)
* [FR-127 Apply only the selected entry's tunnel exposure](./FR-127-apply-verified-exposure.md)
* [FR-128 Durably remove the owned tunnel exposure](./FR-128-remove-tunnel-exposure-durably.md)
* [FR-129 Reconcile tunnel intent during restart and deployment](./FR-129-reconcile-tunnel-on-restart-and-deploy.md)
* [FR-181 Plan installed profiles and bundles](./FR-181-plan-installed-profiles.md)
* [FR-183 Admit tunnel changes from an approved routing profile](./FR-183-admit-tunnel-from-approved-profile.md)
* [FR-184 Choose the host ports of each local cluster](./FR-184-cluster-host-ports.md)
* [FR-185 Run a command in a throwaway local environment](./FR-185-throwaway-environment.md)
* [FR-190 Report the apps of the local cluster as JSON](./FR-190-local-inventory-report.md)
* [FR-209 Report the state of the selected cluster](./FR-209-report-cluster-state.md)
* [FR-210 Report the state of each local release](./FR-210-report-release-state.md)
* [FR-211 Resolve the identity bootstrap state before a write](./FR-211-resolve-identity-bootstrap-state.md)
* [FR-212 Report recorded exposures that are not proven](./FR-212-report-unproven-exposures.md)
* [FR-215 Admit the scoped operator objects of the auth chart](./FR-215-admit-scoped-operator-chart-objects.md)
* [auth: ix local auth — Command Suite & Namespace Contract](./auth.md)
