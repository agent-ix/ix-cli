# AGE-2380: Publishers outside Agent IX

Requirements: [FR-202](../spec/functional/catalog/FR-202-listing-provenance.md), [FR-203](../spec/functional/catalog/FR-203-withdrawn-releases.md).

## Findings

- A user can already add a catalog of their own. This work is only about listing in the official one (AGE-2370).
- A source binds one publisher today ([FR-072](../spec/functional/catalog/FR-072-catalog-sources.md)). A shared official catalog needs a set of publishers. AGE-2370 should not freeze the one-publisher form.
- The index has no withdrawal field and rejects unknown fields, so hosts released before FR-203 cannot read an index that has one. Put the field, or a versioned second file, in the format before the first public `ix` release.
- A publisher's archive has to be reachable from the catalog's own origin ([FR-116](../spec/functional/catalog/FR-116-locate-locked-artifacts.md)), so the official catalog has to host or mirror the reviewed bytes.
- Module code runs as the user. Review and digests identify the bytes; they do not confine them. The guide says so.

## Work slices

| Wave | Slice | Repository | Content |
| --- | --- | --- | --- |
| 1 | A | `ix-module` | Publisher name rules, reserved names, withdrawal and provenance types shared by writer and reader |
| 1 | B | `ix-cli` | FR-202 and FR-203 in the marketplace and host, `ix marketplace index` writes the fields |
| 2 | C | `agent-plugins` | Publisher record (name, repository, proof), pull request check that runs `ix module validate` and `ix module test` on the exact artifact, review rule, withdrawal procedure |
| 2 | D | `agent-plugins` | Guide with a passthrough example that needs no SDK and a structured example |
| 3 | E | all | End to end with a test publisher: claim, list, install, withdraw, observe on a second machine |

Wave 1 is one combined build of `ix-module` and `ix-cli`. The check in slice C is run by hand or by manual workflow trigger until the owner enables automatic runs; the ticket asks for automatic checks. It calls `ix`, with no new script logic.

## Name claim

A publisher opens a pull request that adds its name with a GitHub organisation or user. The proof is a file at a fixed path in a repository under that account, naming the publisher and the pull request. Names follow the module grammar. `agent-ix`, `ix` and look-alikes are reserved. A name is never reassigned.

## Acceptance criteria

1. FR-202 and FR-203 criteria pass.
2. A test publisher outside the organisation goes from claim to installed module by following the guide alone.
3. A listing change that alters bytes behind an accepted version is rejected.
4. A withdrawal reaches a machine that already has the release on its next catalog refresh.

## Open decisions for the owner

| # | Decision | Recommendation |
| --- | --- | --- |
| 1 | Who reviews community entries, and how fast | A named Agent IX maintainer for each entry. No service promise. |
| 2 | Enable automatic pull request checks on `agent-plugins` | Yes, for this repository only, without secrets |
| 3 | Does `blocked` stop an installed copy | Yes, for malicious or data-destroying releases only |
| 4 | Open the module SDK | Not now. Publish passthrough first and the protocol schema; revisit when a publisher asks for structured mode. |
| 5 | Terms for publishers (licence, takedown) | Needed before the first outside listing. The owner supplies the text. |
