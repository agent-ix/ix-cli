# Run a second or a throwaway local cluster

`ix local` uses one kind cluster named `platform`, on host ports 80 and 443.
`IX_KIND_CLUSTER_NAME` selects another one.

## Programs

Install Docker. `ix` also uses `kind`, `kubectl` and `helm`. If one of them is not on your
`PATH`, `ix` downloads a pinned version when it is first needed, checks its SHA-256 digest
and keeps it in `~/.cache/ix/tools`. The three downloads are about 90 MB. With `--offline`,
`ix` downloads nothing and names the missing program. `ix doctor local` shows which programs
are in use.

## Second cluster

```sh
IX_KIND_CLUSTER_NAME=trial ix local init --http-port auto --https-port auto
```

`auto` picks free host ports, and `ix` prints the addresses. Each option also
takes a port number. `IX_CLUSTER_HTTP_PORT` and `IX_CLUSTER_HTTPS_PORT` set the
same values. A cluster keeps the ports it was created with.

To keep the ports of a cluster in your configuration, add an entry with its name to
`config.d/clusters.yaml`:

```yaml
trial:
  httpPort: 8080
  httpsPort: auto
```

`ix config set clusters trial.httpPort 8080` writes the same entry. A flag has
precedence over a variable, and a variable over the entry. Other clusters are not
affected. The npm `ix` does not read this file.

The kubeconfig context of `trial` is `kind-trial`. Its host data is in
`~/.ix/clusters/trial`, and its [site values](site-values.md) are in
`~/.config/ix/clusters/trial/values.d`. It does not read the shared `values.d`. A cluster
that was created on the shared data keeps it.

If `domain.publicBaseUrl` is an address of the cluster, such as
`https://identity.dev.ix`, login and invitation links get the HTTPS port of `trial`. An
address that already names a port stays as it is. Without the setting, the links use
`http://identity.dev.ix` with the HTTP port of `trial`.

## Repair a cluster without a network

```sh
ix local init --offline --cert-manager-manifest cert-manager.yaml --ingress-manifest ingress-nginx.yaml
```

The cluster must be running and hold every image. In both files, each container needs
`imagePullPolicy: Never`. `ix` checks the files, the cached charts and the images on
each node, and changes nothing if one is missing.

`ix` also changes nothing if the cluster has an admission policy, or a webhook that can
receive a pod, because these can change the images of a pod. The webhooks of
cert-manager and ingress-nginx receive only their own objects, so they do not stop it.

## State of a cluster

`ix local status` and `ix local cluster status` show nodes and unhealthy pods.
With `--json`, they and `ix local list` write the same
[report](schemas/local-report.schema.json), which also lists the apps. Exit
status `1` means that a read failed. An absent, stopped or degraded cluster exits
`0`, so read `cluster.state`.

The rows of `ix local up` and `ix local halt` give the state of each release
beside its outcome. While the state of one release is unknown, a deployment changes
nothing. For `operation_pending` the row has the halt command that recovers the
release.

## Throwaway cluster

```sh
ix local ephemeral run --profile agent-ix/stack:development --timeout 900 --logs-dir ./logs -- ./e2e.sh
```

This creates a cluster with a unique name, deploys the profile, runs the command
and deletes the cluster. The command gets `KUBECONFIG`, `IX_KIND_CLUSTER_NAME`,
`IX_KUBE_CONTEXT`, `IX_CLUSTER_HTTP_URL` and `IX_CLUSTER_HTTPS_URL`, and it finds
`kind`, `kubectl` and `helm` on its `PATH`. Its exit
status is the exit status of the run, except `124` for the time limit and `130`
for an interrupt.

After a failure, pod status and logs are in the `--logs-dir` directory with
secret values removed. `--keep` keeps the cluster. `--skip-auth` creates it
without the identity service.

The run uses your configuration, installed modules and registry token, but not the
host data of your everyday cluster.

A test suite whose Kubernetes client reads `KUBECONFIG` uses the new cluster
without a change:

```sh
ix local ephemeral run --profile agent-ix/stack:development -- pytest tests/e2e
```

Its requests to a service must go to `IX_CLUSTER_HTTP_URL` or
`IX_CLUSTER_HTTPS_URL`, because the cluster is not on ports 80 and 443.

`ix local ephemeral cleanup` deletes clusters that a stopped run left behind, and
no other cluster. It uses the Docker daemon of that run. `deleted` means that the
daemon no longer has the cluster and that its host data is gone. Otherwise the
report gives the reason, and the next cleanup tries again.
