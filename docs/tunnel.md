# Publish a local app through Cloudflare Tunnel

`ix tunnel` publishes an app of your local cluster on a public hostname, such as
`portal.example.dev`. One `cloudflared` connector in the cluster serves all
published apps, and your firewall needs no open port.

You need a Cloudflare Tunnel token and a [routing profile](#native-routing-profile)
that lists the public hosts. In Cloudflare, point each host at the ingress
controller of the cluster and keep the `Host` header.

```bash
ix tunnel domain example.dev
ix tunnel up
ix local up portal
ix tunnel expose portal
ix tunnel status
```

`ix tunnel up` asks for the token the first time and stores it. In a script, set
`IX_CF_TUNNEL_TOKEN`. `ix local up portal --expose` deploys and publishes in one
step, for apps that are deployed from images.

## Commands

The commands work on the current cluster of your kubeconfig.

| Command | Effect |
|---|---|
| `ix tunnel domain [<domain>]` | Prints or sets the base domain. |
| `ix tunnel up` | Starts the connector, then repairs every published app. |
| `ix tunnel expose <app>` | Publishes a deployed app. |
| `ix tunnel unexpose <app>` | Removes the public host of an app. |
| `ix tunnel status` | Lists the connector, public hosts and unfinished changes. |
| `ix tunnel down` | Removes the connector and keeps the published apps recorded. |

`expose` and `unexpose` accept `--namespace` when two namespaces have the app.

## Public hostname

The hostname is `<entry service>.<base domain>`. To publish another name instead,
use `--hostname`:

```bash
ix tunnel expose portal --hostname www.example.dev
```

Hosts for your local network stay separate. They come from `domain.hosts`, and
publishing an app does not change them.

## Native routing profile

The native `ix` starts the connector and publishes a route only under a profile
that you write and approve. Place it at `tunnel/routing-profile.yaml` in the IX
user root, `~/.config/ix` by default, with mode `600`. IX never creates or edits
it.

```yaml
version: 1
connector:
  organization: example-org
  repository: charts/cloudflared
  version: 1.2.3
  digest: sha256:0000000000000000000000000000000000000000000000000000000000000000
edge:
  hosts: exact
  host_header: unchanged
routes:
  - host: portal.example.dev
    cluster: ix
    namespace: apps
    release: portal
    entry: portal-web        # umbrella charts only
```

- `connector` pins a `cloudflared` chart that reads its token from a Secret and
  forwards only `routing.hosts`. The chart of Agent IX does this from version
  1.0.0. Its organization is `agent-ix` and its repository is
  `helm-charts/cloudflared`. After `helm registry login ghcr.io`, this command
  prints the `digest`:

  ```sh
  helm pull oci://ghcr.io/agent-ix/helm-charts/cloudflared --version 1.0.0
  ```

- `edge` is your statement about Cloudflare: it publishes exactly these hosts,
  without a wildcard, and leaves the `Host` header unchanged. IX cannot check it.
- `routes` lists every public host. For a derived name, use
  `<entry full name>.<tunnel.baseDomain>`.

Run `ix tunnel up` after you change the list, so that the connector forwards the
new hosts. An app that you installed from source or with the npm `ix` has no
verified chart package. Install it with the native `ix local up <app>` first.

## After a redeployment or restart

`ix` records each published app for its exact cluster, namespace and release. A
later `ix local up <app>` publishes the app again. After `ix tunnel down`, the
next `ix tunnel up` restores every recorded app. A new cluster starts with no
published apps, even if it has the same name.

`ix tunnel down` leaves the connector's token Secret in the cluster and prints a
warning about it.

To start the connector with the cluster, set `tunnel.autoStart` to `true`.
`ix local cluster start` then runs the repair without questions. A tunnel
failure is a warning there, and the cluster still starts.

## Apps published with the npm `ix`

The npm `ix` recorded published apps by name under `tunnel.exposed` in
`config.d/local.yaml`. The name does not say which cluster it means, so
`ix tunnel status` lists such an app as unresolved. Name its cluster and
namespace once:

```bash
ix tunnel expose portal --resolve-legacy ix/apps
```

`ix tunnel unexpose` accepts the same option and removes the old record.

## Declare the entry service of a chart

A chart with several services names the public one in `Chart.yaml`:

```yaml
annotations:
  org.agent-ix.deployable: "app"
  org.agent-ix.entry: "portal-web"
```

`ix tunnel expose` refuses such a chart without `org.agent-ix.entry`. Only the
entry service gets a public host.

## Troubleshooting

**`ix tunnel up` reports a pending or failed app.** The command exits with an
error, and the other apps are still served. Correct the reported cause and run
`ix tunnel up` again.

**A release is in a failed or mixed state.** Roll it back with
`helm rollback <release>`, then run `ix tunnel up`.

**The public host is missing.** Check that the routing profile lists the host for
the correct cluster, namespace and release. Then run `ix tunnel up`.

**The public host answers with 404 or another app.** Check in Cloudflare that the
host points at the ingress controller and that the `Host` header is unchanged.
