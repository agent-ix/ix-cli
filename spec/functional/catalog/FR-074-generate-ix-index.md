---
id: FR-074
title: "Generate a standalone IX marketplace index"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-072"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: derives_from
---

# Generate a standalone IX marketplace index

## Description

When asked to generate an IX marketplace index, the marketplace shall write
`ix-index.json` to the selected directory using the same catalog type that
search reads.

## Behavior

The writer validates the typed publisher and entries and canonicalizes entry
and contribution ordering before serializing compact JSON without a trailing
newline. The same inclusive 1 MiB limit applies to canonical output and input.
It publishes the complete index
by atomic replacement of the designated filename. Validation failure leaves
an existing index, neighboring catalogs and consumer state intact. The writer
takes local typed input. Generating an index makes no network calls, activates
no modules and has no consumer installation side effects.

`ix marketplace index <input> --output-dir <directory>` reads a local V1
document with the normal catalog byte limit and publishes the generated index
in the selected existing directory.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-074-AC-1 | Equivalent publisher inputs with entries and contribution kinds in different orders produce byte-identical `ix-index.json`. The standard catalog reader accepts the generated file and returns the expected records. | Test |
| FR-074-AC-2 | Successful and rejected generation leave neighboring agent catalogs and consumer sentinels byte-identical. Rejected generation preserves the previous IX index. | Test |
| FR-074-AC-3 | The native index route generates `ix-index.json` in the selected directory. The normal discovery route reads that file, and the adjacent catalog remains byte-identical. | Test |

## Dependencies

- [Catalog format and validation](./FR-072-catalog-sources.md)
- [Host authoring and publication boundaries](../host/FR-052-module-contribution-integration.md)
