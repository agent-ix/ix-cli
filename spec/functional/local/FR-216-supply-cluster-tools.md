---
id: FR-216
title: "Supply the cluster programs that a machine lacks"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-065"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-185"
    type: requires
---
# FR-216: Supply the cluster programs that a machine lacks

## Description

When a local cluster operation needs `kind`, `kubectl` or `helm` and the machine does not have it, the host SHALL use its own pinned copy, so that a machine with Docker and `ix` needs no other installation.

## Behavior

The host looks for the program in the absolute directories of `PATH`. A program found there is used, whatever its version. Otherwise the host uses its pinned copy.

| Program | Version | Source |
|---|---|---|
| `kind` | v0.33.0 | `https://github.com/kubernetes-sigs/kind/releases` |
| `kubectl` | v1.37.4 | `https://dl.k8s.io/release` |
| `helm` | v3.22.2 | `https://get.helm.sh` |

The host holds one SHA-256 digest for each program on Linux and macOS, on x86-64 and arm64. The digest is part of the `ix` binary and never comes from the download server. On another platform the host refuses and names the program to install.

A copy is in `~/.cache/ix/tools/<program>/<version>`. If it is absent, then the host downloads it over HTTPS when the program is first needed. The download goes to a temporary file. Only when its digest equals the pinned one does the host put the program in place, in one step. The digest of `helm` covers its release archive, from which the host takes the one program file. A failed, interrupted, oversized or different download leaves no program and no temporary file, and the operation fails before it starts the program. A download that sends nothing for 60 seconds fails, and so does one that takes longer than ten minutes.

One process at a time downloads a program. Another that needs the same program waits for it, within the same ten minutes, and then uses the copy. A process that is killed can leave its temporary file. The next download of that program and version removes it.

An operation with `--offline` never downloads. If a program is absent, then it refuses and names it. A deployment looks for `helm` before it reads or changes a release, so a missing program is an error and not an unreadable release.

`ix local ephemeral run` makes all three programs available before it creates anything. Its `--timeout` includes that time: when it ends during a download, the run stops the download, creates nothing and exits 124. `ix local ephemeral cleanup` makes `kind` available before it removes the first cluster. The `PATH` of the children ends with the directories of the copies in use, so the given command can start the three programs too. A program of the operator's `PATH` keeps its precedence.

Docker is not supplied.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-216-AC-1 | A program in an absolute directory of `PATH` is used and nothing is downloaded. A program in a relative entry is not used. | Test |
| FR-216-AC-2 | An absent program is downloaded once from its pinned address and is executable. The next use downloads nothing. The program of an archive is the named file of that archive. | Test |
| FR-216-AC-3 | A download with another digest, one over the size limit, one that fails and one that is interrupted each return an error and leave neither a program nor a temporary file. | Test |
| FR-216-AC-4 | An offline operation without the program refuses, names the program and downloads nothing. | Test |
| FR-216-AC-5 | Each program has an HTTPS address and a SHA-256 digest for Linux and macOS on x86-64 and arm64. An unsupported platform is refused. | Test |
| FR-216-AC-6 | The children of a throwaway run receive the operator's `PATH` followed by the directories of the copies. | Test |
| FR-216-AC-7 | On Linux with Docker as the only program in `PATH`, a throwaway run deploys the profile of a service, its command reaches the service with the supplied `kubectl`, and the cluster is deleted. | Test |
| FR-216-AC-8 | An interrupt of `ix local ephemeral cleanup` and the `--timeout` of a throwaway run each end a download that receives nothing. They exit 130 and 124 and leave no temporary file. A download that keeps sending ends at its time limit. | Test |
| FR-216-AC-9 | A download removes the temporary file that a killed one left. A process that waited for the download of another uses that copy and downloads nothing. | Test |

## Dependencies

- [FR-065](./FR-065-cluster-target-authority.md) binds each program call to the selected cluster.
- [FR-185](./FR-185-throwaway-environment.md) runs the command in a throwaway cluster.
- [FR-143](../host/FR-143-environment-doctor.md) reports the programs.
