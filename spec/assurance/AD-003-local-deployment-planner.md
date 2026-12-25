---
id: AD-003
title: "Local deployment planner and Helm provider"
type: ArchitectureDescription
status: proposed
owner: "IX CLI local deployment"
system: "Agent IX CLI local deployment"
relationships:
  - target: "ix://agent-ix/ix-cli/spec/assurance/AD-001"
    type: references
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-105"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-106"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-107"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-108"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-109"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-110"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-111"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-112"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-113"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-114"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-160"
    type: realizes
---

# Local deployment planner and Helm provider

## System Boundary

[AGE-2351](https://linear.app/agent-ix/issue/AGE-2351) owns local deployment
planning, Helm chart preparation and application, and release-level recovery.
Cluster lifecycle and authority, catalog discovery and activation, source
repositories, credential storage, and tunnel intent each have existing owners.
AGE-2352 owns route composition, lifecycle presentation, readiness details and
halt. AGE-2354 owns tunnel intent and its release mutation. The planner consumes
their typed contracts and emits status or previews for the host to render.

## Views

| Boundary | Proposed interface and ownership |
|---|---|
| Selection | The host passes `ix_discovery::Chart` or `PinnedServer<L>` from AGE-2350 at `9a86b05`. Reuse `ChartPin`, `DeploymentMetadata`, `Namespace`, and provider identity. Source selection adds a validated checkout and captured input identity at the deployment boundary. Neither discovered chart metadata nor a server offer conveys verified chart bytes. `PinnedServer` retains its opaque receipt lease and has no chart field. The host must supply the exact admitted chart declaration or refuse the marketplace action. |
| Cluster authority | Use `ix_cluster::Target`, `Context`, and the supervised provider lifetime at AGE-2349 `8ad5eba`. `Context` already exposes the owner-only kubeconfig and verified context name. Request an opaque cluster-instance identity and a guarded execution entrypoint from `ix-cluster` because `Cluster::existing`, `context`, `lease` and `kube` are crate-private. The per-user guard uses daemon and kind target across config roots. A borrowed guard covers init or start-hook composition that already holds it. |
| Plan and apply | Keep `DeploymentPlan`, `ReleaseKey`, action prerequisites, applied outcomes and a redacted report projection in the local deployment owner. Construct the plan from typed inputs with validated paths, values, exact chart payload and effect scope. Keep immutable resources alive for apply. The CLI consumes the report type and never decodes the internal plan as authority. Keep declarations and the bounded chart bytes behind the concrete adapter. |
| Chart provider | Use a small typed adapter that prepares and renders one staged chart, observes one exact release, and invokes one scoped install or upgrade for a validated action. It translates ordered values files and string overrides to Helm and maps results to typed observations. Reuse the provider supervision and cancellation conventions of `ix_cluster::Executor`. Its current `Program` admits Docker, kind and kubectl. Add a narrow supervised Helm entrypoint in the owning boundary. A generic Helm command forwarding API would bypass locks, values validation and output policy. |
| Other providers | Use the host receipt authorization boundary and existing `ix_secrets::Declaration`, `Session` and `SecretValue` conventions. GHCR `RegistryCredentialLookup` from discovery belongs to its API client. The host may use the same credential source for a separately authorized artifact read or image pull Secret. Use typed Kubernetes observations and operations for Namespace, Secret, workload and failed hook Job effects under the bound context. |

The apply sequence is local input validation, exact candidate and chart
preparation, comprehensive render validation, guarded re-observation and
credential preflight, then each eligible action and its result observation.
Cold private chart acquisition may require a narrowly scoped read credential
after validation of every local input and current contribution authorization.
Helm never pulls a second copy during apply. Source dependencies are prepared
in private staging. An offline source plan either already has the required local
inputs, including the build image when applicable, or carries a missing
prerequisite. A Makefile without an enforceable offline contract cannot run in
offline mode. Raw provider responses are internal decoding input.

The first allowed deployment effect follows the whole-plan check of
determinable required credentials. If a prerequisite Secret is produced by
another planned release, the plan records that dependency and admits the
consumer only after observing the exact source. If receipt authority can change
between stages, check the current matching host grant at each new protected
operation start. Stage explicit chart passwords or tokens with protected input
and avoid passing deployment credential material into Helm rendering or values.

## Decisions

| Concern | Proposed decision and baseline evidence |
|---|---|
| Umbrella release and namespace | `runAppInstallPipeline` resolves the declared namespace for Helm, hook Jobs and ingress. `planImageModeUp` puts an override on the child bindings and pull Secrets only. The legacy CLI help says it applies to all installs. Keep the observed release identity. Permit an explicit split only when the validated render supports every affected child namespace. Refuse inconsistency before mutation. A new meaning that moves the umbrella release requires a separate operator migration decision. |
| Source namespace | `planSourceModeUp` applies the explicit namespace override to all resolved source installs after chart selection. Preserve that precedence for standalone services and app children. Use the effective namespace for the release, per-child credentials, workload observation and restart. Require rendered workloads to agree before effects. A Secret reference may read another namespace only under its separate source authority. |
| Umbrella children | `runUp` filters the expanded child rows and updates their displayed versions for `--latest`. `runAppInstallPipeline` still upgrades the same bundled umbrella tarball. Keep that boundary and distinguish advertised metadata from actual bundled versions. Render validates enabled dependencies, chart conditions and aliases. Derived workload identity and namespace limit the legacy `app.kubernetes.io/instance` query to the chart's rendered objects. Source can retain `app.kubernetes.io/part-of` observations with the same scope check. |
| Helm arguments and values | `buildHelmInstallArgs`, `buildUmbrellaInstallArgs` and `buildLocalHelmArgs` preserve `upgrade --install`, file precedence, string-valued overlays, mode-specific image tags and external readiness. Keep rollout observation outside Helm and automatic rollback disabled. Prepare an explicit namespace action for any required namespace. Admit Helm's implicit effects through the same mechanism as its direct writes. Restrict legacy `--take-ownership` to an explicitly admitted migration. |
| Dependencies and local builds | `resolveLocalInstalls` prefers standalone source children and derives sources from the app `Chart.yaml`. `shouldDependencyUpdate` probes vendored dependencies and `--refresh` forces reacquisition. Stage validated dependencies before mutation. Helm owns package dependency ordering and release rendering. The planner orders actual inter-release prerequisites and keeps declared order for ties. Local `filament-site` and `filament-docs` Makefiles use `kubectl config current-context` and can fall back to `platform`. Supply verified Docker and kubeconfig inputs, and require the build/load contract to select the bound target. The `ix-relay` chart demonstrates a declared namespace and a chart-local Secret contract. These local reads establish inputs for fixtures without running the Makefiles or charts. |
| Recovery evidence | Hold the lifecycle guard through provider cleanup and observe state after it returns. Compare the exact staged inputs and effective values to known applied intent and observed Helm status and revision, then check the required workload effects. Record the opaque intent digest as a label of the revision Secret and verify the matching revision from Helm after a lost reply. The cluster guard excludes a second native writer, so no operation ID and no local pre-effect entry is kept. Correlate restart evidence to the revision, intended image identity and exact workload, guarded by observed identity and revision. Current provider observations establish effects. Unknown evidence produces an indeterminate result. |
| Nonmutating modes | Use isolated local render with a deterministic capability snapshot, scoped read-only release observation, and structured outcome rendering. Prefer these surfaces over Helm upgrade dry-run modes that can read external state or expose manifests and values. When the chart requires cluster-specific rendering facts or Helm `lookup` that the preview cannot safely supply, report unavailable evidence rather than promising equivalence. Before Helm mutation the adapter must verify the install render's admitted scope, covering hooks and any effects outside the post-renderer path. |

### Helm write enforcement

Build one release effect set from the staged chart, effective values, hook
policies, current revision and verified resource observations. Include Helm
release storage, creates and updates, prior-revision pruning, and hook creates
and deletions. Use `--skip-crds` on the ordinary path and validate templated
CRDs separately. Validate any ownership transfer or explicit cleanup against
the same resource identities. Account for Helm's default `before-hook-creation`
delete when a chart supplies no hook deletion policy. Refuse a hook whose
same-name preexisting Job cannot be deleted under the release's admission.
Approved hook execution includes the hook's service account and delegated
effect scope. Refuse an unbounded hook capability.
See [Helm chart hook policies](https://v3.helm.sh/docs/topics/charts_hooks/)
and [Helm upgrade flags](https://helm.sh/docs/v3/helm/helm_upgrade/).

The provider keeps the supervised Helm executable and gives
it a derived invocation kubeconfig whose sole API endpoint is an
invocation-owned request gate. The gate alone uses the verified upstream
client configuration. Bind allowed reads, exact write verbs and resource
identities, payload constraints and expected object versions to that
invocation. The child receives no alternate Kubernetes credentials or
plugin execution path. The gate constrains create requests to admitted absent
names and uses server-enforced UID and resource-version preconditions for
updates and deletions. Advance a write precondition only from verified results
of an earlier admitted write in that invocation. A hook cleanup for a name observed absent can return an
absent outcome without forwarding a delete. A later create still conflicts if
another writer claimed the name. Hook cleanup for an object created by the same
invocation uses the identity returned by its create. The provider checks the
gate for unsupported operations before any plan write. A denied or conflicting
request discovered during dispatch leaves its target intact and the operation
reports any already verified effects. Preview, a post-renderer, or a pre-write
read alone cannot enforce this contract.
See [Kubernetes resource versions and conditional requests](https://kubernetes.io/docs/reference/using-api/api-concepts/)
and [API preconditions](https://kubernetes.io/docs/reference/kubernetes-api/definitions/preconditions-v1-meta/).

### Local images and credential ownership

Use the source build contract to capture an exact output image in the selected
Docker daemon or a verified local artifact. Bind the runtime's comparable image
identity to the selected output and source attempt. Read that identity for the
effective workload reference on each immutable kind node that can run it.
Import exact bytes only to nodes where verification proves they are needed.
Capture approved node selection in the load adapter. An unrestricted
`kind-load` Makefile target can still describe the legacy workflow but cannot
simply be rerun for partial recovery. Require a per-node provider and verify
how rollout will select the local image before starting it. An image-only
change with equal Helm intent calls for a restart correlated to the new image,
without creating another Helm revision.
See [kind local image loading and inspection](https://kind.sigs.k8s.io/docs/user/quick-start/).

Build one destination map for Secret writers under the same cluster guard.
Each entry has an admitted owner, Secret type and exact key set. Include chart,
hook and Helm storage Secret targets when rejecting collisions. Coalesce the
registry owner's `ghcr-creds` declaration once per namespace and agree its
ownership evidence with the bootstrap provider. A matching name or Secret type
alone conveys no authority. Use a create-only request for an absent name and
an identity- and revision-conditional update otherwise. Credentials stay
in protected inputs through that operation and never enter recovery records.

### Conformance evidence

Use pure planner fixtures for input selection, dependency order, value
projections and refusal cases. Exercise the real Helm argument builder and
result decoder through a supervised process fixture. Verify with temporary
roots, synthetic credentials and an isolated kind environment using an OCI
fixture and a same-name sentinel release in another namespace or cluster.
Use [IT-003](../integration/IT-003-local-environment-lifecycle.md) scenarios
02 and 03 for value precedence, whole-plan refusal, reauthorization and retry.
Add focused cases for both namespace modes, lock contention and a lost
provider response. Exercise the whole Helm call against same-name hook,
CRD and prune sentinels. Use a multi-node source fixture with a partial import
and continuous observation. Induce a Secret ownership conflict and replace
a Secret between observation and its conditional write. Trace focused
verification to each criterion during implementation.

## Risks

| Unresolved point | Owner and checkpoint |
|---|---|
| Neither the current AGE-2349 API nor the current `TunnelHook` provides the public guarded, reentrant-by-borrow authority needed by another controller. | AGE-2349, AGE-2351 and AGE-2354 agree on the smallest shared lease and cluster binding before implementation. AGE-2352 uses the same guard for halt. |
| The public discovery handoff pins server metadata and a lease, while the admitted chart and authorization grant must come from the host contract. | The [admitted deployment definition](../functional/modules/FR-180-module-deployment-definitions.md) supplies the chart. The [profile plan](../functional/local/FR-181-plan-installed-profiles.md) keeps the receipt bindings, which AGE-2352 authorizes before enabling marketplace apply. No operator grant gives a module chart a host or cluster credential, so a plan with one that needs it is refused. GHCR and source work can use their own typed inputs. |
| The baseline installs with broad `--take-ownership`. Some charts may rely on transitional child release ownership, hard-coded namespaces, or cluster-scoped hooks. | AGE-2351 and AGE-2352 test a genuine transitional fixture before enabling any adoption policy. Require a separate explicit admission for cross-namespace or cluster-scoped effects. Confirm actual chart conditions, aliases and labels in the focused fixture. |
| [FR-160](../functional/local/FR-160-gate-helm-api-requests.md) defines the supervised Helm request gate. Helm chart `lookup`, generated template values and hook rendering can change the real write set. Some patch forms may be impossible to enforce using server preconditions. | AGE-2351 and AGE-2352 prove the adapter can enforce the scope and distinguish interrupted success. The provider refuses before plan writes when required guards cannot be implemented. A later unexpected effect is refused at dispatch. Unknown prior effects remain indeterminate. |
| Legacy source Makefiles and node runtimes can expose different image identifiers or load all nodes at once. | AGE-2351 proves host build output and each node's image reference can be compared for the supported provider. A source action requiring unverifiable targeting or image evidence remains unavailable or indeterminate. |
| TypeScript umbrella exploration swallows some contract errors and continues when a subchart Secret apply fails. Source defaults an unmatched app-level contract to `apps`. | AGE-2351 treats malformed or determinably unavailable required credentials as whole-plan failures. Review published fixtures for explicitly scoped shared contracts and record this deliberate safety deviation before implementation. |
| Shipped `--latest` and tag help implies an umbrella content change while the executable only changes child metadata and reporting. | AGE-2351 preserves observed content and makes the limit visible. AGE-2352 owns the route and help wording. |
