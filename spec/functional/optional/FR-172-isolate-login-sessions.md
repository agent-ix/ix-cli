---
id: FR-172
title: "Keep login sessions separate for each host"
type: FR
object: state_machine
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/core/FR-022"
    type: specifies
  - target: "ix://agent-ix/ix-cli/spec/functional/core/FR-023"
    type: specifies
  - target: "ix://agent-ix/ix-cli/spec/functional/secrets/FR-078"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-076"
    type: requires
---

# Keep login sessions separate for each host

## Description

The `agent-ix/auth` module shall keep each host's tokens and metadata under
keys of that host, so that a change to one session leaves every other session
unchanged.

## Inputs

- A host from the command line, or no host for every recorded session.
- The user configuration root, the backend setting and the age store
  selection of the invocation. Project configuration supplies no input.

## Outputs

- `core.auth-access-token-<slug>` and `core.auth-refresh-token-<slug>` in the
  selected credential store of [FR-078](../secrets/FR-078-resolve-declared-credentials.md).
- One `auth.hosts.<slug>` record in the user's `config.yaml` with `expiresAt`,
  `audience`, `scope` and `host`. A record never contains a token.

ADR-001 keeps these IDs for login so that a session works in both entrypoints.
The module declares no secret in its own namespace.

`<slug>` follows the [baseline algorithm](ix://agent-ix/ix-cli-core/FR-017). It
is the lowercase host and port with each other character run replaced by a
hyphen, followed by a 32-bit hash of the host and port. If the record at a slug
names another host, then the module treats the requested host as absent and
refuses its login with `host_conflict`.

## Operations

### lock

The module shall hold one exclusive lock per host while a login performs
begin and complete, and while a logout performs clear. A command that finds
the lock taken waits for it. The operating system releases the lock when its
process ends. Commands for different hosts do not wait for each other.

A login takes the lock after the approval, so that a pending approval blocks
no other command. The lock is an empty owner-only file `auth/<slug>.lock` in
the user configuration root. The module keeps the file after a logout. A
logout that finds nothing to delete takes no lock.

The npm entrypoint takes no such lock. An overlapping npm login or logout for
the same host is outside this guarantee.

### begin

Confirm that the store accepts a write and that the configuration file is
valid. Then replace the record with an incomplete one, whose `expiresAt` is 0.

### complete

Write the refresh token, or delete the previous one if the service returned
none. Write the access token. Publish the complete record last.

### clear

After taking the lock, read the record again. If it differs from the record
that the logout selected, then keep the record and its tokens and fail with
`config_conflict`. If another logout already removed it, then report the host
as absent. Otherwise mark the record incomplete, delete both tokens and remove
the record.

`ix logout --host <host>` clears one host, also when only its tokens remain.
`ix logout` clears each recorded host in slug order and continues after a
failure. If the selected store held no token of a complete session, then the
module warns that another credential store may still hold it.

### report

`ix whoami` lists recorded sessions in slug order with host, audience and
expiry. It marks expired and incomplete sessions. `--host` limits the list to
one host. The command reads no credential store. Without a session it says so,
names `ix login <host>` and exits 0.

If the configuration file cannot be read or validated, then each command fails
instead of reporting that no session exists. Invalid arguments exit Invalid
under [FR-049](../host/FR-049-host-dispatch-lifecycle.md). Any other failure,
and a logout that leaves a selected session in place, exits 1.

## States

| State | Description |
|---|---|
| Absent | No record. |
| Incomplete | A record without a usable expiry. Reported as not authenticated. |
| Complete | A record that matches the stored tokens. Usable until its expiry. |

## Transitions

| From | To | Trigger | Guard | Emits |
|---|---|---|---|---|
| Absent | Incomplete | begin | Store and configuration accept the write | |
| Complete | Incomplete | begin | Store and configuration accept the write | |
| Incomplete | Incomplete | begin | Store and configuration accept the write | |
| Incomplete | Complete | complete | Both token changes succeeded | |
| Complete | Absent | clear | Both deletions succeeded | |
| Incomplete | Absent | clear | Both deletions succeeded | |
| Complete | Incomplete | clear | A deletion failed after the record was marked | |

An interruption leaves the last published state. Another login or logout for
the host recovers from Incomplete.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-172-AC-1 | Log in to two fixture hosts and log out of one. The other host's record and tokens are unchanged and `whoami` still lists it. The cleared host is reported as not logged in. | Test |
| FR-172-AC-2 | `whoami` reports host, audience and expiry, marks expired and incomplete sessions, and exits 0 for no session and for an unknown host. It makes zero credential store calls. | Test |
| FR-172-AC-3 | A failure injected at each store and configuration write of a login leaves the previous session or an incomplete one, never a complete record with mismatched tokens. A repeated login succeeds. | Test |
| FR-172-AC-4 | With two sessions and a deletion that fails for one, `logout` clears the other, reports the failure, exits 1 and keeps an incomplete record of the failed host. A repeated logout clears it. | Test |
| FR-172-AC-5 | `logout` without a session reports that nothing was stored and exits 0. Without `--host` it makes zero store calls. With `--host` it also deletes tokens that have no record. | Test |
| FR-172-AC-6 | A shared read-only age store and an invalid configuration file each refuse a login with zero requests and no state change. An invalid configuration file also fails `whoami` and `logout`. | Test |
| FR-172-AC-7 | Slugs equal the baseline's output for names, ports, addresses and separator variants. A record that names another host is neither overwritten nor cleared through the colliding slug. | Test |
| FR-172-AC-8 | A session or backend setting in project configuration has no effect on the three commands. | Test |
| FR-172-AC-9 | Logging out of a complete session whose tokens are absent from the selected store removes the record, warns with `tokens_missing` and exits 0. | Test |
| FR-172-AC-10 | A login that finishes after a logout selected the record, but before the logout has the lock, keeps its record and tokens, and the logout fails with `config_conflict`. A login that overlaps a logout or another login that holds the lock waits, and then stores a complete record with its own tokens. | Test |

## Dependencies

- [Whoami](../core/FR-022-ix-whoami.md) and [logout](../core/FR-023-ix-logout.md)
- [Login credentials](../../architecture/ADR-001-rust-ix-host.md#configuration-and-credentials)
