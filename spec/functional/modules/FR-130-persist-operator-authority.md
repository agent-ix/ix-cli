---
id: FR-130
title: "Persist operator trust and operation grants"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-060"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/modules/FR-064"
    type: requires
---

# Persist operator trust and operation grants

## Description

The marketplace shall keep the operator's artifact trust decisions and
operation grants in one durable authority record per IX state root, separate
from receipts, catalogs, manifests and project data.

## Behavior

The record is `authority.json` in the module lifecycle state directory. It is
a versioned document readable and writable only by its owner. One declared
type serves its reader and writer. It holds no credential value.

| Entry | Exact binding |
|---|---|
| Trust decision | Trust authorization ID, installation scope, complete artifact identity and origin. The origin is the configured catalog source or the canonical linked directory. |
| Operation grant | Grant ID, installation scope, qualified module, receipt ID, activation ID, command path, operation name and version, service audience and the declared secret name, if any. |

A trust decision or grant applies only to a request that equals its binding
in every field. Trust for one source, publisher, artifact, scope or origin
conveys nothing to another. A grant's secret is a name that the granted
module declares. The host qualifies it with the module's storage namespace.

The marketplace shall issue trust authorization and grant IDs from one
increasing serial stored in the record. A removed ID is never issued again
while the record exists. After the record is lost, [recovery](#recovery) can
issue again only an ID that no retained generation references. Activations
reference trust IDs only and a grant names its exact activation, so such an ID
restores neither an activation nor a grant.
Recording trust for a binding that is already trusted keeps its ID.

A holder of a [receipt lease](./FR-064-authorize-module-use.md) reads the
record under a shared cross-process lock. A change takes the exclusive lock
and then the root publication guard. If its lock is no longer the current lock
file, then the change shall fail with cause `authority_lock_missing`. It
validates the complete record, writes the replacement durably and then
releases both. The authority lock precedes every other lifecycle lock.
The first change creates the lock file before the record. If the host stops
during a change, then a later process sees the complete old record or the
complete new record.

If the record is absent, then no trust or grant exists. If the record has an
unsupported version, an unknown field, a duplicate ID, an ID above the stored
serial, a malformed value, access permissions for another user or no lock
file, then the marketplace shall return `state_invalid`, authorize nothing
and accept no change. A missing lock file has the typed cause
`authority_lock_missing`. If the record or its lock cannot be read, then the
marketplace shall return `storage_unavailable`, authorize nothing and accept
no change.

### Recovery

| Loss | Recovery |
|---|---|
| The lock file beside a valid record | [Explicit repair](./FR-133-manage-operator-authority.md) restores the lock. Every recorded decision applies again. |
| A damaged record | The operator removes the record, which withdraws every decision, and approves each artifact and grant again. |

A lease or a change that began before the loss still holds the missing lock,
so a new lock does not exclude it. When creating a lock file, the marketplace
shall hold the root publication guard and the exclusive publication gate of
every scope in the state root until the new lock is durable. This waits for
every publication, operation start and authority change in progress. A lease
shall authorize nothing if its lock is no longer the current lock file.

Repair changes no decision. If the record is invalid, then repair shall return
`state_invalid` and create no lock, also when the lock exists. If the record
or an existing lock cannot be read, then repair shall return
`storage_unavailable`. If the record is absent, or if it is valid and its lock
exists, then repair shall change nothing.

When the first change creates a record, the marketplace shall start its serial
at the highest trust authorization ID that any retained generation of the
state root references. An activation committed before the record was lost
therefore stays ineligible when its artifact is trusted again. If a retained
generation cannot be read, then the marketplace shall refuse the change with
that failure's code.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-130-AC-1 | Trust recorded in one process authorizes the exact artifact in a new process. A different scope, source, version, platform, digest or origin returns `trust_denied`. | Test |
| FR-130-AC-2 | Revoke by source, by publisher and by artifact digest. Each removes every matching decision in every scope and preserves the others. Trust recorded again for a revoked binding has an ID that was never issued before, including after a restart. | Test |
| FR-130-AC-3 | A grant authorizes its exact activation, command path, operation name and operation version, and returns its audience and qualified secret ID. Changing any one of those request fields returns `capability_denied`. | Test |
| FR-130-AC-4 | An unknown field, an unsupported version, a duplicate ID, an ID above the serial and permissions for another user each return `state_invalid` for trust and grant requests. An absent record denies both. | Test |
| FR-130-AC-5 | A change blocks while another process holds a lease and completes after its release. An interrupted write leaves the previous complete record in force. | Test |
| FR-130-AC-6 | A record without its lock file returns `state_invalid` for trust and grant requests. An unreadable record and an unreadable lock each return `storage_unavailable` for both. In each case a change fails with the same code and preserves the record. | Test |
| FR-130-AC-7 | Remove the lock file beside a valid record. Trust, grant and revocation requests return `state_invalid` with cause `authority_lock_missing`. Repair restores the lock and keeps the record bytes, and the next revocation succeeds. Repair with a current lock, without a record or beside an invalid record creates no lock. Beside an invalid record it returns `state_invalid`, with and without the lock file. | Test |
| FR-130-AC-8 | Remove the lock file while a lease waits at operation start. Repair completes only after that start. A lease taken before the loss that reaches final authorization after the repair returns `state_invalid` with zero starts. Remove the lock file during a change. Repair and a later revocation complete only after that change, and neither change is lost. | Test |
| FR-130-AC-9 | Revoke the trust of an active module, remove the record and trust the same artifact again. The new ID is higher than every ID that the retained generations reference, and the old activation returns `trust_denied`. An unreadable retained generation refuses the first change. | Test |

## Dependencies

- [Receipt lease and revocation](./FR-064-authorize-module-use.md)
- [Broker grant binding](../../architecture/ADR-001-rust-ix-host.md)
- [Module installation and rollback implementation](https://linear.app/agent-ix/issue/AGE-2346)
