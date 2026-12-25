---
id: FR-100
title: "Reset non-admin passwords and complete forced password rotation"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-041"
    type: requires
  - target: "ix://agent-ix/identity/FR-019"
    type: requires
  - target: "ix://agent-ix/identity/FR-020"
    type: requires
---
# FR-100: Reset non-admin passwords and complete forced password rotation

## Description

The local identity controller SHALL distinguish authorization to issue a non-admin reset from the user's proof of authority to complete a password rotation.

## Behavior

`reset-user <email>` accepts a `ResetExpiry` of 1–24 hours, defaulting to one. The host SHALL obtain `ResetAdmission` covering the exact expiry, tenant authority and authoritative reset policy before calling a reset mutation. An admitted provider SHALL enforce tenant and policy, including disabled mode, at the mutation boundary. If the requested expiry is unsupported or the provider cannot enforce current policy, then the host SHALL refuse before reset with a typed diagnostic. Both inspected reset endpoints take only `email_or_username` and issue a fixed one-hour token. The current main handler has no disabled-policy check on this route. Those endpoints alone cannot meet admission.

An acknowledged reset displays its one-time URL and the confirmed expiry. The service's administrator-target refusal directs the caller to explicit recovery. Disabled policy, unsupported expiry, unknown target and unauthorized caller remain distinct. A failed or unknown response causes no automatic reissue.

`rotate-password <email>` requires `--current-password-stdin` and exactly one new-password source, `--new-password-stdin` or `--generate`. `--show-generated` implies generation. Current password is the first line and a supplied new password is the second. Send current credentials only to the bound auth-service password grant. Send the returned rotate-scoped bearer only to the bound identity rotation endpoint with the new password. A normal session token cannot satisfy the rotation capability. Identity owns clearing `must_rotate` and the administrator bootstrap Secret deletion on successful admin rotation.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-100-AC-1 | An admitted provider persists exact default and nondefault reset expiry and success emits one reset URL. An invalid or unsupported TTL, disabled policy at preflight or a policy change to disabled before commit, and a provider unable to enforce policy each leave password state and token storage unchanged. Missing user and administrator-target refusal have distinct safe results. No administrator exec occurs. | Test |
| FR-100-AC-2 | Valid generated and supplied rotation each make exactly the password grant then rotation request, clear fixture `must_rotate`, and emit any requested generated password once after success. | Test |
| FR-100-AC-3 | Missing or conflicting modes, rejected current credential, malformed or wrong-scope token and wrong-cluster authority make zero rotation requests. Policy rejection and lost post-write response make no automatic replay. | Test |

## Dependencies

- [Headless rotation](./FR-041-auth-rotate-password.md) supplies the password grant and identity rotation protocol.
- [Administrator recovery](./FR-097-recover-the-local-administrator.md) handles administrator targets on a separate authority path.
