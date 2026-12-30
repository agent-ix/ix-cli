# ix-cli

[![Discord](https://img.shields.io/badge/Discord-Join%20us-5865F2?logo=discord&logoColor=white)](https://discord.gg/k8DVhuYBR2)

The Agent IX command-line tool (`ix`). Optional modules add command groups to it.

## Install

```sh
npm install -g @agent-ix/ix
ix doctor
```

There are binaries for Linux on x64 and arm64 and for macOS on Apple silicon. On another platform, use the
last TypeScript version, `@agent-ix/ix@0.10.3`.

## OpenShell

Run an OpenShell sandbox with Docker using the [local setup guide](docs/openshell.md).

## Site values

`ix local up <app>` applies an optional operator-owned values file from
`values.d/<app>.yaml` in the ix config directory. See
[docs/site-values.md](docs/site-values.md).

## Profiles and bundles

`ix local up --profile <publisher>/<module>:<name>` deploys the servers of
an installed module, and `--plan` previews them. See [docs/local-profiles.md](docs/local-profiles.md).

A second or a throwaway cluster can run beside it. See
[docs/local-clusters.md](docs/local-clusters.md).

## Switching from the npm `ix`

The Rust `ix` uses the settings, credentials and clusters of the npm `ix`. See
[docs/switch-from-npm.md](docs/switch-from-npm.md) for the commands, the takeover of an
age store and the way back.

## Updates

`ix update` updates the Rust `ix` through npm or Cargo, and `ix doctor` checks its
external tools. See [docs/update.md](docs/update.md). To build and try a
release candidate, see [docs/release-candidates.md](docs/release-candidates.md).

## Optional modules

`ix flow` is available as an optional module. The `oclif.plugins` list of the npm `ix`
has no counterpart. The `agent-ix/auth` module's
`login`, `logout` and `whoami` commands are unavailable in the first Rust
release. See [docs/optional-modules.md](docs/optional-modules.md).

## Module recovery

`ix modules repair` recovers an interrupted module operation and a lost trust lock.
See [docs/module-recovery.md](docs/module-recovery.md).

## Telemetry

`ix` records nothing about your commands unless you turn telemetry on. The
record stays on your computer. See [docs/telemetry.md](docs/telemetry.md).

## Local auth

`ix local auth` manages the users, invitations and tenants of your cluster's
identity service. See [`docs/auth.md`](docs/auth.md) for the commands and for
recovery.

### Operator privilege lifecycle

User, invitation and tenant commands need the operator profile of the `auth`
chart, which is off by default. [Enable it](docs/auth.md#enable-the-operator-profile)
after `ix local init` creates the administrator. Then **downgrade from
cluster-admin to the operator-scoped kubeconfig**:

```bash
ix local auth kubeconfig issue --output ~/.kube/ix-local.yaml
export KUBECONFIG=~/.kube/ix-local.yaml
```

This binds your shell to the `system:serviceaccount:system:ix-cli-admin`
ServiceAccount. User, invitation and tenant commands run under that narrow
grant. `kubeconfig issue`, `kubeconfig rotate`, `reset-admin` and `config` still
need the cluster-admin kubeconfig.

Normative reference: `auth/spec/functional/FR-008-bootstrap-invite-process.md`
§Operator Privilege Lifecycle.
