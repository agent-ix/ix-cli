#!/usr/bin/env node
// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

// Starts the native ix of the platform package that npm installed.
"use strict";

const { spawn } = require("node:child_process");
const { version, optionalDependencies } = require("../package.json");

const REFUSED = 2;

function refuse(reason) {
  const platform = `${process.platform}-${process.arch}`;
  console.error(`error: ix cannot start on ${platform}: ${reason}.`);
  console.error("       Try: npm install -g @agent-ix/ix@0.10.3");
  process.exit(REFUSED);
}

function olderThan(found, needed) {
  const [major, minor] = found.split(".").map(Number);
  const [neededMajor, neededMinor] = needed.split(".").map(Number);
  return major < neededMajor || (major === neededMajor && minor < neededMinor);
}

function binary() {
  const name = `@agent-ix/ix-${process.platform}-${process.arch}`;
  if (!Object.hasOwn(optionalDependencies, name)) {
    refuse("the platform is not supported");
  }
  let path;
  let manifest;
  try {
    path = require.resolve(`${name}/bin/ix`);
    manifest = require(`${name}/package.json`);
  } catch {
    refuse(`the package ${name} is not installed`);
  }
  if (manifest.version !== version) {
    refuse(`the package ${name} has version ${manifest.version}, not ${version}`);
  }
  const needed = manifest.ix?.glibc;
  if (needed) {
    process.report.excludeNetwork = true;
    const found = process.report.getReport().header.glibcVersionRuntime;
    if (!found || olderThan(found, needed)) {
      refuse(`ix needs glibc ${needed} or newer`);
    }
  }
  return path;
}

const child = spawn(binary(), process.argv.slice(2), { stdio: "inherit" });
child.on("error", (error) => refuse(error.message));
// The terminal sends an interrupt to both processes. ix decides how to end.
process.on("SIGINT", () => {});
for (const signal of ["SIGTERM", "SIGHUP"]) {
  process.on(signal, () => child.kill(signal));
}
child.on("exit", (code, signal) => {
  if (signal) {
    process.removeAllListeners(signal);
    process.kill(process.pid, signal);
  } else {
    process.exit(code);
  }
});
