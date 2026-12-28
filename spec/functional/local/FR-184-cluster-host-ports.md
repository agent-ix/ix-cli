---
id: FR-184
title: "Choose the host ports of each local cluster"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-066"
    type: requires
---
# FR-184: Choose the host ports of each local cluster

## Description

When init creates a cluster, the controller SHALL publish the node's HTTP and HTTPS ports on the host ports selected for that cluster, so that several named clusters can run at once.

## Behavior

`ix local init` takes `--http-port` and `--https-port`. Without a flag it reads `IX_CLUSTER_HTTP_PORT` and `IX_CLUSTER_HTTPS_PORT`. An empty variable is unset. Without a variable it reads the entry of the selected cluster in the configuration namespace `clusters`. Without any of them it uses 80 and 443. Each port is selected on its own. A value is a port number from 1 to 65535 or `auto`. `auto` picks a free host port. The two ports differ.

The namespace `clusters` is the file `config.d/clusters.yaml` under the rules of [FR-075](../host/FR-075-config-snapshot.md). Its keys are cluster names, and each entry has the optional members `httpPort` and `httpsPort`:

```yaml
trial:
  httpPort: 8080
  httpsPort: auto
```

An entry applies only to the cluster that it names, so the settings of one cluster never reach another. If the file cannot be read or has an invalid value, then init shall refuse before any provider effect. The npm `ix` refuses unknown keys in `local.yaml`, so these settings have a namespace of their own.

Ports apply when the cluster is created. An existing cluster keeps the ports it was created with. When init creates a cluster on a port that is not the default, it prints the addresses. Init of an existing cluster prints none.

A named cluster has its own kubeconfig context `kind-<name>` and its own in-cluster secrets. When init creates a cluster other than `platform`, on any ports, that cluster keeps the host data that it would share under `~/.ix` in `~/.ix/clusters/<name>` instead, so that two clusters never write one database. Init creates the directory with the cluster, and the directory marks the cluster from then on: a later command uses it exactly when it exists. No setting moves the host data of a cluster that already exists. An explicit data directory variable still applies.

A cluster with its own host data also has its own site values ([FR-046](./FR-046-site-values-per-app.md)) in `clusters/<name>/values.d` under the ix config root. It never reads the shared `values.d`. A throwaway cluster ([FR-185](./FR-185-throwaway-environment.md)) has the settings of the operator, so it reads the shared directory.

`global.publicBaseUrl` is the address from which identity builds login, invitation and reset links. If its host is a configured cluster host or below one, it names no port, and the cluster publishes that scheme on a port that is not the default, then charts receive the address with the published port. An address of another host, such as a tunnel, and an address that names any port, the default one included, stay as configured. Without a configured address, the identity chart uses `http://` and its own host. If the cluster publishes HTTP on a port that is not the default, then the releases `auth` and `identity` receive `http://identity.<first cluster host>:<port>` instead, unless their values give an address.

Clusters on different host ports run at the same time. Deleting one leaves every other one running, with its data, its settings and its kubeconfig entry unchanged.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-184-AC-1 | With no flag, variable and entry the node publishes 80 and 443. A flag takes precedence over the variable, and the variable over the entry of the selected cluster. An entry of another cluster has no effect. | Test |
| FR-184-AC-2 | `auto` yields two different non-zero ports. Zero, a non-number, a number above 65535 and two equal ports are refused before any provider effect, from each of the three places. | Test |
| FR-184-AC-3 | The kind node configuration maps node ports 80 and 443 to the selected host ports. | Test |
| FR-184-AC-4 | A named cluster that init creates, on default or chosen ports, keeps its host data under `~/.ix/clusters/<name>`. The `platform` cluster keeps the shared directories. So does a cluster that already exists on them, also when a later command has a port flag, variable or entry. | Test |
| FR-184-AC-5 | Two clusters on chosen ports, created at the same time, each answer an app over HTTPS. After one is deleted, the other still answers, and its data directory, its settings and its kubeconfig entry are unchanged. | Test |
| FR-184-AC-6 | On chosen ports, a public base URL below a cluster host reaches the charts with the published port. An address with a port, `:443` and `:80` included, one of another host and every address on default ports reach them unchanged. Without a configured address, identity gets its own host with the published HTTP port, and no other release gets one. | Test |
| FR-184-AC-7 | A cluster with its own host data reads only `clusters/<name>/values.d`. The `platform` cluster, a cluster on the shared data and a throwaway cluster read the shared `values.d`. | Test |

## Dependencies

- [FR-066](./FR-066-cluster-infrastructure-bootstrap.md) creates the cluster.
