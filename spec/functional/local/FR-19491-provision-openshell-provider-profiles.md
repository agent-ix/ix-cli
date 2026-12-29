---
id: FR-19491
title: "Provision OpenShell provider profiles"
type: FR
---

# Provision OpenShell provider profiles

## Description

The OpenShell install runbook SHALL specify how an operator imports the five
reviewed provider definitions into an explicitly selected gateway workspace.

## Behavior

The operator can provision the gateway with an ix-managed deployment or an
authorized direct Helm installation. Provider import uses the authenticated
OpenShell CLI in either case.

For an ix-managed installation, IX admits the stock OpenShell 0.1.9
`openshell-peer` and `openshell-sandbox` Role and RoleBinding pairs only for
the verified packaged `openshell/openshell` module release selected by the
administrator's machine policy. That policy pins the module, chart, defaults
and effective settings. The operation refuses a mutable site layer. IX compares each
object's effective namespace, name, rules, and binding to the gateway service
account against the pinned profile. The chart can supply the entire profile
or leave RBAC to an administrator. IX refuses partial or changed profiles,
other RBAC objects, and foreign namespaces. An administrator supplies the
Agent Sandbox controller, cluster-scoped roles, and gateway PKI separately.
IX classifies the exact objects in a recorded revision to remove the release
under its existing ownership and conditional-write rules.

The definitions fix the credential names, executable paths, hosts, request
paths, and allowed operations. The operator imports the definitions through
OpenShell and verifies the active workspace definitions before registering any
login. The operator resolves an existing definition that differs from the
reviewed copy through an explicitly approved profile update.

The Kubernetes procedure uses the default gateway database on a persistent
volume and the chart-managed credential storage key. The operator verifies
stored provider metadata and the profile policy through the same gateway after
restart and upgrade. Before retiring the release, the operator revokes upstream
credentials, detaches and deletes the owned provider instances, and removes the
owned definitions. Release retirement includes the dedicated retained storage
and key, subject to the operator's retention decision.

## Acceptance Criteria

| ID | Criteria | Verification |
| --- | --- | --- |
| FR-19491-AC-1 | The bundle contains the reviewed GitHub, Linear, Notion, Codex, and Claude definitions. The pinned OpenShell CLI imports them into the named workspace and their exported definitions match the reviewed routes and binaries. The bundle, chart, values, and install commands carry no login value. | Demonstration |
| FR-19491-AC-2 | A disposable gateway retains a synthetic provider and its effective profile policy through a gateway restart and a same-release chart upgrade. A sandbox using that provider succeeds on an allowed request and fails on a prohibited request after each transition. | Demonstration |
| FR-19491-AC-3 | Detaching and deleting the disposable provider makes its credential unusable from the sandbox. Owned profile and release removal leaves no usable login in the retired gateway. | Demonstration |
| FR-19491-AC-4 | The administrator-pinned OpenShell 0.1.9 profile renders and applies its exact namespaced RBAC pairs through guarded Helm. Exact release removal removes those pairs. An unmanaged profile, unapproved values, different package, changed rule or subject, partial profile, other RBAC object, or foreign scope is refused before writes. | Test |
| FR-19491-AC-5 | A cluster-backed preview of the verified OpenShell module renders with the selected cluster's served Agent Sandbox API. If neither supported Sandbox kind can be observed, preview and apply report the missing prerequisite without exposing chart or credential values. | Test |

## Dependencies

- [OpenShell gateway setup on Kubernetes](https://docs.nvidia.com/openshell/v0.1.9/kubernetes/setup)
