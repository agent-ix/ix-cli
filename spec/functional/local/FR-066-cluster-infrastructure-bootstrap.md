---
id: FR-066
title: "Converge the selected kind cluster infrastructure"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/usecase/US-003"
    type: satisfies
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-005"
    type: derives_from
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-065"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-070"
    type: requires
---

## Description

When the operator invokes `ix local init`, the controller SHALL make the selected kind cluster and its managed infrastructure ready before starting the selected default services.

## Inputs

The controller consumes a verified target, a validated mount profile, an ordered nonempty LAN suffix list and positive provider deadlines. The shipped profile uses `IX_PROFILE` (default `local`) with catalog entries for workspace, GCP credentials, Docker socket, Vault keys, Paperclip data/database and AGE vault. Available local entries honor their corresponding environment path overrides. An entry carries a mount name, source, node path and independent pod mount path. Node bind sources are absolute paths. Only catalog entries designated `DirectoryOrCreate` authorize creation of missing directories. The other shipped profiles, `demo`, `alpha`, `beta` and `prod`, have no mounts. The charts of the same invocation receive the paths of the same catalog entries.

| Environment | Default | Use |
|---|---|---|
| `IX_CERT_MANAGER_VERSION` | `v1.14.5` | cert-manager release |
| `IX_CERT_MANAGER_TIMEOUT_SECONDS` | `180` | Rollout bound of each cert-manager deployment |
| `IX_CERT_WAIT_TIMEOUT_SECONDS` | `120` | Bound for issuing both leaf certificates |
| `IX_INGRESS_NGINX_VERSION` | `v1.15.1` | ingress-nginx controller release |
| `IX_INGRESS_NGINX_TIMEOUT_SECONDS` | `180` | Bound of each ingress readiness wait |

An empty value selects the default. An invalid version or bound is refused before any provider call.

## Behavior

| Provider observation | Bootstrap transition |
|---|---|
| Absent from a successful inventory | Create the named cluster once. The default kind configuration uses loopback for the API, one ingress-ready control plane and host port mappings for TCP 80 and 443. Each admitted local host path is mirrored at its exact path inside the node. |
| Present and stopped or partly stopped | Resume the observed member containers and await the selected API. Keep the existing mounts, cluster identity and volumes. |
| Present and running with reachable API | Reuse the existing kind instance, including one created by npm. |
| Starting or degraded | Observe member and API state within the configured bound. Reconcile safely recoverable work in place. Report a failure if the API stays unavailable or a conflicting resource prevents convergence. |
| Authority unavailable, malformed or ambiguous | Fail with provider or target evidence before proceeding. |

When creation or adoption completes, init SHALL export the named kubeconfig for the initiating operator to the invocation's kubeconfig destination. The kind export selects the named context and retains unrelated cluster and credential entries. Init SHALL explicitly bind its own calls to the exported target. If requested mounts differ from immutable mounts on an existing cluster, then init SHALL report the discrepancy and retain the existing instance. Missing required bindings stop subsequent deployment. Creation, export, and readiness failure SHALL prevent later mutations.

`ix local init --offline --cert-manager-manifest FILE --ingress-manifest FILE` repairs a cluster that is already running, from local inputs only. The two files replace the pinned release manifests, and each option needs the others. Default and identity releases come from the cached catalog and stored packages. Every image of their rendered pods SHALL be in the runtime cache of every node. If a pod has the pull policy `Always`, by its own statement or by the default for the tag `latest`, with or without a digest, then preflight SHALL refuse it. Offline init asks for no registry credential unless `--reconfigure-credentials` is given. If a selected release pulls with the managed Secret `ghcr-creds` and no registry token is available, then preflight SHALL refuse, because the deployment writes that Secret.

While init runs offline, preflight SHALL verify that every required manifest, image and release artifact is already available through admitted local sources or pinned cached artifacts. The infrastructure preflight SHALL verify the exact manifest bytes and the workload returned by server dry-run of the same apply. Every container in either the manifest or dry-run reply SHALL specify `imagePullPolicy: Never`, including sidecars retained from the live workload and all init and ephemeral containers. The preflight SHALL check those images in the container runtime cache of every eligible node and refuse when the apply result, cache evidence or Pod mutation cannot be verified. An admission webhook that could receive a workload, an active admission policy, or a manifest that can install an unverified mutator blocks apply. A webhook configuration is accepted, on the cluster and in a manifest, only if each of its webhooks calls a Service of the cluster and each rule names only the API groups `cert-manager.io` and `acme.cert-manager.io`, or only the resource `ingresses` of `networking.k8s.io`. The API server never sends a pod or a workload to such a webhook, so it cannot change an image. `ix` does not read the type of that Service: one of type `ExternalName` can lead out of the cluster, but the webhook behind it also receives no workload. The webhooks of the pinned cert-manager and ingress-nginx releases have this form. If any required input is missing, then preflight SHALL report it before cluster mutation. While offline, the invocation SHALL make zero remote provider calls. Local operations on the verified cluster remain available. This contract assumes that external actors do not change the cluster's admission configuration or replace workload state between preflight and apply.

The infrastructure phases SHALL run in dependency order. Live state that satisfies the requested settings permits reuse of completed stages.

| Phase | Observable completion |
|---|---|
| cert-manager | The configured version is installed and its controller, cainjector and webhook deployments are ready. The API server admits a server-side dry-run of the CA and issuer objects, which shows that it reaches the webhook. |
| CA and issuer | The managed `ix-ca-issuer`, `cert-manager/ix-ca` backed by `ix-ca-secret`, and `ix-local-issuer` are applied. Reconciliation retains an existing matching CA. |
| ingress-nginx | The configured kind ingress-nginx controller is ready. Recreate only its two known admission jobs when needed for reconciliation. |
| wildcard and ingress TLS | Apply the two leaf certificates in [the refresh contract](./FR-070-cluster-certificate-refresh.md). Set the controller's default TLS Secret to `ingress-nginx/ix-tls` and set `ssl-redirect` and `hsts` to false. Wait for rollout, successful server-side dry-run webhook admission and current certificate readiness. |
| namespaces and bootstrap access | Apply `system`, `auth`, `platform` and `apps`, with the shipped `auth/identity` service account, `system` deny-ingress policy and the narrow role allowing that account to delete only `system/admin-bootstrap`. |
| DNS guidance | Report the dnsmasq suffix rules when a node IP is available. The operator owns DNS and host trust changes. |

If validation, a provider action or its readiness bound fails, then init SHALL report the failed stage and retain completed stages without auto-deleting the cluster or rolling back its data. When the operator retries, init SHALL inspect kind, Docker and actual Kubernetes resource state, reapply safe missing or changed resources and continue from confirmed observations. An unavailable read is a failure, including after cancellation. An old PhaseTable frame does not prove completion.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-066-AC-1 | Fresh init creates one named cluster with the specified network and mount mappings, exports its context without removing another kubeconfig entry, and establishes each managed resource in dependency order before any default release. | Test |
| FR-066-AC-2 | Following a failure after kind create, retry reuses the same container IDs and existing data, establishes missing infrastructure and leaves the existing CA in place. | Test |
| FR-066-AC-3 | A stopped or partly stopped existing cluster resumes in place. Changed host bind settings report the existing mount difference and cause zero recreate calls. | Test |
| FR-066-AC-4 | An API, webhook, or certificate deadline yields a named failure and leaves later stages unattempted. Cancellation during an in-flight write yields an interrupted or unknown effect and retry observes its actual outcome. | Test |
| FR-066-AC-5 | The access manifest applied to the target declares the narrow bootstrap role, its single subject and the `system` deny-ingress policy with their exact scope. The init result carries the observed node IP for DNS guidance when one is available. Init writes no host files outside its admitted directories and issues no DNS or trust-store command. | Test |
| FR-066-AC-6 | Offline init rejects missing required manifest, image or release artifacts before cluster mutation and makes zero remote calls. A candidate whose effective image is absent on one eligible node cannot be applied. A retained live sidecar with a pull-enabled policy, unknown admission behavior, unverifiable dry-run evidence or an omitted candidate policy blocks apply before cluster mutation. Webhooks that receive only cert-manager objects or Ingresses through a cluster Service do not block it. A webhook with a wildcard group, any other group or resource, or an address outside the cluster does. | Test |
| FR-066-AC-7 | Init with a missing required deployment, identity or credential capability reports unavailability before starting a cluster provider or creating host bind directories. | Test |
| FR-066-AC-8 | `--offline` without both manifest files is a usage error. With them and no running cluster, init refuses before a kind mutation and makes no registry call. An image of a selected release that a node lacks, or that is pulled on every start, is refused before the cluster changes and named. A release that needs `ghcr-creds` is refused at the same point when no registry token is available. | Test |

## Dependencies

The npm baseline performs the phase ordering in `init-cluster-controller.ts` and renders it through `commands/init-cluster.tsx`. It exports an existing cluster's config before reapplying infrastructure but does not resume stopped nodes or explicitly wait for the selected API. Rust adds those readiness and recovery guards. [FR-054-AC-5](./FR-054-deployment-planning-and-recovery.md) owns printing the DNS guidance from the composed route, and [IT-003-SC-01](../../integration/IT-003-local-environment-lifecycle.md) observes the installed role and policy on a live cluster. A failed admission probe of any cause remains a failed readiness observation.
