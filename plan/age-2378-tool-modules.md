# AGE-2378: Engineering Assurance, Signet, the FSL driver and one private tool as modules

Requirement: [FR-200](../spec/functional/optional/FR-200-reserve-tool-roots.md). This is the outline to split into one ticket for each repository. The private tool's slice is recorded on the Linear ticket.

## Starting state (checked 2026-12-25)

All use `ix-cli-kit`. Release readiness differs:

| Repository | Root | Release today | Gap |
| --- | --- | --- | --- |
| `filament-driver` | `ix fsl` | v0.3.1, Linux and macOS, x86_64 and aarch64 | Archive holds `fsl` and `fsl-plugin-launch`, so the module carries both. No Windows. |
| `engineering-assurance` | `ix assurance` | v0.20.0: one Linux, one macOS arm64, one Windows x86_64 binary | No Linux arm64 or macOS x86_64. The Linux asset name has no architecture. |
| `signet` | `ix signet` | No tag, no release workflow | Workflow, version tag and platform helpers are all new. |

## Prerequisites

- AGE-2370: the official catalog exists and registers in the host.
- AGE-2374: the Quire module is the pattern (manifest, per-platform archive, catalog entry proposal, install ownership in `ix-cli-kit` self-update).
- Artifact delivery: [FR-116](../spec/functional/catalog/FR-116-locate-locked-artifacts.md) reads a package from the index's own HTTPS origin and refuses redirects. GitHub release downloads redirect. AGE-2370 has to settle this before any module here can be listed.

## Work slices

| Wave | Slice | Repository | Content |
| --- | --- | --- | --- |
| 1 | A | `filament-driver` | `ix-module.toml`, two-binary module archive per platform in the existing release, `fsl-plugin-launch` found beside `fsl`, self-update knows source `ix` |
| 1 | B | `engineering-assurance` | Manifest, archives, missing platforms, self-update source. Files the program needs at run time go in the archive. |
| 1 | C | `signet` | Release workflow (tag or manual trigger only), first tag, archives, manifest. Decide which of the broker and platform helpers ship. |
| 1 | D | private | See the Linear ticket. |
| 2 | E | `ix-cli` | FR-200 table and tests, in the same change as the AGE-2379 roots |
| 2 | F | `agent-plugins` | Catalog entries, from each repository's release proposal |
| 3 | G | all | Acceptance on a clean machine for each platform, standalone install beside it |

Wave 1 slices touch separate repositories and run in parallel, one build each. Wave 2 is one `ix-cli` build and one catalog change. Wave 3 needs tags on the wave 1 repositories.

## Acceptance criteria

For each module:

1. `ix <root> <args>` and the standalone program give the same stdout, stderr and exit code on the repository's own command cases.
2. Install, update, rollback and uninstall through `ix` leave the standalone install unchanged, and each copy updates only itself.
3. The release publishes an archive for each agreed platform, and `ix module validate` and `ix module test` pass on the exact artifact.
4. A user without `ix` sees no change.
5. Requirements written with `/specify`, one independent review, tests traced to criteria.

FR-200-AC-1 to AC-3 cover the host.

## Module environment

The host passes a module only the variables of [FR-049](../spec/functional/host/FR-049-host-dispatch-lifecycle.md). Each repository's slice starts by listing the variables its program reads (for example `SSH_AUTH_SOCK`, `GITHUB_TOKEN`) and compares that list with the allowlist. Anything more needs the per-module rule of [FR-201](../spec/functional/optional/FR-201-tool-module-environment.md).

## Open decisions for the owner

| # | Decision | Recommendation |
| --- | --- | --- |
| 1 | Module name for `ix assurance`: `agent-ix/assurance` or `agent-ix/engineering-assurance` | `agent-ix/assurance`, so the module name matches the root |
| 2 | Required platforms | Linux x86_64 and arm64, macOS arm64. Add the others when a user needs them. |
| 3 | Programs that run `quoin` or `quire` find them on `PATH`, where an `ix`-installed module is not | Keep the standalone install as the stated prerequisite for now. A host rule that exposes module binaries is a separate requirement. |
| 4 | Which Signet helpers ship in the module | `signet` alone first. The helpers that need platform signing wait. |
