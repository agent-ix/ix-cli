---
id: FR-160
title: "Gate the Kubernetes requests of a Helm invocation"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-109"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-112"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-110"
    type: requires
---

# Gate the Kubernetes requests of a Helm invocation

## Description

When IX runs a Helm command that can write, IX shall admit each Kubernetes
request of that command through an endpoint that the invocation owns.

## Behavior

Start one loopback endpoint for each Helm command. Give Helm an owner-only
kubeconfig that names only this endpoint with a random token of this invocation
as its base path. Kubernetes clients send user credentials only to a TLS server,
so a bearer token would not arrive. The kubeconfig holds no credential of the
real cluster. Refuse a request without that token. Only the endpoint uses the
verified cluster client. Keep the discovery cache of Helm in the private
directory of the kubeconfig, which ends with the command.
Stop the endpoint after Helm exited, before IX releases the cluster guard.

Admit these reads and refuse every other read:

- API version, discovery and OpenAPI documents.
- One object that the release renders or that its current revision contains.
- A list or watch in one namespace that a field selector limits to the name of
  such an object.
- A list or watch in one namespace without a selector, for a kind that the
  release has there. Helm 4 waits for hooks this way. Remove every object of
  another name from the answer.
- The revision Secrets of the selected release, by exact name or by a selector
  that names the release and Helm as the owner.

End an upstream watch after a few seconds. Helm opens the watch again from its
last version, so a stopped invocation never waits for a long read.

Admit these writes and refuse every other write:

- Create an object when its admitted step is a create. The payload equals the
  rendered object plus the ownership label and annotations of Helm. Helm reads
  the unquoted scalars of the render by the rules in
  [FR-108](./FR-108-resolve-deployment-values.md), so IX reads them the same way.
- Patch an object with a strategic merge patch when its admitted step is an
  update. Every value that the patch sets equals the value at that place in the
  rendered object. The patch removes only fields, list entries and keys that the
  rendered object does not contain.
- Delete an object when its admitted step is a prune or a failed hook cleanup.
- Delete a hook object that this invocation created, when its deletion policy
  matches its observed terminal state.
- Create, replace or delete revision Secrets of the selected release.

Read a revision Secret and its delete options in JSON or in the protobuf form of
a typed Kubernetes client. Refuse a protobuf message with an unknown field.
Forward each admitted write in JSON.

Refuse server-side apply. Tell a Helm version that supports it to use the
client-side form. Helm 4 has no such option for the hooks of an uninstall. Admit
that request only as the create of the complete rendered hook, and forward a
create. Refuse a Helm version other than 3 or 4 before the first
write of the plan.

Add the observed UID and resource version to each forwarded update and delete,
so that the API server refuses the write when the object changed. A controller
updates the `status` of a healthy object at any time, and that is not a change of
the admitted content. After a refused update or prune, read the object again. When
its UID and every field are equal to the observation except `status`,
`metadata.resourceVersion` and `metadata.managedFields`, forward the write with the
new version, at most five times. Otherwise the refusal stands. A failed hook is
admitted by its status, so its cleanup has no second attempt. Create with
the create verb only, so that the API server refuses an occupied name. Answer a
hook cleanup for a name that was observed absent with an absent result and
forward nothing. After a confirmed write, use the version from its reply for
the next admitted step of the same object.

Decode the first revision Secret of the command before it is forwarded. Its
release name, namespace, revision and complete rendered objects equal the
admitted release. Helm writes this Secret before every object of the chart, so
a template that rendered other content in the live cluster causes no object
write. A later replacement of a revision Secret may change only the recorded
state of the revision. Delete only revision Secrets that were observed before
the command started, unless the command uninstalls the release.

Answer a refused request with a Kubernetes status and forward nothing. When the
endpoint refused a write, report the release as failed even if Helm exits with
success.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-160-AC-1 | A request without the invocation token, an unlisted read, a write to an unlisted object, a server-side apply and a request outside the supported protocol each receive a refusal, and the upstream API receives nothing. The kubeconfig file is readable only by its owner and holds no upstream credential. | Test |
| FR-160-AC-2 | Install and upgrade commands of the supported Helm 3 and Helm 4 versions complete through the endpoint against a synthetic API with the same final objects. Each forwarded update and delete carries the UID and resource version of the observed object. | Test |
| FR-160-AC-3 | A patch that sets a value outside the rendered object, removes a rendered field, or replaces a rendered list with a subset is refused. A patch that only applies the rendered change is admitted. | Test |
| FR-160-AC-4 | An object that is replaced or changed after its observation keeps its new content. The API server refuses the forwarded write and the release is reported as failed. A name that another writer occupies after an absent observation stays unchanged. An update and a prune of an object of which only the status changed succeed. | Test |
| FR-160-AC-5 | A chart whose live render differs from the admitted render causes a refusal of the first revision Secret and no object write. A replacement of a revision Secret with other rendered objects is refused. | Test |
| FR-160-AC-6 | Cleanup of a hook name that was observed absent forwards nothing. A successful hook with a matching policy is deleted with the UID of its create. A hook replaced by another writer survives. | Test |
| FR-160-AC-7 | After Helm exits or is stopped, the endpoint accepts no connection and its threads ended before the cluster guard is released. | Test |
| FR-160-AC-8 | A list and a watch of a kind without a selector return the hook of the release and no other object of the namespace. The same read for a kind or namespace without a release object is refused. | Test |
| FR-160-AC-9 | A revision Secret in protobuf form is admitted and forwarded with equal content. A truncated message, an unknown field and another kind are refused. | Test |
| FR-160-AC-10 | On Windows, when the host cannot guarantee owner-only access to the temporary kubeconfig, any apply or halt operation that would start a guarded Helm command returns `deploy_unavailable` before a guarded Helm command starts and before the operation writes a namespace or Secret. The gate writes no temporary kubeconfig and sends no request to the Kubernetes API. | Test |
| FR-160-AC-11 | A rendered object with an unquoted `defaultMode: 0755`, `cpu: 1.0` or `immutable: yes` installs, and the same patch is admitted on upgrade. A payload with another mode is refused. | Test |

## Dependencies

- [Admitted deployment effects](./FR-112-admit-deployment-effects.md)
- [Target guard and re-observation](./FR-109-serialize-deployment-apply.md)
