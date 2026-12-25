---
id: IT-006
title: "Module invariants and failure recovery"
type: IT
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-085"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/catalog/FR-086"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-061"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-062"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-063"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-064"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-130"
    type: verifies
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-133"
    type: verifies
---

# Module invariants and failure recovery

## Objective

Verify that module resolution is deterministic, that interrupted activation and rollback recover to one committed generation, and that no stale or revoked binding starts work.

## Target Integration

The marketplace resolver, installer, generation store and authority store on a real filesystem, and a bounded model of their publication and authority protocol.

## Preconditions

Use a new state root for each case. Generated cases use a fixed seed, so every run checks the same cases.

## Inputs

Generated catalogs with up to four modules, three versions for each module, two sources for one publisher, version requirements, source restrictions, exact pins, contribution members and dependency cycles. Generated sequences of install, activation, rollback, uninstall, revocation and restored trust.

## Test Procedure

1. Resolve each generated catalog, then resolve a permutation of its sources, entries, requirements and roots. Compare the result with an exhaustive search over every release selection.
   - IT-006-SC-01: The resolver returns a lock exactly when a satisfying acyclic selection exists. The lock has the newest admissible release for each module in canonical search order. Permutations return identical bytes or the same diagnostic.
2. Order generated versions through the catalog index and compare each pair with the version rules of [dependency resolution](../functional/catalog/FR-085-resolve-marketplace-dependencies.md).
   - IT-006-SC-02: Entry order is one total order that is independent of input order.
3. Run every combination of the five rollback refusal conditions.
   - IT-006-SC-03: The first failing condition in the [rejection order](../functional/modules/FR-062-publish-module-activations.md) determines the result, and the generation is unchanged.
4. Apply each generated operation sequence to a real installer.
   - IT-006-SC-04: Receipt and activation IDs are never reassigned. Exactly the bindings of the current generation with currently trusted, active closures start. A refused operation keeps the generation.
5. Stop the process at every lifecycle boundary of a first install, an upgrade, a rollback, an uninstall and a repair. Reopen the state as the stop left it and as a power loss could leave it, repair it and repeat the operation.
   - IT-006-SC-05: Each reader sees one complete committed state or `publication_uncertain`. Repair keeps the observed reference. The repeated operation reaches the same final state as an uninterrupted run.
6. Explore every interleaving of the bounded model, then repeat the search with one protocol step removed at a time.
   - IT-006-SC-06: The complete protocol has no violation. Each weakened protocol has a counterexample.
7. Remove the authority lock, the authority record and each scope lock in turn.
   - IT-006-SC-07: Use fails closed, and the documented recovery restores revocation without reviving a revoked activation.

## Expected Results

Every accepted state is one committed generation with complete receipt closures. Each loss that the recovery contract covers has one explicit way back to service.

