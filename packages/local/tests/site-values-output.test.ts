import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { execa } from "execa";
import { trace } from "@agent-ix/ix-trace-ts/vitest";
import { stringify as stringifyYaml } from "yaml";
import type { IxConfig } from "../src/config.js";
import type { Deployable } from "../src/discovery.js";
import { siteValuesPath } from "../src/site-values.js";
import { runImageModeUp } from "../src/commands/up-image.js";
import { runSourceModeUp } from "../src/commands/up-source.js";
import { runUp } from "../src/index.js";

vi.mock("execa");

const captured = vi.hoisted(() => ({ preflight: [] as unknown[] }));
vi.mock("../src/phase-table-runner.js", () => ({
  renderPhaseTableRun: vi.fn(async (opts: { preflight: unknown }) => {
    captured.preflight.push(opts.preflight);
    return { failures: [], ingressUrls: [] };
  }),
}));
vi.mock("../src/up-image-controller.js", async () => {
  const actual = await vi.importActual<
    typeof import("../src/up-image-controller.js")
  >("../src/up-image-controller.js");
  return { ...actual, planImageModeUp: vi.fn() };
});

const config: IxConfig = {
  org: "agent-ix",
  hosts: ["dev.ix"],
  internalBaseDomain: "dev.ix",
  externalBaseDomain: null,
  enableExternalHost: false,
  publicBaseUrl: null,
  imageTag: "latest",
  imageRegistry: "ghcr.io/agent-ix",
  helmChartRegistry: "ghcr.io",
  kindClusterName: "ix",
  certManagerVersion: "v1.0.0",
  certManagerTimeoutSeconds: 1,
  certWaitTimeoutSeconds: 1,
  ingressNginxVersion: "v1.0.0",
  ingressNginxTimeoutSeconds: 1,
  rolloutTimeoutSeconds: 30,
};

const deployable: Deployable = {
  name: "web",
  chartRepository: "agent-ix/web",
  version: "0.1.0",
  role: "service",
  title: null,
  category: null,
  tags: [],
  source: null,
  entry: null,
};

/** Concatenate every string in a React element tree. */
function textOf(node: unknown): string {
  if (typeof node === "string") return node;
  if (Array.isArray(node)) return node.map(textOf).join("\n");
  if (node && typeof node === "object" && "props" in node) {
    return textOf((node as { props: { children?: unknown } }).props.children);
  }
  return "";
}

let root: string;
let savedXdg: string | undefined;

function writeSiteFile(app: string, content: string): string {
  const file = siteValuesPath(app);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, content, "utf-8");
  return file;
}

beforeEach(() => {
  root = fs.mkdtempSync(path.join(os.tmpdir(), "ix-site-output-"));
  savedXdg = process.env.XDG_CONFIG_HOME;
  process.env.XDG_CONFIG_HOME = path.join(root, "xdg");
  captured.preflight.length = 0;
  vi.mocked(execa).mockReset();
});

afterEach(() => {
  if (savedXdg === undefined) delete process.env.XDG_CONFIG_HOME;
  else process.env.XDG_CONFIG_HOME = savedXdg;
  fs.rmSync(root, { recursive: true, force: true });
});

describe("Site values output line", () => {
  it("FR-046-AC-7: image mode prints the line only when a file is applied", async () => {
    trace("FR-046-AC-7");
    const file = writeSiteFile("web", "a: 1\n");
    await runImageModeUp(deployable, config, null);
    const withFile = textOf(captured.preflight.at(-1));
    expect(withFile).toContain("Site values:");
    expect(withFile).toContain(file);

    fs.rmSync(file);
    await runImageModeUp(deployable, config, null);
    expect(textOf(captured.preflight.at(-1))).not.toContain("Site values:");
  });

  it("FR-046-AC-7: source mode prints the line only when a file is applied", async () => {
    trace("FR-046-AC-7");
    const devDir = path.join(root, "dev");
    const chart = path.join(devDir, "web", "helm");
    fs.mkdirSync(chart, { recursive: true });
    fs.writeFileSync(path.join(chart, "values.yaml"), "{}\n");
    fs.writeFileSync(path.join(chart, "Chart.yaml"), "name: web\n");
    const file = writeSiteFile("web", stringifyYaml({ a: 1 }));

    await runSourceModeUp(["web"], config, null, devDir);
    const withFile = textOf(captured.preflight.at(-1));
    expect(withFile).toContain("Site values:");
    expect(withFile).toContain(file);

    fs.rmSync(file);
    await runSourceModeUp(["web"], config, null, devDir);
    expect(textOf(captured.preflight.at(-1))).not.toContain("Site values:");
  });
});

describe("Site values are read before the first install", () => {
  it("FR-046-AC-6: runUp with a malformed file for the second name makes no helm or kubectl install call", async () => {
    trace("FR-046-AC-6");
    writeSiteFile("a", "x: 1\n");
    const bad = writeSiteFile("b", "- not a mapping\n");
    await expect(runUp(["a", "b"])).rejects.toThrow(bad);
    const installCalls = vi
      .mocked(execa)
      .mock.calls.filter(
        ([file, args]) =>
          file === "helm" ||
          (file === "kubectl" &&
            Array.isArray(args) &&
            ["apply", "create"].includes(String(args[0]))),
      );
    expect(installCalls).toEqual([]);
    expect(captured.preflight).toEqual([]);
  });
});
