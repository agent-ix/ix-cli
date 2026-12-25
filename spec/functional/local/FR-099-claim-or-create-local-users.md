---
id: FR-099
title: "Claim invitations and create local users in the selected tenant"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-040"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-043"
    type: requires
  - target: "ix://agent-ix/identity/FR-032"
    type: requires
---
# FR-099: Claim invitations and create local users in the selected tenant

## Description

The identity controller SHALL run headless invitation acceptance and report the last confirmed stage of composite user creation.

## Behavior

`accept-invite <token>` requires exactly one password source: `--password-stdin` or `--generate`, with `--show-generated` implying generation. The token remains a positional compatibility input and is transferred to the provider only through the protected request body. A successful claim returns the user and default tenant. An expired or used token, policy rejection, rate limit, and administrator refusal remain distinct.

`create-user <email> --tenant <id>` validates the tenant and password source before issuing the invite. The controller SHALL confirm that acceptance produced the requested default tenant before reporting creation success or saving a credential. Preserve the username and vault-name defaults, optional display name, supplied or generated password, and optional `agent-browser auth save` through stdin. Missing browser support or `--no-save-vault` leaves a successful creation with an explicit unsaved disposition. If vault storage fails, then the controller SHALL report that identity creation succeeded and vault storage failed.

An acceptance failure after invitation reports the last confirmed stage and offers recovery through the existing invitation routes. Retry observes the user or invitation where the admitted provider supports that observation. An uncertain or unauthorized observation results in explicit recovery guidance. A diagnostic SHALL keep any invitation token, generated password and reset link out of its text. The Rust recovery hint identifies the pending account and the authorized revoke or fresh-invite route.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-099-AC-1 | Password input and generation each accept one valid invite. Conflicting modes, blank input, and invalid or expired, already-used or administrator tokens never produce a successful claim or disclosure. | Test |
| FR-099-AC-2 | Create uses the exact tenant in its invitation. A different returned tenant does not reach success or vault save. Successful creation in the intended tenant uses the selected vault behavior and never passes a password in provider argv. | Test |
| FR-099-AC-3 | Acceptance failure after a successful invite and vault failure after acceptance yield distinct last confirmed stages. A sentinel invite token appears zero times in failure output, logs, argv and notes. Restart or retry performs zero blind invite reissues or duplicate claims. | Test |

## Dependencies

- [Headless acceptance](./FR-040-auth-accept-invite.md) and [composite user creation](./FR-043-auth-create-user.md) supply the command surface.
- [Invitation](./FR-098-invite-and-revoke-local-users.md) supplies the first creation stage.
