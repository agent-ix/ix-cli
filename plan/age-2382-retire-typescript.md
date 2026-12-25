# AGE-2382: Retire the TypeScript ix repositories

Requirement: [FR-206](../spec/functional/host/FR-206-retire-typescript-packages.md). Starts after AGE-2381 has switched, the rollback window has passed and the owner has said to go ahead.

Decided by the owner: the TypeScript is archived once the Rust replacement is in place. No new TypeScript work: consumers move to Rust or are dropped, and no final TypeScript release is made. Deprecation notices are registry metadata. This plan archives nothing by itself: each repository waits for the owner's recorded decision (FR-206-AC-5).

## Who uses what

From `package.json` files on default branches, 2026-12-25. Private consumers are recorded on the Linear ticket. Installs from npm outside the organisation can't be seen this way.

| Package | Public consumers found | Replacement |
| --- | --- | --- |
| `@agent-ix/ix` (`apps/ix`) | users of `ix` | the Rust `ix` under the same package name (FR-205) |
| `@agent-ix/ix-cli-local` | `apps/ix` | `ix-cluster`, `ix-deploy`, `ix-tunnel` |
| `@agent-ix/ix-cli-elements` | `apps/ix` | `ix-elements` |
| `@agent-ix/ix-cli-core` | the three packages above, `cli-agent-evals`, `ix-flow` | `ix-cli-kit` |
| `@agent-ix/ts-plugin-kit` | `ix-cli-core` | none; drop |
| `@agent-ix/ix-ui-cli` (in `ix-ui`) | the three `ix-cli` packages, `ix-cli-core` | `ix-ui` crate for `ix`; `ix-cli-kit` for other tools |

## Work slices

| Wave | Slice | Repository | Content |
| --- | --- | --- | --- |
| 1 | A | `ix-flow` | Leaves `ix-cli-core` with AGE-2371 |
| 1 | B | `cli-agent-evals` | Port off `ix-cli-core` or drop it: owner decision 1 |
| 1 | C | private consumers | See Linear |
| 2 | D | `ix-cli` | Remove `apps/ix`, `packages/local`, `packages/elements`, the pnpm workspace and npm-only workflows; keep the FR-205 packaging and pinned compatibility fixtures; move or withdraw requirements. Deprecation notices for `@agent-ix/ix-cli-local`, `@agent-ix/ix-cli-elements` and the TypeScript versions of `@agent-ix/ix` only. |
| 3 | E | `ix-cli-core` | Deprecation notice for `@agent-ix/ix-cli-core`, README pointer, ready for the owner's archive decision |
| 3 | F | `ts-plugin-kit` | Same for `@agent-ix/ts-plugin-kit`, after E |
| 3 | G | `ix-ui` | Deprecation notice for `@agent-ix/ix-ui-cli`, then remove the command line package only, after E; the rest of the repository stays |

Wave 1 is independent per repository. Wave 2 is one `ix-cli` change and one build. Wave 3 is in dependency order, one repository at a time.

All six packages are on npmjs (checked 2026-12-25), so each has a notice in one of the slices D to G. The Rust `ix` is published under the same name as the TypeScript one, so its notice names a version range that ends at the last TypeScript version.

`ix-cli` has 18 specification files that mention oclif or `ix-cli-core`, among them `spec.md`, `tests.md`, the runtime plugin platform plan, and requirements under `core/`, `local/`, `host/`, `optional/` and `usecase/`. Slice D goes through them one by one: many only cite the npm baseline and stay.

## Acceptance criteria

FR-206-AC-1 to AC-5, and each removal reviewed and tested in the repositories that used the package.

## Open decisions for the owner

| # | Decision | Recommendation |
| --- | --- | --- |
| 1 | `cli-agent-evals`: port to Rust or drop | Port only if its suites are still run; otherwise drop |
| 2 | Rollback window before slice D | One release cycle of at least four weeks after the switch |
| 3 | Do not-yet-ported platforms (Windows) block retirement | No. The last TypeScript version stays on npm. |
| 4 | Archive each repository, one decision for each | The owner decides after the switch. The ticket records each decision before anything is archived. |
