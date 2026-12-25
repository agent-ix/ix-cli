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


## Model Bounds

The model holds one scope with a module and its exact dependency. Two searches cover it:

| Search | Processes | Faults |
|---|---|---|
| Publication | One upgrade with two commits, one rollback of either receipt set, repeated operation starts, repeated repairs, one revocation and one restored trust | Two process stops or power losses |
| Authority | The same without the upgrade, plus authority repair and one unrelated authority change, such as a grant | One process stop or power loss, and two losses of an authority file |

Each lock change, visible rename and directory sync is one step. An authority change takes its lock, takes the root guard, checks its lock and reads the record, replaces the record, and syncs it in separate steps. A power loss independently keeps or reverts the reference, the intent and the authority record. Each search visits every reachable state, so its result holds for every interleaving within the bounds.

The search is an explicit state search in Rust and not a symbolic proof. The protocol state is lock ownership and directory entries, which a symbolic tool would need as the same model. The model is not derived from the implementation: the process-stop tests of step 5 check its commit order against real storage.

## Assumptions

- A rename within one directory is atomic, and a completed sync of a file and its directory survives a power loss.
- File locks exclude every process that opens the same file, and the operating system releases them when a process ends. A network filesystem may not provide this.
- Only `ix` writes the lifecycle directory while an operation is in progress.
- Two different artifacts never have the same SHA-256 digest.

## Counterexamples

Removing one protocol step at a time gives the shortest trace for each violation:

| Removed step | Violation |
|---|---|
| Record an intent before the reference changes | After the writer stops, a start uses a reference that a power loss can revert |
| Sync the reference before the intent is removed | The same |
| Hold the publication gate exclusively | An intent becomes visible between final authorization and the start |
| Compare the planned generation | A rollback replaces an upgrade that it did not plan from |
| Require active exact dependency receipts | A rollback of the dependant alone activates an incomplete closure |
| Hold the authority lease until the start | A revocation completes before the start |
| Wait for scopes before a new authority lock appears | A revocation takes the new lock while a start still holds the missing one |
| Refuse a lease whose lock was replaced | Trust recorded under a new lock does not stop a lease from before the loss |
| Start the serial of a new record above every retained authorization | A new trust decision reissues the ID of a withdrawn one and revives its activation |
| Hold the root guard during an authority change | The lock is lost and restored during a revocation, and a start under the new lock still reads the previous record |
| Refuse a change whose lock was replaced | A revocation that waited for the root guard does not exclude a start under the new lock |

## Coverage Gaps

- A power loss is simulated by editing the files that a boundary had not synced. No test cuts power to a real disk.
- If `root.lock`, `writer.lock` or `publication.lock` is deleted while an operation holds it, a new lock file does not exclude that operation. The tests delete these files only between operations.
- `authority.lock` can be deleted at any time. Its protection depends on `root.lock`, so losing both during one change is not covered.
- If a process stops before a new authority record is durable, another process can start operations under it, and a later power loss can revert it. An install or rollback syncs the directory of the record before it writes a generation, so no activation keeps an ID from a reverted record. No test covers this order.
- An older copy of the authority record is indistinguishable from the current one, so restoring it revives decisions that were revoked since.
- The model has one scope. Two scopes in one race are covered by the ordered fixtures of [FR-062-AC-8](../functional/modules/FR-062-publish-module-activations.md).
- When several refusals apply to a resolution, the tests require the same diagnostic for every input order but do not predict which one is first.
- Generated catalogs stay below the resolver's module and choice limits. Fixed fixtures cover both limits.
- A module command that is refused because the authority lock is missing returns `state_invalid` with the remedy but without the reason. The `ix modules` commands report both.
- Mutation testing of the lifecycle code has not been run.
