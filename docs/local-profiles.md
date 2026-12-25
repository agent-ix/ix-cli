# Profiles and bundles for `ix local up`

A module can offer a profile, which is a named set of servers with default
chart values. A bundle groups profiles and further servers. Both come with an
installed module and are deployed only when you ask for them.

## Use a profile

```bash
ix install example/stack
ix local up --profile example/stack:development --plan
ix local up --profile example/stack:development --diff
ix local up --profile example/stack:development
```

`ix install` changes no cluster and none of your files. `--plan` lists the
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
