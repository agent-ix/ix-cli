# Recover a service after losing its local cluster

The ignored Linux integration test `wind_recovery_after_cluster_loss` covers
the two runbook plans in the Wind lab recovery drill. It drives the clean
Rust ix under test directly. Each plan starts in a new cluster, loses the
cluster, then runs on a different node. The first plan loses its signing key.
The second protects the key separately from the records.

## Prepare the inputs

Use a private directory on a dedicated Linux x86-64 Docker test machine.
Keep this directory outside the source tree. Install kind, Helm, kubectl,
OpenSSH, GNU coreutils, curl and tar. Use a dedicated Docker daemon without
operator clusters. Stage a matching Linux kind node image with
`docker image load --input node.tar` and set `IX_WIND_NODE` to the exact loaded
tag. The runbook uses `kindest/node:v1.34.0`.

The following files live under the absolute path in `IX_WIND_INPUTS`.

| Path | Input |
|---|---|
| `ix` | The clean native Rust candidate at the revision under test. Record the output of `ix version --json` with the inputs. |
| `bin/quire`, `bin/quoin` | The two pinned record programs built from the Rust sources below. |
| `modules/` | The twelve pinned module directories, each under its original underscored name. |
| `wind-kit/helm/`, `wind-kit/records/` | The lab's chart, business records and both versions of its recovery records. |
| `wind-kit/wind-image.tar` | One local Docker image archive for the service and its custody program. |
| `wind-kit/image-ref` | The repository and unique tag in that archive, as a single line. |

Use the chart fixture, recovery record inputs and exact module revisions
listed on the restricted AGE-2381 qualification card. Export the corresponding
chart and plan inputs with `git archive` into private scratch space. Place
`helm/Chart.yaml` directly under the chart folder. The records directory holds
the synthetic enterprise, the corrected plan and the earlier plan's changes.

Set `IX_WIND_REPO` to the fixture's registered `owner/name` from that card.
The leaf must be the chart name. The driver uses this same repository address
when requesting the restore order, signing both sample records and evaluating
their signatures.

Use `git archive --output=module.tar REVISION DIRECTORY` for each module and
`tar -xf module.tar -C INPUTS/modules` to retain the named directory. The
recovery pins override matching base release pins. Supply exactly twelve
module directories.

| Public tool | Revision |
|---|---|
| `quire-cli` | `f5f9b50f3e0f814db4739767ada9a7c6d00311c6` |
| `quoin` | `c69f76ddd53c92b4de96b72c6598b06390cfaf16` |

Build the pinned Quire and Quoin CLI targets in their respective workspaces
with `ix-build run --ticket AGE-2381 --class point -- cargo build --release --locked -j4 --bin quire`
and the corresponding `--bin quoin` command. Use the clean Rust host under
test. The evidence contains its identity.

## Build the offline image

Use the recovery fixture Dockerfile as the source for the firmware, QEMU, FSL
and image list. For offline builds, take those assets from the corresponding
locally cached build stage. Build the control program directly at the lab
revision above with
`ix-build run --ticket AGE-2381 --class point -- cargo build -j4 --locked --offline -p wind-control --bin wind-lab`.
Keep the firmware images with their metadata together under `/images`,
the matching QEMU executable and shared libraries on their normal paths,
and FSL under `/usr/local/bin`. The runner used a Node 22 slim Linux base with
tar, curl and the local emulator's runtime libraries. Stage the executable
as `/usr/local/bin/wind-lab`. Set the working directory to `/lab` with the
lab's application assets, monitor, system, procedures and offline fixture.
Use the QEMU, FSL, image, runs, keys, fixture, data, HOME, host and port
settings from the service stage of the lab Dockerfile. This run exercises
the live control and custody programs. The optional change-audit service
is outside this drill. The chart starts the service with `wind-lab serve`
and checks it with `wind-lab health`.

Use an offline Docker build with no network and local inputs only. Use
`docker save --output INPUTS/wind-kit/wind-image.tar IMAGE` with the unique
tag in `image-ref`. Keep the restricted chart policies including local-only
image loading. Transfer the private inputs with a checksum manifest.
The runner loads the service archive directly into each new kind cluster.

## Run the Rust test

From a clean checkout with the pre-fetched dependencies, run

```text
ix-build run --ticket AGE-2381 --class point -- cargo test --release --locked --no-run -p ix -j4 --test wind_recovery -- --test-threads=4
```

For a separate runner stage the executable named by that build next to the
private inputs. Run this command from the directory containing the executable
and the inputs, substituting the absolute directory and the actual test file
name. Use a private temporary directory with enough room for image archives
and backups.

```text
env IX_WIND_REPO=owner/name IX_WIND_INPUTS=/absolute/private/root IX_WIND_NODE=kindest/node:v1.34.0 ./wind_recovery --ignored --exact wind_recovery_after_cluster_loss --test-threads=4 --nocapture
```

Each run uses an empty home, a dedicated kubeconfig, a unique kind name,
disposable signing material and an isolated chart and records directory.
The first restore must refuse the unverified records because the public
key is missing. The second must give the identical custody report, live
readings from all six turbines, and a signed pass within the recovery targets.
The strict Quire validation follows the lab's two explicit severity settings,
`trace:archetype-matches-nothing=off` and
`trace:critical-system-without-passed-drill=off`. They scope this exercise to
the lost cluster. Quoin checks both sample signatures and must count only
the corrected restore. The private results directory printed by the test
keeps the host identity, recovery queries, signed records, allowed public
signer and evidence report. Keep the output private. The ephemeral copies
of the keys, service backups, temporary chart and kubeconfig are removed
when the test finishes.

## Run the drill in throwaway clusters

`wind_recovery_in_throwaway_clusters` runs the same drill, but `ix local ephemeral run`
makes and deletes each cluster. The end of one run is the loss of its cluster, and
the recovery takes place in the cluster of the next run. The lab service is deployed
with `ix local up` in each cluster. For this test, `ix` in the inputs must have the
`catalog-writer` feature, because the test installs a synthetic module for the profile of
the runs. The runs create their clusters with the default node image of kind and download the
cluster infrastructure. `IX_WIND_NODE` has no effect.

```text
env IX_WIND_REPO=owner/name IX_WIND_INPUTS=/absolute/private/root ./wind_recovery --ignored --exact wind_recovery_in_throwaway_clusters --test-threads=4 --nocapture
```

The regular Rust tests cover transport reset, exact missing-key handling and
the subsecond deadline boundary without starting Docker. Run them with

```text
ix-build run --ticket AGE-2381 --class point -- cargo test -j4 --release --locked -p ix --test wind_recovery -- --test-threads=4 --skip wind_recovery_after_cluster_loss
```
