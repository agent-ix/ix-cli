# AGE-2380: Publishers outside Agent IX

Requirements: [FR-202](../spec/functional/catalog/FR-202-listing-provenance.md), [FR-203](../spec/functional/catalog/FR-203-withdrawn-releases.md).

## Findings

- A user can already add a catalog of their own. This work is only about listing in the official one (AGE-2370).
- A source binds one publisher today ([FR-072](../spec/functional/catalog/FR-072-catalog-sources.md)), and the official catalog requirement of AGE-2370 says that its index asserts `agent-ix`. Both stay true under FR-202: the top-level publisher names the operator of the catalog, and the official index adds a `publishers` list and a publisher on each outside entry.
- An operator can register any source with publisher `agent-ix`. FR-202 therefore decides first party by the source, not by the name.
- The index rejects unknown fields, so a released host cannot read an index with a field that it does not know. AGE-2370 therefore puts the fields in the format before the first public `ix` release: `publishers` (FR-202), `withdrawals` (FR-203) and `assignments` ([FR-200](../spec/functional/optional/FR-200-reserve-tool-roots.md)). The entry's publisher and review record (FR-202) and the `replacement`, `status` and `revision` of a withdrawal (FR-203) are part of the same format. This plan builds what the host does with the fields and changes no format.
- A publisher's archive has to be reachable from the catalog's own origin ([FR-116](../spec/functional/catalog/FR-116-locate-locked-artifacts.md)), so the official catalog has to host or mirror the reviewed bytes.
- Module code runs as the user. Review and digests identify the bytes; they do not confine them. The guide says so.

## Work slices

| Wave | Slice | Repository | Content |
| --- | --- | --- | --- |
| 1 | A | `ix-module` | Publisher name rules and reserved names |
| 1 | B | `ix-cli` | FR-202 and FR-203 in the marketplace and host, on the index types of AGE-2370. The first-party source rule comes from AGE-2378 slice E. |
| 2 | C | `agent-plugins` | Publisher record (name, repository, proof), manually started check that runs `ix module validate` and `ix module test` on the exact artifact, review rule, withdrawal procedure |
| 2 | D | `agent-plugins` | Guide with a passthrough example that needs no SDK and a structured example |
| 3 | E | all | End to end with a test publisher: claim, list, install, withdraw, observe on a second machine |

Starts after AGE-2370 and AGE-2378 slice E. Neither waits for this plan. A host released before slice B reads an index with withdrawals but does not act on them, so an outside publisher is listed only after slice B is released.

Wave 1 is one combined build of `ix-module` and `ix-cli`. The check in slice C is run by hand or by a manual workflow trigger. The owner keeps automatic pull request checks off, and no slice adds a pull request, merge or commit trigger. The reviewer runs the check on the exact artifact and records the result before the merge. The check calls `ix`, with no new script logic.

## Name claim

A publisher opens a pull request that adds its name with a GitHub organisation or user. The proof is a file at a fixed path in a repository under that account, naming the publisher and the pull request. Names follow the module grammar. `agent-ix`, `ix` and look-alikes are reserved. A name is never reassigned.

## Acceptance criteria

1. FR-202 and FR-203 criteria pass.
2. A test publisher outside the organisation goes from claim to installed module by following the guide alone.
3. A listing change that alters bytes behind an accepted version is rejected.
4. A withdrawal reaches a machine that already has the release on its next catalog refresh, and lifting it does too.
5. No workflow in `agent-plugins` starts from a pull request, merge or commit unless the owner has turned that on.

## Open decisions for the owner

| # | Decision | Recommendation |
| --- | --- | --- |
| 1 | Who reviews community entries, and how fast | A named Agent IX maintainer for each entry. No service promise. |
| 2 | The ticket asks for automatic checks on a listing pull request, and automatic checks are off today | Keep them off. The manual check covers the first outside publishers. Only the owner turns automatic runs on. |
| 3 | Does `blocked` stop an installed copy | Yes, for malicious or data-destroying releases only |
| 4 | Open the module SDK | Not now. Publish passthrough first and the protocol schema; revisit when a publisher asks for structured mode. |
| 5 | Terms for publishers (licence, takedown) | Needed before the first outside listing. The owner supplies the text. |
