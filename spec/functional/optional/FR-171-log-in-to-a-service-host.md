---
id: FR-171
title: "Log in to a service host"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/core/FR-021"
    type: specifies
  - target: "ix://agent-ix/ix-cli/spec/functional/optional/FR-170"
    type: requires
  - target: "ix://agent-ix/ix-cli/spec/functional/optional/FR-172"
    type: requires
---

# Log in to a service host

## Description

When the operator runs `ix login <host>`, the `agent-ix/auth` module shall
obtain tokens from that service through the OAuth 2.0 Device Authorization
Grant.

## Behavior

`<host>` selects the endpoint. It is a host name or address with an optional
port, and an optional `https://` or `http://` scheme. HTTPS is the default.
The module drops a path. It refuses user information, a query, a fragment, a
percent sign, a backslash, white space and any other scheme. Plain HTTP
requires a `dev.ix` or `*.dev.ix` host or `--insecure`.

The module performs these steps in order. A failed step ends the login.

1. Confirm that the session store of
   [FR-172](./FR-172-isolate-login-sessions.md) accepts a write for this host.
2. Read `/.well-known/agentix-service.json` from the service origin. The
   document carries the fields of the
   discovery contract reproduced below from the pinned npm baseline and may carry others.
   The audience must be nonblank single-line text. The device authorization
   and token endpoints must have the service origin. The approval page must
   meet the same HTTP rule as the host.
3. Request a device code with the client ID `ix-cli`, the discovered audience
   and the supported scopes, as JSON.
4. Show the user code and the approval page on stderr. The page address
   carries the user code in its `user_code` parameter. Unless `--no-browser`,
   `IX_NO_BROWSER` or `NO_BROWSER` disables it, start the desktop's browser
   for that page. A browser that cannot start does not affect the login.
5. Poll the token endpoint, waiting the service's interval before each
   request. The interval is at least one second and defaults to five. Each
   `slow_down` adds five seconds. The service's code lifetime, limited to one
   hour, bounds the wait. The module sends no request after it ends.
6. Store the session.

Each request has a 15-second limit and each response a 1 MiB limit. The module
follows no redirect and uses no proxy.

| Response to a poll | Result |
|---|---|
| Success with an access token | Session with the lifetime that the service states, or an expired session without one |
| `authorization_pending`, or status 428 without a known error | Continue |
| `slow_down` | Continue with the longer interval |
| `access_denied` | `access_denied` |
| `expired_token`, or the end of the code lifetime | `expired_token` |
| Anything else | `token_failed` |

Invalid arguments exit Invalid under
[FR-049](../host/FR-049-host-dispatch-lifecycle.md). Any other failed login
exits 1, the baseline status. Each failure writes one diagnostic on stderr and
nothing on stdout. Diagnostics carry a stable code and at most the HTTP
status. The module writes no token, device code or service-supplied error text
to any stream or to configuration.

## Acceptance Criteria

| ID | Criteria | Verification |
|---|---|---|
| FR-171-AC-1 | Against a fixture service, the installed module reads discovery, sends the client ID, audience and scopes, shows the code and page on stderr, polls past `authorization_pending` and reports the login on stdout with exit 0. A host with another port selects another fixture. | Test |
| FR-171-AC-2 | Denial, an expired code, a rejected authorization and an unexpected token response each exit 1 with their code. A previous session for the host stays unchanged. | Test |
| FR-171-AC-3 | A plain HTTP host outside `dev.ix` without `--insecure` and each malformed host fail with zero requests. | Test |
| FR-171-AC-4 | A missing discovery field, a device endpoint with another origin, an approval page with a refused scheme, a redirect and an oversized document each fail before the authorization request. | Test |
| FR-171-AC-5 | With a controlled clock, polls wait the interval, `slow_down` adds exactly five seconds, and no request follows the end of the code lifetime. | Test |
| FR-171-AC-6 | In a desktop session the module starts the browser once with the page address that it shows. Each opt-out starts none. A failing browser leaves the login successful. | Test |
| FR-171-AC-7 | Synthetic tokens, the device code and the service's error text are absent from both streams and from the configuration files after a successful and a failed login. | Test |

## Dependencies

- [Device login](../core/FR-021-ix-login.md)
- [Service URL policy](../../architecture/ADR-001-rust-ix-host.md#configuration-and-credentials)
