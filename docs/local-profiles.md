# Profiles and bundles for `ix local up`

A module can offer a profile, which is a named set of servers with default
chart values. A bundle groups profiles and further servers. Both come with an
installed module and are deployed only when you ask for them.

## Use a profile

Install the module from its directory:

```bash
ix link ./stack
ix local up --profile example/stack:development --plan
ix local up --profile example/stack:development --diff
ix local up --profile example/stack:development
```

`ix link` changes no cluster and none of your files. `--plan` lists the
servers of the profile, and `--diff` compares them with the selected cluster.
Neither one deploys anything. Without them, `ix local up` deploys the servers.

| Option | Effect |
|---|---|
| `--bundle example/stack:full` | Selects a bundle in place of a profile. |
| `--server example/stack:api` | Selects one server in place of a profile. |
| `--project` | Uses the modules installed for the current project. |
| `--include-tag`, `--exclude-tag` | Selects some of the servers by chart tag. |
| `--namespace`, `--tag` | Overrides the namespace or image tag of the servers. |

Your settings in [`values.d/<server>.yaml`](./site-values.md) win over the
profile's defaults. Installing a new version of the module replaces only the
defaults.

## Offer a profile

Declare the servers, profiles and bundles in `ix-module.toml`. Add the packaged
charts to the module, and describe them in `ix-deploy.toml` next to the
manifest.

```toml
schema = 1

[[servers]]
name = "api"
chart = "charts/api-1.2.0.tgz"

[[profiles]]
name = "development"

[[profiles.values]]
module = "example/stack"
server = "api"
file = "defaults/api.yaml"
```

The chart has the name of its server, and its `Chart.yaml` carries the
`org.agent-ix.deployable` annotation. A profile can give defaults to a server of
another module that it lists as a member. The defaults are public, so put no
credential in them.

A module chart cannot use the credentials of your host or cluster. IX refuses to
plan a chart that declares one in `ix-local.secrets.yaml`, or that names the
`ghcr-creds` Secret anywhere in a rendered object, for example to pull an image,
mount a volume or set an environment variable. A pod or service account of the
chart may name another Secret only when the chart itself creates it. A pod may
run as the `default` service account or as one that the chart creates.

`ix module validate` checks the definition.

## Manage local up on Linux

Administrators can restrict `ix local up` to a set of self-contained,
reviewed profiles. The same rule governs previews, apply and brokered
`ix.local.up` calls. It does not grant module trust, Kubernetes permissions
or permission to install anything. It covers this command in this host.
Use cluster admission and OS access controls for other clients and binaries.

The presence of `/etc/ix-managed` enables enforcement. The directory and
its `local-up.toml` file must be owned by root, with no group or other write
bits. Neither may be a symlink. The file must be regular, readable by
operators and at most 64 KiB. A missing or malformed file inside the
directory refuses all local up requests. Without the directory the usual
selection rules apply. User configuration roots and environment variables
cannot relocate the policy.

Use the following structure in `local-up.toml`. Replace the example
digest with the reviewed module digest from `ix modules`. Keep settings
public. They are passed to Helm as strings.

```toml
schema = 1

[profiles."example/stack:development"]
digest = "sha256:0000000000000000000000000000000000000000000000000000000000000000"
namespace = "apps"
tag = "v1"

[profiles."example/stack:development".settings]
"global.imageRegistry" = "ghcr.io/agent-ix"
"features.manualExport" = "false"

[profiles."example/stack:development".servers.api]
chart = "sha256:1111111111111111111111111111111111111111111111111111111111111111"
defaults = "sha256:2222222222222222222222222222222222222222222222222222222222222222"
```

Replace the sample digests with independently reviewed values. List every
server by release name. Pin the SHA-256 of each packaged chart and its
profile defaults file as distributed. Omit `defaults` only when the profile
supplies no defaults for that server. A user receipt alone cannot establish
what bytes the administrator approved.

### Managed settings matrix

Use the matrix to check what the administrator must approve and what an
operator can select.

| Setting | Administrator approval | Operator choice or refusal |
| --- | --- | --- |
| Profile and module | Exact qualified profile and self-contained artifact digest | An unlisted profile or different digest is refused. |
| Releases | Exact release names and packaged chart bytes | Missing, additional or changed members are refused. |
| Profile defaults | Exact defaults bytes for each release that supplies them | Changed, missing or unexpected defaults are refused. |
| Namespace | Exact namespace for the profile | Omit `--namespace` or pass the approved value. |
| Image tag | Explicit tag other than `latest` | Omit `--tag` or pass the approved value. |
| Image registry | Include `global.imageRegistry` in `settings` | A conflicting effective registry is refused. |
| Other Helm settings | Approve each string value in `settings` | Conflicting computed overrides are refused. |
| Site values | Use approved chart and profile values | A selected release's site values file causes refusal. |
| Invocation | Allow user-scope profile selection only | Direct servers, bundles, named releases and source builds are refused. |

Module trust and activation continue to apply. A new module digest needs
a new administrator decision. Managed local up passes the declared settings
and pinned tag as computed overrides. Choose charts that work without
automatic host mounts or operator-specific settings. Managed local up
refuses project scope, tag filters and exposure.

Stage and validate changes as the administrator, then atomically replace
the file in the managed directory. Each new invocation reads one snapshot.
An operation already admitted can finish. To withdraw all profiles while
retaining enforcement, publish the following file and keep the directory.

```toml
schema = 1
[profiles]
```

Confirm refusal in a new process with `ix local up --profile
example/stack:development --plan`. To restore access, check the exact
artifact and settings, restore the reviewed entry, and repeat the preview.
