---
id: FR-106
title: "Resolve source deployment inputs"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-105"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-030"
    type: derives_from
---

# Resolve source deployment inputs

## Description

When the operator selects source mode, IX shall resolve the selected checkouts
and charts under the admitted local source root.

## Behavior

A source app at `<root>/<app>/helm/<app>/Chart.yaml` has separate child Helm
releases, identified by the app chart's dependencies. Use each child's existing
standalone `<root>/<child>/helm` checkout first. If the standalone checkout is
absent, use `<root>/<app>/helm/<child>`. A broken existing standalone checkout
is an error. A source service uses `<root>/<service>/helm`. Apply tag predicates
to selected services using their own annotations. Include-tag requires a match
and exclude-tag rejects a match. Preserve an empty matched-set diagnostic.

Use the explicit namespace override for every selected source release,
including standalone services and app children. If no override is set, use
each chart's declared namespace or `apps` if it is absent. Bind each release
key, per-child Secret destinations, workload observations and restart requests
to that effective namespace. Refuse an inconsistent rendered workload target
before any deployment effect. An authorized cross-namespace Secret read uses
its exact declared source reference and grants no additional write scope.

Bind the chart, ordered values and selected build inputs to a captured local
revision with verified content identity. An explicitly selected development
checkout may contain local edits. Path validation covers chart and dependency
paths, values, secret declarations, executable source inputs and symlinks. IX
uses exact staged inputs or refuses a change before the corresponding effect.
Refresh dependency bytes in private staging and use the validated result for
render and install. A missing vendored dependency requests resolution.
`--refresh` requests resolution even when dependencies are vendored. A request
that requires remote resolution cannot proceed offline.

Capture a chart once and derive its release key, tags, values, dependencies,
credential contract and build decision from that capture. Later edits to the
checkout cannot change a prepared release.

Resolve dependencies into the private capture with an invocation-owned registry
login store and repository configuration that hold no host credential. Admit
only `https://` and `oci://` repositories without embedded user information.
Accept the result only when every declared dependency is present under its
declared name, then capture the resolved chart again before rendering. A plan
report names the unresolved prerequisite without resolving it.

When a source checkout declares both `make build` and `make kind-load`, schedule
the existing build and load phases against the captured source and verified Docker
and kind target. When it declares neither or only one, skip the pair. Refuse a
build or load that cannot honor the exact bound target and establish the
per-node evidence required for [recovery](./FR-110-reconcile-deployment-retries.md).
A load recipe selects the bound target when each of its commands is one
`kind load` whose only `--name` value is `$(IX_KIND_CLUSTER_NAME)`, with no shell
operator or substitution. Any other recipe, including one that reads the current
kube context, is unbound. A preview names that missing prerequisite and an apply
refuses the whole plan before its preflight.
After a successful source Helm upgrade or a change of the exact loaded image,
restart matching Deployments, StatefulSets and DaemonSets when the observed
workload still requires a restart for that revision and image combination.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-106-AC-1 | A source app with standalone and embedded children chooses the standalone when present, applies each child's tag filters, and emits independent child release actions in dependency order. A broken standalone chart, escaping path or symlink, or changed captured input returns a typed refusal before its affected effect. | Test |
| FR-106-AC-2 | With all dependencies vendored, ordinary source mode skips dependency updates. Missing dependencies or online `--refresh` stage resolved bytes before Helm apply. Offline requirements needing remote resolution fail before a remote or mutating call. | Test |
| FR-106-AC-3 | A fixture with both make targets records build before load, load before Helm, and an exact target-bound restart for each matched supported workload after upgrade. A Makefile whose load target would fall back to another cluster is refused with no build, load or Helm mutation. A source without both targets skips the pair. | Test |
| FR-106-AC-4 | A standalone service declared in `apps` and an app child declared in `auth` both select `preview` with `--namespace preview`. Their planned release keys, Secret writes, observations and restarts use `preview` only. A same-named sentinel in each original namespace has no effects. A child that explicitly renders into `auth` causes whole-plan refusal before mutation. | Test |

## Dependencies

- [Typed deployment plan](./FR-105-typed-deployment-plan.md)
- [Source dependency refresh and rollout restart](./FR-030-up-refresh.md)
