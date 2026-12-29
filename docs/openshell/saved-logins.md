---
type: how-to
description: Import OpenShell provider profiles and verify saved logins after gateway changes.
---

# Set up OpenShell saved logins

Import the reviewed service profiles after [installing OpenShell](../openshell.md)
and registering an authenticated gateway. Each provider profile restricts
service requests to approved programs, hosts, paths, and operations.

## Import the profiles

Run the import from a workstation with OpenShell 0.1.9 and administrator
access to the registered gateway workspace. The reviewed
[provider profiles](./provider-profiles/) define credentials by name.

1. Set `GATEWAY` and `WORKSPACE` to the installed target. Run the bulk import on
   first setup in a disposable gateway workspace from the root of the checkout.

   ```sh
   GATEWAY=openshell-k8s
   WORKSPACE=default
   PROVIDER_PROFILES=docs/openshell/provider-profiles
   openshell status --gateway "$GATEWAY"
   openshell profile list --gateway "$GATEWAY" --workspace "$WORKSPACE" --type provider
   openshell profile lint --gateway "$GATEWAY" --workspace "$WORKSPACE" --from "$PROVIDER_PROFILES"
   openshell profile import --gateway "$GATEWAY" --workspace "$WORKSPACE" --from "$PROVIDER_PROFILES"
   openshell profile list --gateway "$GATEWAY" --workspace "$WORKSPACE" --type provider
   ```

2. Export each installed definition and compare its credentials, binaries, and
   endpoint rules with the reviewed file before registering a login.

   ```sh
   openshell profile export --gateway "$GATEWAY" --workspace "$WORKSPACE" \
     --output json swm1445-github
   ```

Import creates profiles. On a retry, compare existing definitions first and
import each missing file with `--file`. If an existing definition differs,
review the impact on every attached provider before approving a profile update.

## Result

The selected workspace lists `swm1445-github`, `swm1445-linear`,
`swm1445-notion`, `swm1445-codex`, and `swm1445-claude`.

The owner registers credentials separately with OpenShell. Keep credential
values out of module files, chart values, command arguments, and captured logs.
The default Kubernetes installation stores provider credentials as encrypted
data in the gateway database. Its StatefulSet uses the `openshell-data` claim.
The Helm chart creates and retains the Secret holding the encryption key.
[OpenShell credential storage](https://docs.nvidia.com/openshell/v0.1.9/how-it-works/providers/profiles)

## Verify restart and upgrade

Before testing a restart or upgrade on a disposable gateway, register one
synthetic provider for an isolated test origin that requires its synthetic
credential. Set `SANDBOX` and `PROVIDER` to the isolated sandbox and provider
names. Attach the provider with `openshell sandbox provider attach --wait`
using the same gateway and workspace. Record an allowed request, a prohibited
request, and their effective policy. Preserve the release name, namespace, data
claim, and encryption-key Secret.

Set `STATEFULSET` to the gateway StatefulSet in the selected namespace. Restart
it and wait for the rollout.

```sh
kubectl --kubeconfig "$KUBECONFIG" --context "$KUBE_CONTEXT" -n "$NAMESPACE" \
  rollout restart statefulset "$STATEFULSET"
kubectl --kubeconfig "$KUBECONFIG" --context "$KUBE_CONTEXT" -n "$NAMESPACE" \
  rollout status statefulset "$STATEFULSET" --timeout=120s
```

If the gateway registration uses a `kubectl` port-forward, start the forward
again after each restart, [upgrade, or rollback](../openshell.md#upgrade-and-roll-back).
Use the same Service and port mapping as the original forward. Keep it running
in a separate terminal.

In the operator terminal, check the registered gateway before reading providers
or sandbox policy.

```sh
openshell status --gateway "$GATEWAY"
```

When the status check succeeds, repeat the profile export and run these checks.

```sh
openshell provider list --gateway "$GATEWAY" --workspace "$WORKSPACE" --output json
openshell sandbox provider status --gateway "$GATEWAY" --workspace "$WORKSPACE" \
  "$SANDBOX" "$PROVIDER" --wait
openshell policy get --gateway "$GATEWAY" --workspace "$WORKSPACE" "$SANDBOX" --full
```

After each transition, check that the isolated origin accepts the allowed
request with the expected synthetic credential. Repeat the prohibited request
and confirm that OpenShell refuses it.

## Remove saved logins

Before removing a gateway release, revoke its retired production credentials at
the upstream services and remove the saved providers while the gateway is
reachable. For each owned provider, detach it from every attached sandbox and
wait for revocation. In a disposable test, repeat the allowed request while the
synthetic credential is still valid at the origin and check that the sandbox
can no longer authenticate. Then delete the provider and verify its name is
absent from the workspace.
Set `PROVIDER` and `SANDBOX` to the corresponding instance and sandbox names.

```sh
openshell sandbox provider detach --gateway "$GATEWAY" --workspace "$WORKSPACE" \
  "$SANDBOX" "$PROVIDER" --wait
openshell provider delete --gateway "$GATEWAY" --workspace "$WORKSPACE" "$PROVIDER"
openshell provider list --gateway "$GATEWAY" --workspace "$WORKSPACE" --names
```

Remove provider definitions owned by this install once no provider uses them.
Set `PROVIDER_PROFILE` to each owned definition's ID.

```sh
openshell profile delete --gateway "$GATEWAY" --workspace "$WORKSPACE" "$PROVIDER_PROFILE"
```

If the gateway is retiring, identify the retained data claim and encryption-key
Secret before removing its Helm release. For a dedicated disposable install,
delete those exact retained resources after release removal and verify they are
gone. On a shared installation, leave retention and storage removal to its
administrator. Delete the local registration with `openshell gateway remove "$GATEWAY"`
after completing the gateway checks.
