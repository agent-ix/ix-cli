// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

// npm checks `os` and `cpu` separately, so it admits macOS on Intel, which has no
// binary. Failing here makes npm keep the ix that is already installed.
"use strict";

if (process.platform === "darwin" && process.arch === "x64") {
  console.error("error: ix has no binary for darwin-x64. Use an arm64 Node.js on Apple silicon.");
  console.error("       On an Intel Mac: npm install -g @agent-ix/ix@0.10.3");
  process.exit(1);
}
