---
type: how-to
description: Run OpenShell on Ubuntu and manage a local Kubernetes workload profile with Rust ix.
---

# Run OpenShell locally

Install NVIDIA OpenShell on an Ubuntu workstation with Docker Engine 28 or
later and Snap. Run the commands as the user who will run the gateway.
Use Docker Engine from distribution or Docker packages. The Docker Snap is
incompatible with this gateway. Clear any OPENSHELL_GATEWAY_ENDPOINT or
OPENSHELL_GATEWAY_INSECURE overrides first.
The commands below follow the OpenShell 0.1.9 Snap installation.

## Set up OpenShell

1. Install OpenShell and start the user gateway.

```sh
docker version --format '{{.Server.Version}}'
sudo snap install openshell --channel=latest/stable
systemctl --user enable --now snap.openshell.user-gateway.service
systemctl --user is-active snap.openshell.user-gateway.service
```

2. Register the gateway once it has generated its TLS certificates.

```sh
openshell gateway add https://127.0.0.1:17670 --local --name openshell
openshell status --gateway openshell
```

Check that the registered gateway points to the loopback address below before
creating a sandbox. The service should report `active`. The gateway listens on
`127.0.0.1:17670` and starts Docker containers for the sandboxes.

3. Verify a sandbox.

```sh
openshell sandbox create --gateway openshell --no-auto-providers \
  --name openshell-smoke --no-keep -- \
  /bin/sh -c 'printf "openshell-ok\n"'
```

If registration reports missing TLS certificates, check the gateway logs below
for TLS initialization and retry registration once the gateway is listening.

## Result

The command prints `openshell-ok` and exits successfully. Docker may need to
pull images on the first run. This check needs no model credentials or GPU.

## Diagnose startup

```sh
journalctl --user -u snap.openshell.user-gateway.service -n 80 --no-pager
snap connections openshell
```

If the Docker plug is disconnected, connect it and restart the gateway.

```sh
sudo snap connect openshell:docker :docker
systemctl --user reset-failed snap.openshell.user-gateway.service
systemctl --user restart snap.openshell.user-gateway.service
openshell status --gateway openshell
```

## Evaluate on Kubernetes

Use a disposable cluster and verify that its network plugin enforces both
ingress and egress NetworkPolicy. Test connections before adding deny policies,
then confirm both directions are blocked. Use the
[upstream Helm procedure](https://docs.nvidia.com/openshell/v0.1.9/kubernetes/setup)
to install the Agent Sandbox controller and CRDs first, then the OpenShell
chart at version `0.1.9` in the `openshell` namespace.

Kubernetes runs the gateway as a StatefulSet. OpenShell chart `0.1.9` defaults
`server.auth.allowUnauthenticatedUsers` to `false`, `server.tls.enableMtls` to
`true`, and `server.disableTls` to `false`. Keep those defaults: do not enable
anonymous users or disable client-certificate authentication. The chart
generates the TLS secrets on first install. Install without authentication
overrides so the test below checks the defaults themselves:

```sh
KUBECONFIG=/path/to/disposable/kubeconfig
KUBE_CONTEXT=the-disposable-cluster-context
kubectl --kubeconfig "$KUBECONFIG" config get-contexts "$KUBE_CONTEXT"
helm install openshell \
  oci://ghcr.io/nvidia/openshell/helm-chart \
  --version 0.1.9 \
  --kubeconfig "$KUBECONFIG" \
  --kube-context "$KUBE_CONTEXT" \
  --namespace openshell \
  --create-namespace \
  --wait
```

The paired protected-RPC check below must return gRPC status 16 without a
client certificate and status 0 with the generated client certificate. This
fails if anonymous access or TLS-without-mTLS becomes the installed default.
Never set `allowUnauthenticatedUsers` to true on a shared gateway.
Create a private authentication lab directory and use the same path in both
terminals. In terminal one, copy the generated server CA and client
certificate bundle, then leave the port-forward running:

```sh
AUTH_LAB="$(mktemp -d)"
chmod 700 "$AUTH_LAB"
printf 'Set AUTH_LAB=%s in terminal two\n' "$AUTH_LAB"
kubectl --kubeconfig "$KUBECONFIG" --context "$KUBE_CONTEXT" -n openshell \
  get secret openshell-server-tls -o jsonpath='{.data.ca\.crt}' \
  | base64 -d > "$AUTH_LAB/server-ca.crt"
kubectl --kubeconfig "$KUBECONFIG" --context "$KUBE_CONTEXT" -n openshell \
  get secret openshell-client-tls -o jsonpath='{.data.tls\.crt}' \
  | base64 -d > "$AUTH_LAB/client-tls.crt"
kubectl --kubeconfig "$KUBECONFIG" --context "$KUBE_CONTEXT" -n openshell \
  get secret openshell-client-tls -o jsonpath='{.data.tls\.key}' \
  | base64 -d > "$AUTH_LAB/client-tls.key"
chmod 600 "$AUTH_LAB"/client-tls.*
kubectl --kubeconfig "$KUBECONFIG" --context "$KUBE_CONTEXT" -n openshell \
  port-forward --address 127.0.0.1 svc/openshell 17671:8080
```

In terminal two, set `AUTH_LAB`, `KUBECONFIG`, and `KUBE_CONTEXT` to those same
values. `GetCurrentUser` is a protected OpenShell gRPC method. Send it without
a client certificate or bearer token, then send the same call with the
generated client certificate. Disable curl configuration and proxies for
both requests:

```sh
set -eu
printf '\000\000\000\000\000' > "$AUTH_LAB/empty-grpc-frame.bin"
curl --disable --noproxy '*' --silent --show-error --http2 \
  --cacert "$AUTH_LAB/server-ca.crt" \
  -D "$AUTH_LAB/anonymous.headers" -o "$AUTH_LAB/anonymous.body" \
  -H 'content-type: application/grpc' -H 'te: trailers' \
  --data-binary @"$AUTH_LAB/empty-grpc-frame.bin" \
  https://127.0.0.1:17671/openshell.v1.OpenShell/GetCurrentUser
cat "$AUTH_LAB/anonymous.headers"
grep -qiE '^grpc-status:[[:space:]]*16[[:space:]]*$' "$AUTH_LAB/anonymous.headers"

curl --disable --noproxy '*' --silent --show-error --http2 \
  --cacert "$AUTH_LAB/server-ca.crt" --cert "$AUTH_LAB/client-tls.crt" \
  --key "$AUTH_LAB/client-tls.key" \
  -D "$AUTH_LAB/authenticated.headers" -o "$AUTH_LAB/authenticated.body" \
  -H 'content-type: application/grpc' -H 'te: trailers' \
  --data-binary @"$AUTH_LAB/empty-grpc-frame.bin" \
  https://127.0.0.1:17671/openshell.v1.OpenShell/GetCurrentUser
grep -qiE '^grpc-status:[[:space:]]*0[[:space:]]*$' "$AUTH_LAB/authenticated.headers"
```

The anonymous call must return gRPC status 16, and the same call with the
client certificate must return status 0. This pair fails if anonymous user
calls are enabled or mTLS user authentication is not working. For CLI access,
follow the [upstream Kubernetes registration steps](https://docs.nvidia.com/openshell/v0.1.9/kubernetes/setup#register-with-the-cli)
and give this endpoint a distinct name such as `openshell-k8s`.

Stop the port-forward with Ctrl-C in terminal one, then remove the temporary
authentication lab, including its client key, from terminal two:

```sh
rm -rf "$AUTH_LAB"
```

## Install an opt-in workload profile

Use the Rust `ix`, Helm 3 and an authorized disposable Kubernetes cluster.
The Snap gateway, Agent Sandbox controller and workload release have
separate lifecycles. Install the controller and CRDs before deploying a
workload that needs them.

Use a reviewed local module directory at `./module` with its packaged Helm
chart and opt-in profile. Set exactly one target selector:
`IX_KIND_CLUSTER_NAME` for kind, or `IX_K3D_CLUSTER_NAME` for an existing
k3d cluster. For K3d, also set `KUBECONFIG` to one absolute kubeconfig for
the selected cluster and verify the current context is
`k3d-$IX_K3D_CLUSTER_NAME`. The K3d adapter does not create or delete
clusters. Its site values live under
`$IX_CONFIG_ROOT/clusters/k3d/$IX_K3D_CLUSTER_NAME/values.d`, separate from
Kind values. Verify the cluster with `k3d cluster list`.
Set `PROFILE` to the module's qualified profile name, such as
`example/sandbox:offline`, and `TAG` to the approved image tag. For a
managed machine, ask the administrator to check the exact profile and
artifact against the [settings matrix](local-profiles.md#managed-settings-matrix).

### OpenShell 0.1.9 managed profile

Use the verified `openshell-0.1.9.tgz` wrapper attached to the private
[AGE-2404 review record](https://linear.app/issue/AGE-2404#comment-0af77d8e).
Its archive SHA-256 is
`b82f2d212fdcee24319559e73faeaf638ae36429cfd8376b0ea7b1b11d22a69f`.
Use the exact archive as the server chart in the installed module.

The administrator pins the module receipt's artifact digest, the chart,
the profile defaults, the image tag and the settings in the machine policy.
Use `openshell` for the release and namespace. The reviewed defaults select
the stock gateway images and disable `helm-chart.rbac.clusterScoped.create`
and `helm-chart.pkiInitJob.enabled`. The cluster administrator installs the
Agent Sandbox API and controller, the upstream cluster-scoped OpenShell
roles, and the TLS, JWT and credential-storage prerequisites separately.
The packaged release admits the stock peer and sandbox Role and RoleBinding
pairs. Keep the administrator-owned prerequisite Secrets separate from
the module and values. A managed profile refuses site values.

Open a dedicated shell and create a temporary lab directory. Use this
config root for every ix command below. Confirm the first module list is
empty before linking.

```sh
LAB="$(mktemp -d)"
export IX_CONFIG_ROOT="$LAB/config"
ix --version
ix modules --json
ix module validate ./module
ix link ./module --inactive
ix modules
```

For an existing K3d cluster, export its selector and absolute kubeconfig in
the dedicated shell instead of using Kind discovery:

```sh
export IX_K3D_CLUSTER_NAME=swm-qual-lab
umask 077
k3d kubeconfig get "$IX_K3D_CLUSTER_NAME" > "$LAB/kubeconfig"
export KUBECONFIG="$LAB/kubeconfig"
chmod 600 "$KUBECONFIG"
export KUBE_CONTEXT="$(kubectl --kubeconfig "$KUBECONFIG" config current-context)"
test "$KUBE_CONTEXT" = "k3d-$IX_K3D_CLUSTER_NAME"
k3d cluster list
```

For Kind only, verify the selected cluster with:

```sh
kind get clusters
```

Compare the artifact digest in the link prompt with the reviewed artifact
before approving. Keep the linked directory intact. Save the receipt from
`ix modules` as `ORIGINAL_RECEIPT`. A profile distributed inactive should
be refused until that receipt is activated. Docker and kind discovery must
work even for a preview.

```sh
ix local up --profile "$PROFILE" --tag "$TAG" --plan --json
ix rollback "$ORIGINAL_RECEIPT"
ix local up --profile "$PROFILE" --tag "$TAG" --plan --json
```

Check that the second preview lists the expected releases and namespaces.
If discovery fails, check Docker, the kind cluster name, and the cluster's
kubeconfig. If the profile remains unavailable, check its active receipt and
artifact trust. If machine policy refuses it, have the administrator check
the rule before trying again.

Before applying, record `IX_KIND_CLUSTER_NAME`, `PROFILE`, the active
receipt, the image tag, and the approved release list. Export kubeconfig
for the same kind cluster to the private lab directory. Confirm its
context and set `KUBE_CONTEXT` to that name.

```sh
kind get kubeconfig --name "$IX_KIND_CLUSTER_NAME" > "$LAB/kubeconfig"
export KUBECONFIG="$LAB/kubeconfig"
export KUBE_CONTEXT="$(kubectl --kubeconfig "$KUBECONFIG" config current-context)"
```

For K3d, use the existing absolute kubeconfig instead of the Kind command.
Keep `IX_K3D_CLUSTER_NAME`, `KUBECONFIG`, and `KUBE_CONTEXT` set for both
preview and apply.

For an authorized apply, run the same `ix local up` command without
`--plan`. Check every release. Set `RELEASE` and `NAMESPACE` to
`key.name` and `key.namespace` from its JSON preview row.

```sh
helm status "$RELEASE" --kubeconfig "$LAB/kubeconfig" --kube-context "$KUBE_CONTEXT" --namespace "$NAMESPACE"
helm history "$RELEASE" --kubeconfig "$LAB/kubeconfig" --kube-context "$KUBE_CONTEXT" --namespace "$NAMESPACE"
```

Record the healthy Helm revision and run the workload's documented health
check before accepting the deployment. For an OpenShell gateway, use
`openshell status --gateway openshell-k8s` after registering the Kubernetes
gateway as described above.

## Install saved-login profiles

After registering the gateway, [import the reviewed provider profiles](./openshell/saved-logins.md#import-the-profiles)
into the selected workspace. The owner registers each login separately with
OpenShell.

## Upgrade and roll back

Stage the upgrade in a separate directory such as `./module-next`.
Validate it and link it inactive. Keep the original version available.
On a managed host, have the administrator approve the candidate digest,
chart, defaults and settings before activation. Save the new receipt as
`UPGRADE_RECEIPT` and set `TAG` to the approved image tag for that version.

```sh
ix module validate ./module-next
ix link ./module-next --inactive
ix modules
ix rollback "$UPGRADE_RECEIPT"
ix local up --profile "$PROFILE" --tag "$TAG" --plan --json
```

Review release names, namespaces, and any change in required services before
applying. Apply only after authorization and repeat the health checks.

To recover the original selection, have the administrator restore its
reviewed policy entry where applicable. Set `TAG` back to the original
approved tag, approve activation of `ORIGINAL_RECEIPT`, and preview the
restored plan.

```sh
ix rollback "$ORIGINAL_RECEIPT"
ix local up --profile "$PROFILE" --tag "$TAG" --plan --json
```

Receipt rollback restores the module selection and its defaults. For an
already changed cluster, reconcile each release separately. Apply the
restored plan if it covers the intended releases and the recovery is
authorized. If the workload's recovery procedure calls for Helm rollback,
have the authorized cluster operator select the exact known-good revision
from Helm history and set `REVISION` to its number. Check release health
again. Restore application data separately when required by the workload.

```sh
helm rollback "$RELEASE" "$REVISION" --kubeconfig "$LAB/kubeconfig" --kube-context "$KUBE_CONTEXT" --namespace "$NAMESPACE" --wait
```

For an OpenShell gateway with saved logins, [verify credential and policy persistence](./openshell/saved-logins.md#verify-restart-and-upgrade)
after restart, upgrade and recovery.

## Withdraw access and remove the profile

[Remove saved OpenShell logins](./openshell/saved-logins.md#remove-saved-logins)
before retiring the gateway release.

Use `ix modules authority --json` to identify the artifact digest. To
disable trust for that artifact, review and approve
`ix modules revoke --artifact "$DIGEST"` with the exact digest. Confirm
refusal in a new preview. On a managed host, an administrator can instead
withdraw the profile's policy entry. To restore artifact trust, validate
the unchanged reviewed module and approve `ix link` for its directory.
To restore a policy entry, have the administrator publish the reviewed
rule again. Confirm recovery with a new preview. See
[module recovery](module-recovery.md) if publication or removal was interrupted.

For cleanup, remove each authorized test release in its original context and
namespace. Keep the same selector and kubeconfig set so ix removes the exact
release from the selected cluster. Then approve removal of all receipts
created by the test.

```sh
ix local release remove "$RELEASE" --namespace "$NAMESPACE" --json
ix uninstall "$ORIGINAL_RECEIPT" "$UPGRADE_RECEIPT"
ix modules
```

Pass only receipts actually created. Check that the releases and any
chart-owned resources are gone, and confirm that the old profile is
unavailable. Retire a dedicated gateway or its controller only under its
own removal procedure.

After all ix releases are removed and their receipts are uninstalled, delete
the disposable K3d cluster separately:

```sh
k3d cluster delete "$IX_K3D_CLUSTER_NAME"
```

Remove the lab directory, including its kubeconfig and isolated ix state,
and close the dedicated shell.

## Evidence to retain

Record each run against its exact target, role and configuration. A rendered
chart is not a running workload, and a successful direct Helm operation does
not verify the Rust ix profile lifecycle or the workstation OpenShell service
and sandbox. Capture those as separate checks.

| Check | Record |
| --- | --- |
| Direct Helm on disposable Kubernetes | Cluster and namespace identity, chart version and digest, image digests, release revision, Job conditions and exit codes, policy objects, a network negative control, upgrade/rollback result, and cleanup. |
| Rust ix local profile lifecycle | Profile and artifact digest; disabled or preinstalled-profile refusal; enable and disable receipts; upgrade and rollback receipts; selected gateway and cluster; planned release; applied release health; and uninstall result. Under managed policy, record each unapproved setting refused before and after restart and the authorized administrator recovery. |
| Workstation OpenShell | Service and gateway identity, sandbox configuration, selected profile, health result, an unauthorized setting change refused before and after restart, an authorized administrator recovery, and cleanup. |
| Cloud and on-premises Kubernetes | Repeat the workload and policy checks for each authorized target and record that target's results independently. Mark unavailable placements with the concrete reason. Compare effective approved configuration across available targets; do not infer parity from a local cluster. |
| Managed lead and reviewer | Record role and enforced configuration, then bind the observed decision, adverse case, recovery, and independent verification receipt to the same case, policy revision, and candidate. Fixture output alone does not establish a live managed-agent run. |

Run these steps only in an authorized disposable environment. Keep private
acceptance results with the private ticket evidence.
