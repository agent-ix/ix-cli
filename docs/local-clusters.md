# Run a second or a throwaway local cluster

`ix local` uses one kind cluster named `platform`, on host ports 80 and 443.
`IX_KIND_CLUSTER_NAME` selects another one.

## Second cluster

```sh
IX_KIND_CLUSTER_NAME=trial ix local init --http-port auto --https-port auto
```

`auto` picks free host ports, and `ix` prints the addresses. Each option also
takes a port number. `IX_CLUSTER_HTTP_PORT` and `IX_CLUSTER_HTTPS_PORT` set the
same values. A cluster keeps the ports it was created with.

Its kubeconfig context is `kind-trial`. Because it was created on chosen ports,
its host data is in `~/.ix/clusters/trial`. A port setting never moves the data of
a cluster that already exists.

## State of a cluster

`ix local status` and `ix local cluster status` show nodes and unhealthy pods.
With `--json`, they and `ix local list` write the same
[report](schemas/local-report.schema.json), which also lists the apps. Exit
status `1` means that a read failed. An absent, stopped or degraded cluster exits
`0`, so read `cluster.state`.

## Throwaway cluster

```sh
ix local ephemeral run --profile agent-ix/stack:development --timeout 900 --logs-dir ./logs -- ./e2e.sh
```

This creates a cluster with a unique name, deploys the profile, runs the command
and deletes the cluster. The command gets `KUBECONFIG`, `IX_KIND_CLUSTER_NAME`,
`IX_KUBE_CONTEXT`, `IX_CLUSTER_HTTP_URL` and `IX_CLUSTER_HTTPS_URL`. Its exit
status is the exit status of the run, except `124` for the time limit and `130`
for an interrupt.

After a failure, pod status and logs are in the `--logs-dir` directory with
secret values removed. `--keep` keeps the cluster. `--skip-auth` creates it
without the identity service.

The run uses your configuration, installed modules and registry token, but not the
host data of your everyday cluster.

`ix local ephemeral cleanup` deletes clusters that a stopped run left behind, and
no other cluster. It uses the Docker daemon of that run. `deleted` means that the
daemon no longer has the cluster and that its host data is gone. Otherwise the
report gives the reason, and the next cleanup tries again.
