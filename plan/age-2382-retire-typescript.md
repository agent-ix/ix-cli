# AGE-2382: Retire the TypeScript ix repositories

Requirement: [FR-206](../spec/functional/host/FR-206-retire-typescript-packages.md). Starts after AGE-2381 has switched, the rollback window has passed and the owner has said to go ahead.

Decided by the owner: the TypeScript is archived once the Rust replacement is in place. No new TypeScript work: consumers move to Rust or are dropped, and no final TypeScript release is made. Deprecation notices are registry metadata. This plan archives nothing by itself: each repository waits for the owner's recorded decision (FR-206-AC-5).

## Who uses what

From `package.json` files on default branches, checked again on 2026-12-27. Private consumers are recorded on the Linear ticket. Installs from npm outside the organisation can't be seen this way.

| Package | Public consumers found | Replacement |
| --- | --- | --- |
| `@agent-ix/ix` (`apps/ix`) | users of `ix` | the Rust `ix` under the same package name (FR-205) |
| `@agent-ix/ix-cli-local` | `apps/ix` | `ix-cluster`, `ix-deploy`, `ix-tunnel` |
| `@agent-ix/ix-cli-elements` | `apps/ix` | `ix-elements` |
| `@agent-ix/ix-cli-core` | the three packages above | `ix-cli-kit` |
| `@agent-ix/ts-plugin-kit` | `ix-cli-core` | none; drop |
| `@agent-ix/ix-ui-cli` (in `ix-ui`) | the three `ix-cli` packages, `ix-cli-core` | `ix-ui` crate for `ix`; `ix-cli-kit` for other tools |

## Work slices

| Wave | Slice | Repository | Content |
| --- | --- | --- | --- |
| 1 | A | `ix-flow` | Done: left `ix-cli-core` for a native runner (ix-flow#51, `d9acf315`) |
| 1 | B | `cli-agent-evals` | Done: left `ix-cli-core` on a direct oclif adapter (cli-agent-evals#28, `dcbca294`) |
| 1 | C | private consumers | See Linear |
| 2 | D | `ix-cli` | Remove `apps/ix`, `packages/local`, `packages/elements`, the pnpm workspace and npm-only workflows; keep the FR-205 packaging and pinned compatibility fixtures; move or withdraw requirements. Deprecation notices for `@agent-ix/ix-cli-local`, `@agent-ix/ix-cli-elements` and the TypeScript versions of `@agent-ix/ix` only. |
| 3 | E | `ix-cli-core` | Deprecation notice for `@agent-ix/ix-cli-core`, README pointer, ready for the owner's archive decision |
| 3 | F | `ts-plugin-kit` | Same for `@agent-ix/ts-plugin-kit`, after E |
| 3 | G | `ix-ui` | Deprecation notice for `@agent-ix/ix-ui-cli`, then remove the command line package only, after E; the rest of the repository stays |

Wave 1 is independent per repository. Wave 2 is one `ix-cli` change and one build. Wave 3 is in dependency order, one repository at a time.

Status on 2026-12-27: slices A and B are merged, and no public package manifest outside the packages to be retired names one of them. `ix-flow` keeps its own release 0.3.5 as a development dependency for comparison, so its lockfile still resolves `ix-cli-core` 0.12.0 from the registry. That needs the published version, not this source.

The newest npm releases of `ix-flow` (0.3.5) and `cli-agent-evals` (0.3.1) still depend on `ix-cli-core`. Each needs a new release without it before the notice of slice E, and so does each private consumer that publishes a package. `filament-examples` pins `cli-agent-evals` 0.3.0 in `agent-evals` and moves to its new release first.

All six packages are on npmjs (checked 2026-12-25), so each has a notice in one of the slices D to G. The Rust `ix` is published under the same name as the TypeScript one, so its notice names a version range that ends at the last TypeScript version.

`ix-cli` has 18 specification files that mention oclif or `ix-cli-core`, among them `spec.md`, `tests.md`, the runtime plugin platform plan, and requirements under `core/`, `local/`, `host/`, `optional/` and `usecase/`. Slice D goes through them one by one: many only cite the npm baseline and stay.

## Acceptance criteria

FR-206-AC-1 to AC-5, and each removal reviewed and tested in the repositories that used the package.

## Slice D: decision and evidence

**Draft only.** Leave the PR open and unmerged until the owner records the
switch, the length and end of the rollback window and the separate decision
to retire these sources. The proposed four weeks have no start date in this
draft. A successful local archive test authorizes no switch.

### What stays in the checkout

The Rust host owns command dispatch. Its `ix-dist` package keeps the JavaScript
launcher and per-platform archives. State takeover and reversal remain in
`ix-secrets` and the host. Retain the reader pinned by FR-214, the
[rollback procedure](../docs/switch-from-npm.md), the old age reader and its
public test pair. The Node keyring probe still takes an independently installed
pinned binding on a disposable account. The manual schema job continues to run
the Rust report test. Keep its command available in the root Makefile.

The [replay](../docs/compatibility.md#usage) uses the external reference from
[`091ba35d`](https://github.com/agent-ix/ix-cli/tree/091ba35d93d3d7b74d9e5813a2f8df3a31171c9c).
Its recorded npm behavior and old implementation paths refer to that tree.
The [pre-removal source](https://github.com/agent-ix/ix-cli/tree/9edc644218a684a24a03a5d7ae74c5608bb56847)
also preserves the last workspace, command wrappers, package manifests,
Vitest cases and historical plugin plans. The published rollback package is
`@agent-ix/ix@0.10.3`. The recorded reference commit and the published rollback
version serve different checks.

### Requirements disposition (FR-206-AC-3)

Read the source-specific sections against the pre-removal tree above. The
following decisions apply only to the old implementation. The pinned input and
observable CLI, storage and migration behaviors keep their own tests.

| Earlier contract | Disposition and reason |
|---|---|
| PL-001, plugin tasks 01–06, the gap analysis, handoff, skill proposal and the plugin composition sections of the old master | Withdrawn. A JavaScript runtime loader, capability resolver and oclif plugin discovery would admit code outside the native registry. FR-050, FR-052 and FR-060 through FR-064 govern composition and admission. |
| FR-001, FR-004-AC-4, FR-038-AC-19 | Withdrawn. Package ownership, oclif runner delegation and Vite build entries exist only in the archived workspace. FR-047, FR-049 and FR-050 own native routes, dispatch and command spellings. Keep the original route checks in the replay. |
| FR-002, FR-003, FR-005-AC-7, FR-031, NFR-001, StR-002 and US-002 | Moved to FR-048 and FR-162 for terminal rendering and progress. Withdrawn the npm imports, Ink hooks, source greps, component names and layout paths because Rust receives typed snapshots. |
| FR-010 through FR-013 | Moved to FR-144 through FR-148. Repository discovery, cache compatibility and scaffolding survive. The package entrypoints and the output dependency check in FR-010-AC-5 are withdrawn because ix-elements and ix-ui own these surfaces. |
| FR-020 | Moved to FR-075 through FR-082 and FR-204. The key names and old ciphertext remain replay inputs. The TypeScript schema registration and service class checks are withdrawn because native tests read and write the files directly. |
| FR-021 through FR-023 and US-012 | Moved to FR-170 through FR-172. The optional auth module owns the commands. The core plugin engine, its npm UI wrappers and its monorepo test wiring are withdrawn. The pinned ix-cli-core discovery and slug contracts remain reference observations. |
| FR-030 through FR-033, FR-035 through FR-038 | Moved to FR-053, FR-054, FR-068, FR-105 through FR-114, FR-120 through FR-129 and FR-161. Withdrawn the TypeScript export signatures, loader paths, npm flag constructors and source-file checks. Rust checks the resulting plan, effects, errors and routes. |
| FR-034 | FR-091-AC-3/4 owns organization-scoped snapshots, forced reads and comparisons by full repository identity. FR-162-AC-5/11 owns version changes, the unchanged count, failure retention and JSON totals. Withdraw the loader call sequence, Listing calls, JavaScript exception contract and name-only matching with the npm implementation. Preserve the original output cases in the compatibility replay. |
| FR-039 through FR-045 and FR-046 in `local/auth.md` | Moved to FR-095 through FR-104 and FR-150 through FR-152. Withdrawn package imports, oclif configuration checks, Vitest mocks and greps of old files because the native boundary checks target, tenant, authority and secret custody. FR-046 in the site values file is a separate requirement. Its AC-2 through AC-5 move to FR-108-AC-1 and the others stay. |
| FR-047-AC-12 | Moved npm delivery to FR-205 and FR-214. The requirement to keep a second editable host is withdrawn after the rollback window. The installed npm host remains a rollback and compatibility input under FR-204. |
| TM-001 | Withdrawn as release evidence. It records the baseline test suite. Generate current coverage from trace tags in the Cargo workspace and the separate replay. |

FR-066 through FR-071, FR-171 and FR-172 cite historical npm algorithms.
They require compatibility with observable formats and decisions. These
references do not require a checkout or installation of the old libraries.

### Focused checks on the draft

Run each command in the source-only checkout. The candidate suite needs Node
and npm for local installation into private prefixes. The age tests require
a safe temporary root. On the shared Linux build disk use a protected temporary
directory beneath the sticky system temporary directory. Supply an independent
launcher for the full replay described in the compatibility guide.

```text
ix-build run --ticket AGE-2382 --class point -- cargo test --locked -p ix-dist --test retirement --test candidate -j 4 -- --test-threads=4
ix-build run --ticket AGE-2382 --class point -- env TMPDIR=/tmp CARGO_BUILD_JOBS=4 RUST_TEST_THREADS=4 cargo test --locked -p ix-secrets --test age --test takeover -j 4 -- --test-threads=4
ix-build run --ticket AGE-2382 --class point -- cargo test --locked --manifest-path tests/compatibility/Cargo.toml --test replay --no-run -j 4
```

### Before merging

1. Record successful consumer tests or the owner's explicit drop decision for
   each row of slice D. Confirm the corresponding decisions for slices A to C.
2. Record the switched Rust version and revision, the accepted rollback drill,
   the rollback deadline and the dated owner clearance. Keep the draft blocked
   until the deadline passes. Reconcile the held FR-205 delivery changes before
   review. Remove only the former workspace publisher job.
3. In a clean checkout build the Rust host and apply the focused checks in
   [AGENTS.md](../AGENTS.md). Stage the [native release](../docs/release-candidates.md),
   run the pinned [compatibility replay](../docs/compatibility.md#usage) and
   collect independent evidence for build, tests, replay, release and rollback.
   A fixture or a compiled replay alone cannot close FR-206-AC-4.
4. Validate the spec and inspect the computed matrix for FR-206, FR-204,
   FR-205 and FR-214. Resolve every changed reference before the gate.
5. Separately record the actual notices and exact-version installation results.
   Keep all owners' archive decisions on the tracker.

### Notice text for review only

| Package and range | Proposed notice |
|---|---|
| `@agent-ix/ix@<=0.10.3` | Use the Rust ix provided by the same package on supported targets. Unsupported platforms stay on @agent-ix/ix@0.10.3. |
| `@agent-ix/ix-cli-local`, all published versions | Use the local commands in the Rust ix host. The corresponding libraries are ix-cluster, ix-deploy and ix-tunnel. |
| `@agent-ix/ix-cli-elements`, all published versions | Use the elements commands in the Rust ix host or the ix-elements crate. |

Before any registry work, inspect the version set. Exclude every Rust version
and confirm a clean install through `latest`. A first-party module named `ix`
is distinct from the unrelated unscoped npm name. The draft has no registry
writer, tag action or archive command.

## Open decisions for the owner

| # | Decision | Recommendation |
| --- | --- | --- |
| 1 | `cli-agent-evals`: port to Rust or drop | Closed: kept, and moved off `ix-cli-core` in cli-agent-evals#28 |
| 2 | Rollback window before slice D | One release cycle of at least four weeks after the switch |
| 3 | Do not-yet-ported platforms (Windows) block retirement | No. The last TypeScript version stays on npm. |
| 4 | Archive each repository, one decision for each | The owner decides after the switch. The ticket records each decision before anything is archived. |
