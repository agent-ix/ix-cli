---
id: US-002
title: "Developer Monitors Concurrent Service Startup Progress"
type: US
relationships:
  - target: "ix://agent-ix/ix-cli/spec/stakeholder/StR-002"
    type: "implements"
    cardinality: "1:1"
  - target: "ix://agent-ix/ix-local-cli/spec/usecase/US-013"
    type: "migrated_from"
    cardinality: "1:1"
---

## Story

As a **developer**, I want to see the deployment state of each service in real time — which phase it is in, how long it has been running, and whether it is blocked in a queue — so that I can quickly identify stalled or failing services without tailing logs manually.

## Context

FR-048 and FR-162 define the native progress table and its noninteractive output.

## Acceptance

- **US-002-AC-1**: TTY output redraws the entire service table in place without scrolling.
- **US-002-AC-2**: Services blocked on a concurrency pool slot show the `queued` glyph.
- **US-002-AC-3**: Each service row shows elapsed time since its pipeline began.
- **US-002-AC-4**: Moved to FR-048 and FR-162. The named npm component check is withdrawn under FR-206 because the Rust renderer owns the shared progress view.
