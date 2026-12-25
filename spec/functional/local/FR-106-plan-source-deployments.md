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

A declared dependency is present when `charts/<name>/` exists, or when a
package in `charts/` names that chart in its own metadata and carries a version
that satisfies the declared version or range. An unreadable package is an input
failure.

Resolve dependencies into the private capture with an invocation-owned registry
login store and repository configuration that hold no host credential. Helm
looks for a `docker-credential-*` helper on `PATH` when its login store has no
entry. IX therefore writes the store before every Helm call, with one entry for
a reserved host that no chart can select. Admit only `https://` and `oci://`
repositories without embedded user information. Accept the result only when
every declared dependency is present, then capture the resolved chart again
before rendering. A plan report names the unresolved prerequisite without
resolving it.

The chart identity covers every staged file. In the chart's own `Chart.lock` it
leaves out the `generated` time, which Helm writes anew on each resolution. Two
resolutions that supply the same bytes have the same intent.

When a source checkout declares both `make build` and `make kind-load`, schedule
the existing build and load phases against the captured source and verified Docker
and kind target. When it declares neither or only one, skip the pair. Refuse a
build or load that cannot honor the exact bound target and establish the
per-node evidence required for [recovery](./FR-110-reconcile-deployment-retries.md).
A load recipe selects the bound target only when IX can prove all of these from
the captured Makefile:

- One rule defines `kind-load`. Its header names no other target, no inline
  recipe, no assignment and no prerequisite except `build`.
- Each command in the whole recipe is `kind load docker-image` or
  `kind load image-archive`, with images and one `--name $(IX_KIND_CLUSTER_NAME)`
  as its only arguments. Blank lines and comments do not end a recipe. A
  conditional inside it is not proven.
- Each image is literal text or a reference to a variable whose every assignment
  is one literal word, or a reference of the same kind.
- The Makefile assigns `IX_KIND_CLUSTER_NAME` only with `?=`, so the value that IX
  supplies always wins.
- The Makefile has no `include`, `eval`, `define` or recipe prefix change, no
  target or variable with a computed name, and no other line outside a recipe that
  contains a reference, except a conditional.

A line that starts with a tab is a command only while a rule is certainly open.
Otherwise Make reads it as Makefile syntax, and these rules apply to it. An
assignment closes a rule. A line that starts with a Make directive, such as
`vpath`, `export` or `include`, never opens a rule, even when it contains a
colon. A rule that opens inside a conditional branch is not certainly open after
that branch.

After a proven build, IX itself saves the named images once and loads that
archive with one `kind load image-archive` command per bound node that needs it.
It compares the configuration digest of each image with the identity that the
runtime of each node reports. A Docker image store can name an image by its
manifest, so the digest comes from the saved archive when the identities differ. It never
runs `make kind-load`. `make build` runs in the selected checkout with the bound
Docker socket. IX names the captured file with `-f Makefile`, because Make would
prefer another default file name, and it removes `MAKEFILES`, `MAKEFLAGS`,
`GNUMAKEFLAGS` and `MFLAGS` from the environment, because they add Makefiles and
options. IX refuses the release when the Makefile changed since its capture. A recipe that loads an image archive has no comparable identity and is
unavailable for apply.

Any other recipe is unbound, including one that reads the current kube context.
A preview names that missing prerequisite and an apply refuses the whole plan
before its preflight.
After a successful source Helm upgrade or a change of the exact loaded image,
restart matching Deployments, StatefulSets and DaemonSets when the observed
workload still requires a restart for that revision and image combination.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-106-AC-1 | A source app with standalone and embedded children chooses the standalone when present, applies each child's tag filters, and emits independent child release actions in dependency order. A broken standalone chart, escaping path or symlink, or changed captured input returns a typed refusal before its affected effect. | Test |
| FR-106-AC-2 | With all dependencies vendored, ordinary source mode skips dependency updates. Missing dependencies or online `--refresh` stage resolved bytes before Helm apply. Offline requirements needing remote resolution fail before a remote or mutating call. A packaged dependency satisfies a declared version range, and a package with another name or version does not. Two resolutions of the same inputs have equal intent. | Test |
| FR-106-AC-3 | A fixture with both make targets records build before load, load before Helm, and an exact target-bound restart for each matched supported workload after upgrade. A Makefile whose load target would fall back to another cluster, or whose binding is not proven by the rules above, is refused with no build, load or Helm mutation. This includes a tab-indented `include` that follows a `vpath` or `export` line with a colon. A source without both targets skips the pair. The build reads only the captured Makefile, also with a `GNUmakefile` in the checkout and with inherited Make variables. | Test |
| FR-106-AC-4 | A standalone service declared in `apps` and an app child declared in `auth` both select `preview` with `--namespace preview`. Their planned release keys, Secret writes, observations and restarts use `preview` only. A same-named sentinel in each original namespace has no effects. A child that explicitly renders into `auth` causes whole-plan refusal before mutation. | Test |
| FR-106-AC-5 | With a credential helper on `PATH` and a chart that needs a remote dependency, resolution never starts the helper and sends no host credential to the registry. A dependency repository that is not `https://` or `oci://`, or that embeds user information, is refused before Helm starts. | Test |

## Dependencies

- [Typed deployment plan](./FR-105-typed-deployment-plan.md)
- [Source dependency refresh and rollout restart](./FR-030-up-refresh.md)
