---
id: FR-143
title: "Diagnose the environment for a command surface"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-139"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-142"
    type: requires
---

# Diagnose the environment for a command surface

## Description

When the operator runs `ix doctor`, the Rust host shall report the installation, update policy and external tools of the selected command surfaces with a remedy for each problem.

## Behavior

- The host shall reserve the `doctor` command root. It accepts any of the surfaces `update`, `local`, `tunnel`, `elements` and `marketplace`, and checks all of them when none is named.
- The report shall state the running version, source revision and executable path, the installation owner and pin or the failed ownership fact, and whether automatic checks and installation are active with the reason when they are not. It shall state the cached candidate and its age when one applies.
- The host shall check these tools for the surfaces that use them:

| Surface | Tools |
|---|---|
| `update` | `git`, and the package manager of a confirmed installation: `cargo` or `npm` |
| `local` | `docker`, `kind`, `kubectl`, `helm` |
| `tunnel` | `kubectl`, `helm` |
| `elements` | `git` |
| `marketplace` | `git` |

- The host shall resolve each tool from absolute `PATH` entries and run only its local version command, limited to five seconds. The command shall start in the tool's own directory, so that a project file cannot select another program. It shall accept Git 2.38 or newer, and Cargo at or above the Rust version that the `ix` package declares. Other tools have no declared minimum and report their version.
- Where the host can supply `kind`, `kubectl` or `helm` ([FR-216](../local/FR-216-supply-cluster-tools.md)), a missing one is not a problem. The report shall state the version and path of the downloaded copy, or that `ix` downloads the pinned version when it is first needed.
- For each problem, the host shall emit one diagnostic that names the tool, the surfaces that need it and a remedy: `dependency_missing`, `dependency_failed` or `dependency_incompatible`. Invalid settings that change the update policy yield `config_invalid` and refer to `ix config doctor`.
- The completed report returns the kit Ok outcome without problems and Partial with any problem.
- The doctor shall perform zero remote calls, installs, deployments, cluster calls and writes.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-143-AC-1 | With every tool present, the report lists each tool's version and path and succeeds. Selecting one surface runs only that surface's tools. | Test |
| FR-143-AC-2 | A missing, a failing, a hanging and an outdated tool each return Partial and one diagnostic with the tool, its surfaces and a remedy. A tool in a relative `PATH` entry is missing. A missing tool that the host supplies is reported with its pinned version and is not a problem. | Test |
| FR-143-AC-3 | Confirmed, pinned and unconfirmed installations report their owner evidence and policy state. An invalid update setting is reported and leaves installation disabled. | Test |
| FR-143-AC-4 | Fixtures that log every call record only local version commands. The configuration, cache, install root and working directories are unchanged. | Test |

## Dependencies

- [Update owner](./FR-139-prove-update-owner.md)
- [Update policy](./FR-142-cached-update-notices.md)
- [Configuration diagnostics](./FR-077-config-routes.md)
