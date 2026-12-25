---
id: FR-122
title: "Admit Cloudflare and registry credentials before tunnel work"
type: FR
relationships:
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-038"
    type: requires
---
# FR-122: Admit Cloudflare and registry credentials before tunnel work

## Description

When an invocation requests cloudflared startup, the tunnel controller SHALL admit the required credentials and chart source before starting it.

## Behavior

Admit the connector chart from FR-123 before any credential work, so that an unsupported installation refuses without a prompt. Resolve `local.cloudflare-tunnel-token` with nonempty `IX_CF_TUNNEL_TOKEN` first, then the selected secret backend. Resolve registry authority separately through the existing registry credential policy. An already admitted local chart artifact uses its existing offline contract and needs no registry credential. Headless explicit up refuses missing required input before mutation. Cluster auto-start uses silent lookup and reports a warning. Only explicit up can use terminal prompts.

First run checks backend write authority before prompting for missing material. Resolve the registry credential before prompting. Capture the masked token and validated domain before durable writes. Store the chosen domain using its existing config transaction, then the token through the selected secrets backend. If token publication fails, report the saved domain and incomplete credential setup with zero Helm or Kubernetes mutations. A usable existing token and default or configured domain cause zero prompts and writes.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-122-AC-1 | Environment and backend sentinels prove precedence. Missing token or registry authority in headless mode produces zero prompts, namespace creation and Helm writes. | Test |
| FR-122-AC-2 | A shared-age backend that would need a write refuses before prompting. Cancel or invalid input leaves both settings and credential state unchanged. | Test |
| FR-122-AC-3 | Interactive first run writes through the admitted backend. A token-store failure after a domain write reports incomplete setup and performs no cluster writes. Valid existing inputs are reused on retry. | Test |

## Dependencies

- [FR-038](./FR-038-cloudflare-tunnel-exposure.md) supplies the existing local contract.
- [Verified cluster authority](./FR-065-cluster-target-authority.md) binds Kubernetes access and target selection.
