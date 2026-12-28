---
type: FR
id: FR-048
title: "Shared Rust terminal rendering"
relationships:
  - target: "ix://agent-ix/ix-cli/spec/stakeholder/StR-002"
    type: "satisfies"
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-047"
    type: "depends_on"
  - target: "ix://agent-ix/ix-cli/spec/non-functional/local/NFR-002"
    type: "depends_on"
---

## Description

The Rust host shall render its command interface through the reusable terminal UI library in [ADR-001](../../architecture/ADR-001-rust-ix-host.md) and satisfy the rendering and prompt obligations of [FR-047](./FR-047-rust-host-contract.md). The visual reference is the npm `ix` build at `091ba35d93d3d7b74d9e5813a2f8df3a31171c9c`, with `@agent-ix/ix-ui-cli` and `@agent-ix/ix-ui-semantic` both resolved at `0.4.10` by its lockfile. The reference surfaces are `Frame`, `Listing`, `PhaseTable`, the prompt components, the cluster status tables and oclif help. The rules below define the Rust presentation, including alignment, message edits and stream placement.

## Behavior

### Shared components

The UI library shall accept plain Rust view data, caller-owned input and writers, and injectable terminal capabilities and time. Command handlers supply labels, rows and sanitized facts. The host supplies route metadata, stream policy and typed outcomes. Controllers own confirmation decisions, operation state, provider calls, cancellation and exit outcomes. The renderer owns layout, terminal controls and editing state for an active prompt.

| Component | Input and responsibility |
|-----------|--------------------------|
| Theme and frame | Resolve semantic styles and render the orbit header, connectors, indentation and completion line. Listings and progress share this frame. |
| Listing and table | Render titled groups, items with descriptions, informational key/value rows, notes and aligned table cells from ordered data. |
| Phase progress | Render immutable snapshots of ordered service rows, phase states, durations and ready counts. Render a final ingress block from supplied URLs and configured host suffixes. |
| Prompt | Render confirm, text, masked text, single-select and multi-select prompts. Return a typed submission, decline, or cancellation to the caller. |
| Help | Render usage, arguments, switches, commands and aliases from the same static route metadata the host registers. |
| Diagnostic | Render a severity, safe summary and optional remedy from a typed diagnostic. The host retains the stable code and fields for machine consumers. |

### Interactive lifecycle

One progress session shall own redraws or transition logging for its diagnostic writer until it finishes. The caller publishes snapshots and supplies elapsed time for each draw. At an 80 ms refresh, a terminal session can redraw the latest snapshot while a phase remains active. A pipe session emits only state transitions, including when the caller submits the same snapshot at successive ticks.

The session shall freeze its last frame on completion and restore the prior cursor state. If a draw fails or the controller cancels, the session shall attempt cursor restoration before relinquishing its writer. The renderer shall restore the prior terminal input mode when an interactive prompt returns, including on cancellation and I/O failure. The caller supplies the initial cursor state when it already owns the terminal.

The host shall construct one diagnostic terminal session before dispatch and give native handlers that session and the result writer. This implements the terminal capability and recovery portion of [FR-051](./FR-051-settings-credentials-and-observability.md). The session owns stderr while a progress view, prompt or diagnostic writes to it. To prompt mid-progress, the live view yields the writer and clears its redraw region. When the prompt returns, the view resumes from the latest semantic snapshot. A diagnostic written mid-progress follows the same steps and stays above the resumed view. When the handler finishes by rendering a terminal error, the session records that delivery and the route boundary propagates the status without emitting the error again.

### Theme and layout

Columns are zero-based display cells from the start of the frame. Width calculations shall ignore terminal styling and count wide and combining characters by their rendered cells. A wrapped line shall align to the first cell of its text. At narrow widths, descriptions and status can wrap or move below their labels. Preserve decision-critical names, values and URLs by wrapping. Output shall stay inside the supplied width on supported terminals.

| Element | Layout |
|---------|--------|
| Header | Five cells of indicator, then `[ <title> ]` with `[` at column 5. A resting `⊙` and failed `⊗` both occupy column 2. A running header cycles the reference five-cell orbit every 240 ms. Flatten title line breaks to a space. Use ` · ` between the canonical command and an optional target. |
| Connectors | Place `┌─┘` at column 0 between the header and any preflight or body. Place `└─┐` at column 0 between preflight and body when both exist. Use `\|` at column 0 between preflight rows. |
| Listing | Cyan `•` and dim information `·` at column 0, followed by one space. Put item descriptions after `  — `. Group headings start at column 0 and use the bold accent. Notes start at column 4. |
| Table | Render boxed tables with a shared border, one cell of horizontal padding, text aligned left and numeric values aligned right. Compute column widths once from headers and cells. Wrap cells while retaining the column boundaries, or stack labeled cells if the minimum widths do not fit. |
| Phase progress | Use dim `·` for pending and a yellow `⏳` for queued, as specified for [concurrent startup](../local/FR-003-concurrent-startup.md). Use the cyan braille cycle at 80 ms for running, cyan `•` for done and terracotta `○` for failed. Mark cancelled rows with dim `○` and the label `cancelled`, and skipped rows with dim `○` and the label `skipped`. Place markers at column 2 and names at column 4. Give the status column one space after the widest name. Right-align elapsed times with one decimal place and an `s` suffix in a field of at least six cells. Place the dim elapsed/ready summary below the rows and failure details at column 6. |
| Ingress | In a successful presentation, use `  ◎ Ingress · <host>`, then `  └─┐` and `    →  <url>`. Style URLs with accent and underline. Group by the longest matching hostname suffix on a label boundary, using the full hostname when none matches. Keep group order by first occurrence and row order within each group. |
| Completion | After one blank line, use `✧` at column 0 for success and warning, and `⊗` for failure, then one space and the summary. A warning uses yellow text. A failed frame uses the same error message format as an unframed diagnostic. |
| Prompt | Use accent `? ` at column 0 before the question, then ` › ` on the next line for confirm, text and masked input. Confirm displays `(y/N)` or `(Y/n)` according to the supplied default. Select rows reserve two cells for `› ` or two spaces. Multi-select puts `[•] ` or `[ ] ` after the selection indicator. Hints and validation messages start at column 2, with errors in terracotta. Mask password input with `•` and display a fixed eight bullets after submission. |
| Help | After the short summary, order applicable sections as `VERSION`, `USAGE`, `ARGUMENTS`, `FLAGS`, `GLOBAL FLAGS`, `DESCRIPTION`, `TOPICS`, `COMMANDS`, `EXAMPLES`. Put the usage line at column 2 with the reference `$ ` prefix. Indent command and flag names by two spaces. Leave at least two cells between names and descriptions, align the descriptions within each section, and use the description column for continuations. If the widest name leaves fewer than 16 cells for a description, put the section's descriptions on lines below their names at column 4. |

The default dark palette shall use cyan foreground (SGR 36), yellow (33), and gray (90) for brackets and the resting orbit. The orbit tones shall use gray and ANSI 256 indices 60, 67, 75 and 117 from the pinned semantic package. Use SGR dim for connectors and secondary text, and ANSI 256 index 167 (`#d75f5f`) for errors. The light palette shall use ANSI 256 indices 30 for accent, 94 for warning, and 240 for gray. The light palette keeps the orbit tones and index 167 for errors. The resolved `IX_THEME` from [FR-020](../core/FR-020-core-plugin-schema.md) selects light or dark explicitly. Auto uses the supplied terminal background preference, with dark as the fallback. Theme selection preserves glyphs, spacing and copy.

### Messages and streams

Each diagnostic shall state the failed action or invalid input and its subject in one summary. Include a second line prefixed by `Try:` when a known action can resolve it. Align the remedy with the summary text. Show each distinct cause once. The route boundary shall suppress an error only when the same diagnostic record, including its typed fields, was successfully delivered as a final diagnostic in that invocation. A failed progress run can show a single aggregate count and one actionable detail per failing service. Warnings report the condition using the same summary and optional remedy layout. Piped diagnostics use `error: ` or `warning: ` followed by the summary. The host supplies sanitized text. The UI shall render control characters from display values as visible text.

Successful human reports and help go to stdout. An interactive report may style its presentation when stdout is a terminal. Primary payload bytes, including version and machine output, use the kit's unstyled result writer. Host warnings, errors, prompts and live progress go to stderr. Keep any command-specific stdout payload or completion summary required by [ADR-001](../../architecture/ADR-001-rust-ix-host.md) on stdout. On a successful progress run with ingress results, finish the live stderr frame before writing the ingress block to human stdout.

Resolve capabilities per stream. Human TTY surfaces shall use the kit's automatic color decision with `NO_COLOR`. Redirected reports keep their static layout as plain text and suppress terminal controls, even if the other stream is interactive. Piped progress emits `[T+<seconds>s] <service>: <phase> <state>` once per state transition, in arrival order, with elapsed seconds to one decimal place. A machine result request, including a malformed request that selects machine result mode, shall suppress styling and cursor controls on stderr. The diagnostic format is selected independently. Explicit JSON diagnostics serialize the typed kit record when requested alone or together with a machine result. Human diagnostics use plain text when a machine result is requested. Structured module events use the host renderer. Executable passthrough follows the byte and stream contract in [FR-047](./FR-047-rust-host-contract.md).

An interactive prompt shall require terminal input and terminal stderr. A machine result request leaves a confirmation available there. The session then asks in plain text: it writes the question once and the answer once to stderr, without styling or cursor controls. Every other prompt is unavailable with a machine result, and every prompt is unavailable with JSON diagnostics. For destructive cluster teardown the first prompt names the target and defaults to No, then an affirmative answer requires an exact case-sensitive name match. Decline, cancellation and unavailable interaction exit successfully with zero destructive calls. A mismatched name returns the nonzero outcome in [FR-006](../local/FR-006-cluster-down.md). An accepted `--yes` bypasses both prompts.

## Acceptance Criteria

| ID | Criteria | Verification |
|----|----------|--------------|
| FR-048-AC-1 | At 80 columns, render the default-tap listing data and compare the result with the listing fixture below. Assert the color and connector tokens separately on the colored terminal. Empty body fixtures omit the body connector and keep one blank line before the completion. | Test |
| FR-048-AC-2 | Render the same listing, warning and failure with `IX_THEME=dark`, `light`, and `auto`, supplying light, dark and unspecified backgrounds. Strip styling and compare the full layout for equality. Assert the palette above for bracket, accent, warning and error spans. With `NO_COLOR` set, the same TTY captures contain zero styling sequences. | Test |
| FR-048-AC-3 | Render a cluster-status fixture with ready and unready nodes and unhealthy pods. Assert the `NAME ROLE STATUS AGE` and `NAMESPACE NAME PHASE RESTARTS` headings, matching border positions per table and right edges for restart counts `2` and `12`. Render names containing `界` and `é` at 80 and 40 cells. At nine cells, verify a long label and value fit the stacked layout without clipping. | Test |
| FR-048-AC-4 | Drive a deployment progress fixture through pending, queued, running, done and failed snapshots using a fake clock. Apply redraws to an 80-column test screen at fixed ticks and after completion. Assert the header `ix local up · auth` stays at the same column, the registry appears in preflight, and mixed-width service names share a status column and elapsed right edge. Success freezes `elapsed 12.1s · 2/2 ready`. A failure shows `1 service failed` once with a row detail. With URLs for `dev.ix` and `apps.dev.ix`, assert grouping follows longest suffix and source order. | Test |
| FR-048-AC-5 | Capture root help, `ix local cluster --help` and `ix local init --help` at 80 and 40 columns. Assert usage, heading order, continuation alignment and agreement with the static registry, including the cluster routes and init flags from [FR-047](./FR-047-rust-host-contract.md). Repeat with an invalid optional installation and assert identical help and zero provider calls. | Test |
| FR-048-AC-6 | Compare the visible screen and piped stderr for an unknown route, malformed known invocation and inactive provider. Assert a single primary diagnostic and at most one remedy per cause, empty stdout and no raw subprocess stack trace or injected secret sentinel. Assert command-not-found, Invalid and Refused, respectively. Feed the tap refusal record to the renderer and compare it to the frame and plain fixture below. | Test |
| FR-048-AC-7 | Capture stdout and stderr separately with both piped, stdout piped and stderr TTY, and stdout TTY and stderr piped. Verify a plain result on a stdout pipe and a styled human report on terminal stdout, diagnostic placement on stderr, and exactly one progress line per transition on a stderr pipe. Assert machine stdout matches the expected bytes. On terminal stderr, a malformed `ix version --json` request emits a plain human diagnostic. Adding `--diagnostics-format=json` emits just the typed diagnostic record. | Test |
| FR-048-AC-8 | Drive a reusable confirmation prompt that names `'ix'`. Verify ` › (y/N)` on the next line, that Enter returns decline, that Escape returns cancellation, and that an input pipe returns without reading a key. | Test |
| FR-048-AC-9 | Render an equivalent listing, diagnostic, help page and progress snapshot from a test consumer that imports the UI library without the host, router or providers. Verify matching rendered bytes for identical view data and capabilities. Inspect the dependency graph and callers for one owner of palette, layout and terminal controls. | Test |
| FR-048-AC-10 | Drive the reusable prompts with default choices and a password sentinel. Assert the focused single-select row starts with `› ` and retains label alignment as focus moves. Toggle a multi-select row and verify `[ ]` changes to `[•]` with the label at the same column. Verify the frozen password summary displays eight bullets with zero occurrences of the sentinel in captured bytes. Check restored cursor and input mode after submission and Escape. | Test |
| FR-048-AC-11 | Drive a terminal progress session at successive 80 ms ticks and finish with a final snapshot. Assert one current frame, a final frame left on screen, and restoration of the supplied cursor state. Write a diagnostic between two snapshots and assert it stays above the resumed frame, and that a pipe receives it in arrival order. Interrupt an active renderer with an injected writer error and assert it attempts cursor restoration. Interrupt a real terminal prompt with an output error, then compare terminal input attributes before and after. | Test |
| FR-048-AC-12 | At the host entrypoint, redirect stdout while stdin and stderr share an 80-column PTY. Assert help and version output on stdout stays plain and a human diagnostic on terminal stderr retains its enabled styling. Through the same dispatch path, drive an injected native handler that uses the invocation session to yield progress to a prompt and resume after submission or Ctrl-C. Verify restored terminal attributes and one resumed snapshot. Verify the host reports the same rendered and returned error once and emits both errors when their diagnostic records differ. With stderr redirected or explicitly requested as JSON, assert static output and no cursor controls. | Test |
| FR-048-AC-13 | Request a machine result with stdin and stderr on a terminal, and ask a confirmation. Accept, decline and cancel return the matching answer. Stderr has the question and the frozen answer once each, with zero escape sequences. With an input pipe, a stderr pipe, JSON diagnostics or a text prompt, the session returns cancellation, reads no key and writes nothing. | Test |

### FR-048-AC-1

Compare the rendered listing as terminal cells at width 80 in a UTF-8 locale.

```text
  ⊙  [ ix elements tap list ]
┌─┘
• github.com/agent-ix  — (root)

✧ 1 tap configured.
```

### FR-048-AC-6

The tap refusal fixture renders the failed frame.

```text
  ⊗  [ ix elements tap remove ]

⊗ Cannot remove the root tap 'github.com/agent-ix'.
```

When stderr is a pipe the same failure emits `error: Cannot remove the root tap 'github.com/agent-ix'.` followed by a newline. A bare diagnostic on a colored terminal uses the same `⊗ ` prefix without the frame header. `ix local cluster up` uses the command-not-found outcome with the remedy `Try: ix local init`.

### Native command verification

| Controller owner | Command acceptance |
|------------------|--------------------|
| [AGE-2355](https://linear.app/agent-ix/issue/AGE-2355) | Verify the installed `ix elements tap list` reports the default tap on stdout with empty stderr. Verify root-tap removal exits nonzero, emits the refusal once on stderr, and leaves stdout empty. |
| [AGE-2349](https://linear.app/agent-ix/issue/AGE-2349) | Verify `ix local cluster status` renders the node and pod tables from observed state. Verify teardown through its real PTY route with default decline, Escape, wrong name, exact name, `--yes`, and unavailable interaction. Only the exact name after confirmation or `--yes` permits the destructive call. |
| [AGE-2352](https://linear.app/agent-ix/issue/AGE-2352) | Verify `ix up auth` drives the rendered phase lifecycle from real controller snapshots and emits only rendered ingress URLs. |
| [AGE-2339](https://linear.app/agent-ix/issue/AGE-2339) and [AGE-2340](https://linear.app/agent-ix/issue/AGE-2340) | Verify config and secrets route failures use stderr once and preserve their machine stdout contracts. |

## Dependencies

- [Rust host and module boundaries](../../architecture/ADR-001-rust-ix-host.md)
- [Consistent terminal UX](../../stakeholder/StR-002-consistent-terminal-ux.md)
- [Legacy UI routing and confirmation requirements](../../non-functional/local/index.md)
- [ix-cli-kit stream discipline](https://github.com/agent-ix/ix-cli-kit/blob/main/spec/functional/FR-003-stream-discipline.md) and [color decision](https://github.com/agent-ix/ix-cli-kit/blob/main/spec/functional/FR-005-colour-resolution.md)
