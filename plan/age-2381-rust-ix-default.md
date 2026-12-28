# AGE-2381: Make the Rust ix the default

Requirements: [FR-204](../spec/functional/host/FR-204-take-over-shared-state.md), [FR-205](../spec/functional/host/FR-205-deliver-through-npm.md), with [FR-057](../spec/functional/host/FR-057-distribution-update-and-parity.md) for parity and rollback.

Decided by the owner: the TypeScript is archived once the Rust replacement is in place. No new TypeScript work is planned here; every change is in Rust, packaging or documents, and the last published npm release stays installable as it is.

Decided by the owner on 2026-12-27: no rollbacks, fix forward. A defect found after the switch is corrected by a newer version. No feature, publication or switch waits for a way back.

## Findings

- The package is `@agent-ix/ix` (published 0.10.3). The unscoped npm name `ix` belongs to an unrelated project.
- The package and its platform packages belong on npmjs, where 0.10.3 is. The 0.10.3 `ix update` reads `https://npm.pkg.github.com/` by default, which answers 404 for `@agent-ix/ix`. A plain `ix update` therefore fails and keeps the TypeScript `ix`. Publishing to GitHub Packages as well would not help, because it needs a login to install.
- Publishing as `latest` switches users who run `npm install -g @agent-ix/ix`, `npm update -g` or `ix update --registry https://registry.npmjs.org/`. Stage under another dist-tag until the owner says yes. Users have to be told the command (FR-205-AC-7).
- A registry that npm has for the `@agent-ix` scope wins over `--registry` (checked with npm 9.2). Our own machines that point the scope at a local registry need `--@agent-ix:registry=https://registry.npmjs.org/`.
- npm refuses a package whose `os` or `cpu` does not fit before it touches the installed version (checked with npm 9.2: `EBADPLATFORM`, and the earlier version still ran). This protects Windows users.
- [FR-139](../spec/functional/host/FR-139-prove-update-owner.md) confirms only Cargo installs. An npm install gets manual instructions today, so FR-205 changes it.
- The npm build declares an empty `oclif.plugins` list and no plugin installer, so there is no supported way for a user to have added an oclif plugin. Confirm against the published 0.10.3 tarball and `ix-cli-core`; if confirmed, record it and write no replacement or message.
- The shared age store is refused on XFS and OverlayFS, and on Windows ([compatibility](../docs/compatibility.md)). A daily machine with such a home can't run the dogfood period on the age backend. After the switch, its users enter those secrets again into the keyring or stay on the TypeScript version (FR-204). The npm `ix` picks the keyring first and uses age only when the keyring is not available or age is selected, so this should affect few users. macOS reads the store on local APFS and HFS+ volumes.
- The npm version must be above 0.10.3. The crate is at 0.12.0, because the tags `v0.11.0` and `v0.11.1` exist and npm has neither. Every published module manifest accepts it (`host = ">=0.1.0"`).

## Work slices

All slices are in `ix-cli`.

| Wave | Slice | Content |
| --- | --- | --- |
| 1 | A | Parity report and fixes from the AGE-2360 suites; the list of accepted differences |
| 1 | B | FR-204: `ix config takeover` and `--undo`, the check for a TypeScript `ix` before each age write, the notice and confirmation for doubtful `true` settings, which every switched user reaches without a takeover (amends FR-087), refusal on XFS, OverlayFS and macOS volumes that FR-080 does not admit, cluster carry-over tests |
| 1 | C | FR-205: npm package and platform packages built from the release archives, `os` and `cpu` limits, launcher refusal, npm update owner, package README, amend FR-057, FR-139, FR-140 |
| 2 | D | One combined build and test of wave 1, one review, one PR |
| 3 | E | Publish under the dist-tag `next` with `release.yml` ([steps](../docs/release-candidates.md#publish-on-npm), owner approval), run daily on our machines with the TypeScript `ix` still installed |
| 3 | F | Recovery drill and one service's end-to-end tests on the Rust `ix` |
| 4 | G | Owner decides; move `latest`; release notes and documents with the switch commands, the takeover command, the settings to confirm and the last TypeScript version for unsupported platforms |

The daily period needs the two installed side by side under different command paths. Takeover (B) is exercised on copies of real homes with the TypeScript `ix` off `PATH`. On the daily machines it is refused while the TypeScript `ix` is on `PATH`, because the two have no shared write lock. Secrets in the age store are written there with the TypeScript `ix`.

## Ready to switch

1. Every parity command passes or is a listed, approved difference.
2. FR-204 and FR-205 pass on each supported platform.
3. The recovery drill and one service's end-to-end tests pass on the Rust `ix`.
4. Peter says yes.

The return to 0.10.3 stays documented for platforms without a binary. It is tested and is no condition of the switch.

## Open decisions for the owner

| # | Decision | Recommendation |
| --- | --- | --- |
| 1 | npm packaging. A small launcher script is needed somewhere. | Per-platform optional packages with a few lines of plain JavaScript as `bin`; no postinstall download |
| 2 | Supported platforms at switch | Linux x86_64 and arm64, macOS arm64 and x86_64. Windows users stay on the last TypeScript version. |
| 3 | Length of the daily period | Two weeks without a blocking defect |
| 4 | Licence and source availability for the public binary ([FR-057-AC-4](../spec/functional/host/FR-057-distribution-update-and-parity.md)) | Approve before wave 3 |
| 5 | Which service's end-to-end tests gate the switch | The one most used with `ix local` |
| 6 | Age stores on XFS: users enter the secrets again, or a verified access check is built first | Users enter them again, with the release notes saying so. Ask for the access check only if the daily period shows real users who depend on it. |
