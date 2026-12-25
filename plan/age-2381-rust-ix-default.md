# AGE-2381: Make the Rust ix the default

Requirements: [FR-204](../spec/functional/host/FR-204-take-over-shared-state.md), [FR-205](../spec/functional/host/FR-205-deliver-through-npm.md), with [FR-057](../spec/functional/host/FR-057-distribution-update-and-parity.md) for parity and rollback.

Decided by the owner: the TypeScript is archived once the Rust replacement is in place. No new TypeScript work is planned here; every change is in Rust, packaging or documents, and the last published npm release is the rollback target as it is.

## Findings

- The package is `@agent-ix/ix` (published 0.10.3). The unscoped npm name `ix` belongs to an unrelated project.
- The npm `ix update` installs the latest published version, so publishing the Rust build as `latest` switches every user who updates. Stage under another dist-tag until the owner says yes.
- [FR-139](../spec/functional/host/FR-139-prove-update-owner.md) confirms only Cargo installs. An npm install gets manual instructions today, so FR-205 changes it.
- The npm build declares an empty `oclif.plugins` list and no plugin installer, so there is no supported way for a user to have added an oclif plugin. Confirm against the published 0.10.3 tarball and `ix-cli-core`; if confirmed, record it and write no replacement or message.
- The shared age store is refused on XFS and OverlayFS, and on macOS and Windows ([compatibility](../docs/compatibility.md)). A daily machine with such a home can't run the dogfood period on the age backend.
- The crate version is 0.1.0. The npm version must be above 0.10.3.

## Work slices

All slices are in `ix-cli`.

| Wave | Slice | Content |
| --- | --- | --- |
| 1 | A | Parity report and fixes from the AGE-2360 suites; the list of accepted differences |
| 1 | B | FR-204: age write takeover, coerced-boolean report, cluster carry-over tests |
| 1 | C | FR-205: npm package and platform packages built from the release archives, npm update owner, amend FR-057, FR-139, FR-140 |
| 2 | D | One combined build and test of wave 1, one review, one PR |
| 3 | E | Publish under a pre-release dist-tag (owner approval), run daily on our machines with the TypeScript `ix` still installed |
| 3 | F | Recovery drill and one service's end-to-end tests on the Rust `ix` |
| 4 | G | Owner decides; move `latest`; update documents |

The daily period needs the two installed side by side under different command paths. Takeover (B) is exercised on copies of real homes, not switched on while the TypeScript `ix` is still in use, because the two have no shared write lock.

## Ready to switch

1. Every parity command passes or is a listed, approved difference.
2. FR-204 and FR-205 pass on each supported platform.
3. The recovery drill and one service's end-to-end tests pass on the Rust `ix`.
4. Rollback to the last TypeScript version is exercised from a switched machine.
5. Peter says yes.

## Open decisions for the owner

| # | Decision | Recommendation |
| --- | --- | --- |
| 1 | npm packaging. A small launcher script is needed somewhere. | Per-platform optional packages with a few lines of plain JavaScript as `bin`; no postinstall download |
| 2 | Supported platforms at switch | Linux x86_64 and arm64, macOS arm64 and x86_64. Windows users stay on the last TypeScript version. |
| 3 | Length of the daily period | Two weeks without a blocking defect |
| 4 | Licence and source availability for the public binary ([FR-057-AC-4](../spec/functional/host/FR-057-distribution-update-and-parity.md)) | Approve before wave 3 |
| 5 | Which service's end-to-end tests gate the switch | The one most used with `ix local` |
