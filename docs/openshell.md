---
type: how-to
description: Run an OpenShell sandbox on an Ubuntu workstation with Docker.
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

Kubernetes runs the gateway as a StatefulSet. Use a loopback port-forward for
local access and follow upstream instructions for the TLS bundle and user
authentication. Register the gateway as `openshell-k8s` to keep it distinct
from the workstation gateway.

## Use an installed profile with Rust ix

Rust ix can apply installed profiles. The Snap gateway above remains a user
service. Installing it does not register an ix module. Keep the cluster-scoped
Agent Sandbox controller outside the lifecycle of a workload release.

Use a provider's reviewed module directory with a packaged Helm chart and
an explicit opt-in profile. The example names below are placeholders.
Use a disposable, authorized kind cluster. A plan needs Docker and cluster
discovery even when it makes no changes.

```sh
ix module validate ./module
ix link ./module --inactive
ix modules
ix rollback ORIGINAL_RECEIPT
ix local up --profile example/sandbox:offline --plan
```

Review the artifact digest before approving the link. Substitute the receipt
printed by `ix modules`. Rollback activates a retained receipt. Inspect the
namespace and release in the plan before any deployment. See the
[profile guide](local-profiles.md) for catalog installation and apply.

For an upgrade, validate the next directory, link it and preview again.
Restore the original selection with `ix rollback ORIGINAL_RECEIPT`.
A rollback changes the active module. Reconcile an existing release separately.
Use `ix modules authority --json` to identify an exact artifact for
`ix modules revoke --artifact DIGEST`. Confirm the profile is refused in a
new process. Restore trust only after reviewing and approving the link again.

Remove an authorized test release with Helm in its original cluster and
namespace. Then run `ix uninstall ORIGINAL_RECEIPT UPGRADE_RECEIPT` with
the actual retained receipt IDs. Check `ix modules` and confirm the old
profile is unavailable. Module removal leaves cluster resources and the Snap
gateway alone. See [module recovery](module-recovery.md) for interrupted
operations. Never remove a shared gateway as part of a profile test.
