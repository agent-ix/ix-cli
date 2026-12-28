---
id: FR-217
title: "Admit the shared objects of the default data and build charts"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-112"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-067"
    type: requires
---

# Admit the shared objects of the default data and build charts

## Description

When a release of the default data or build charts renders one of its listed shared objects, IX shall admit exactly that object beside the workload namespace of the release.

## Behavior

`ix local init` deploys the apps `data` and `build` by default ([FR-067](./FR-067-cluster-default-services-and-admin.md)). Both render objects outside their own namespace: the services in `auth` and `apps` read the password of PostgreSQL from a copy of its Secret, and the package proxies keep their storage in volumes of the node. This is the specific local deployment capability that [FR-112](./FR-112-admit-deployment-effects.md) requires for them. It belongs only to these releases in the namespace `platform`. A release of an installed module never holds it, also under such a name.

The release name alone does not grant the capability. The release holds it only with one of these charts:

- a registry chart of the organization `agent-ix`, unless the operator selected it anonymously as a public repository
- a chart from a source checkout that declares the name of the release as its own name

IX reads a recorded revision by the name of its release, so that a halt can remove the listed objects.

| Release | Object | Content |
|---|---|---|
| `data`, `postgres` | Secret `postgres-secret` in `auth` and in `apps` | Type `Opaque` with exactly the text keys `POSTGRES_USER`, `POSTGRES_PASSWORD` and `POSTGRES_DB` in `stringData` |
| `build`, `npm-proxy` | PersistentVolume `npm-storage-pv` | The node directory `/mnt/npm-storage` |
| `build`, `pypi-proxy` | PersistentVolume `pypi-storage-pv` | The node directory `/mnt/pypi-storage` |

A volume has the access mode `ReadWriteOnce`, the reclaim policy `Retain`, an empty storage class, a capacity of storage alone, and a `hostPath` of type `DirectoryOrCreate`. The operator chooses the amount of storage.

The metadata of such an object holds only the name, the namespace of a namespaced object, and optional labels and annotations below `app.kubernetes.io/` or `agent-ix.org/`. IX shall refuse the plan if a listed object differs. Every other foreign namespace and cluster-scoped object of these releases stays refused. Each refusal leaves the cluster without a write.

A release that renders only some of its listed objects is complete, because its values select the namespaces. The admitted objects follow the same ownership, precondition, prune, request and halt rules as every other object of the release. When an admitted namespace is absent, IX shall create it ahead of the Helm command.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-217-AC-1 | The releases `data`, `postgres`, `build`, `npm-proxy` and `pypi-proxy` in `platform` each install every object that the table lists for them under its exact scope through the gated Helm path. A second apply makes no write. A halt removes every listed object. | Test |
| FR-217-AC-2 | A listed Secret with another type, key or hook, and a listed volume with another path, path type, reclaim policy, access mode, storage class or source, each refuse the plan with zero writes. | Test |
| FR-217-AC-3 | The listed objects under another release name or namespace, under each release that the table does not list for them, and under a module release of the same name are refused. They are also refused from a registry chart of another organization, from an anonymous selection, and from a source chart with another name. An unlisted volume and a Secret in an unlisted namespace are refused. | Test |

## Dependencies

- [Deployment effects](./FR-112-admit-deployment-effects.md) define the general admission and ownership rules.
- [Default releases](./FR-067-cluster-default-services-and-admin.md) select the two apps.
- [Helm request gate](./FR-160-gate-helm-api-requests.md) applies the admission to each request.
