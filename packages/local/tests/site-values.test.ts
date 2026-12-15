import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { execa } from "execa";
import { trace } from "@agent-ix/ix-trace-ts/vitest";
import { stringify as stringifyYaml } from "yaml";
import type { IxConfig } from "../src/config.js";
import type { Deployable } from "../src/discovery.js";
import { loadSiteValues, siteValuesPath } from "../src/site-values.js";
import {
  buildHelmInstallArgs,
  buildUmbrellaInstallArgs,
  type ChildInstall,
} from "../src/up-image-controller.js";
import { planSourceModeUp } from "../src/up-source-controller.js";
import { runImageModeUp } from "../src/commands/up-image.js";

vi.mock("execa");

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

const child: ChildInstall = {
  name: "web",
  chartRef: "oci://ghcr.io/agent-ix/web",
  chartVersion: "0.1.0",
  namespace: "apps",
};

let root: string;
let savedXdg: string | undefined;

function writeSiteFile(app: string, content: string): string {
  const file = siteValuesPath(app);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, content, "utf-8");
  return file;
}

function indexOfFirstSet(args: string[]): number {
  return args.findIndex((a) => a === "--set" || a === "--set-string");
}

beforeEach(() => {
  root = fs.mkdtempSync(path.join(os.tmpdir(), "ix-site-values-"));
  savedXdg = process.env.XDG_CONFIG_HOME;
  process.env.XDG_CONFIG_HOME = path.join(root, "xdg");
  vi.mocked(execa).mockReset();
});

afterEach(() => {
  if (savedXdg === undefined) delete process.env.XDG_CONFIG_HOME;
  else process.env.XDG_CONFIG_HOME = savedXdg;
  fs.rmSync(root, { recursive: true, force: true });
});

describe("site values file", () => {
  it("FR-046-AC-1: lives in values.d beside config.d in the config root", () => {
    trace("FR-046-AC-1");
    expect(siteValuesPath("observability")).toBe(
      path.join(root, "xdg", "ix", "values.d", "observability.yaml"),
    );
  });

  it("FR-046-AC-5: a missing file loads as null", () => {
    trace("FR-046-AC-5");
    expect(loadSiteValues("observability")).toBeNull();
  });

  it("FR-046-AC-6: invalid YAML, a non-mapping and an unreadable path all name the file", () => {
    trace("FR-046-AC-6");
    const file = writeSiteFile("bad", "a: [unclosed\n");
    expect(() => loadSiteValues("bad")).toThrow(file);
    writeSiteFile("list", "- a\n- b\n");
    expect(() => loadSiteValues("list")).toThrow(siteValuesPath("list"));
    writeSiteFile("empty", "");
    expect(() => loadSiteValues("empty")).toThrow(siteValuesPath("empty"));
    fs.mkdirSync(siteValuesPath("dir"), { recursive: true });
    expect(() => loadSiteValues("dir")).toThrow(siteValuesPath("dir"));
  });
});

describe("image mode arguments", () => {
  it("FR-046-AC-2: umbrella install passes -f before every --set", () => {
    trace("FR-046-AC-2");
    const file = writeSiteFile("obs", "global:\n  x: 1\n");
    const args = buildUmbrellaInstallArgs(
      "obs",
      "/tmp/obs.tgz",
      "apps",
      config,
      "v1",
      [child],
      null,
      file,
    );
    expect(args.filter((a) => a === "-f")).toHaveLength(1);
    const at = args.indexOf("-f");
    expect(args[at + 1]).toBe(file);
    expect(at).toBeLessThan(indexOfFirstSet(args));
  });

  it("FR-046-AC-3: single-service install passes -f before every --set", () => {
    trace("FR-046-AC-3");
    const file = writeSiteFile("web", "ix-service:\n  x: 1\n");
    const args = buildHelmInstallArgs(child, config, "v1", file);
    const at = args.indexOf("-f");
    expect(args[at + 1]).toBe(file);
    expect(at).toBeLessThan(indexOfFirstSet(args));
  });

  it("FR-046-AC-5: without a file the arguments carry no -f", () => {
    trace("FR-046-AC-5");
    const single = buildHelmInstallArgs(child, config, "v1", null);
    const umbrella = buildUmbrellaInstallArgs(
      "obs",
      "/tmp/obs.tgz",
      "apps",
      config,
      "v1",
      [child],
      null,
      null,
    );
    expect(single).not.toContain("-f");
    expect(umbrella).not.toContain("-f");
    const file = writeSiteFile("web", "a: 1\n");
    const withFile = buildHelmInstallArgs(child, config, "v1", file);
    expect(withFile.filter((a) => a !== "-f" && a !== file)).toEqual(single);
  });

  it("FR-046-AC-6: a malformed file fails runImageModeUp before any helm or kubectl call", async () => {
    trace("FR-046-AC-6");
    const file = writeSiteFile("web", "- not\n- a mapping\n");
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
    await expect(runImageModeUp(deployable, config, null)).rejects.toThrow(
      file,
    );
    expect(vi.mocked(execa)).not.toHaveBeenCalled();
  });
});

describe("source mode slicing", () => {
  function makeApp(devDir: string): void {
    const appChart = path.join(devDir, "obs", "helm", "obs");
    fs.mkdirSync(appChart, { recursive: true });
    fs.writeFileSync(
      path.join(appChart, "Chart.yaml"),
      stringifyYaml({
        apiVersion: "v2",
        name: "obs",
        dependencies: [{ name: "alpha" }, { name: "beta" }],
      }),
    );
    fs.writeFileSync(
      path.join(appChart, "values.yaml"),
      stringifyYaml({ global: { from: "repo" }, alpha: { target: "repo" } }),
    );
    for (const name of ["alpha", "beta"]) {
      const dir = path.join(devDir, "obs", "helm", name);
      fs.mkdirSync(dir, { recursive: true });
      fs.writeFileSync(path.join(dir, "Chart.yaml"), `name: ${name}\n`);
      fs.writeFileSync(path.join(dir, "values.yaml"), "{}\n");
    }
  }

  it("FR-046-AC-4: each child gets global plus its own key after the repo overlay", async () => {
    trace("FR-046-AC-4");
    trace("FR-046-AC-7");
    const devDir = path.join(root, "dev");
    makeApp(devDir);
    const file = writeSiteFile(
      "obs",
      stringifyYaml({
        global: { from: "site" },
        alpha: { target: "host-a.example.test" },
        other: { ignored: true },
      }),
    );
    const plan = await planSourceModeUp(["obs"], config, null, devDir, {});
    try {
      expect(plan.siteValuesFiles).toEqual([file]);
      const alpha = plan.installs.find((i) => i.name === "alpha")!;
      const beta = plan.installs.find((i) => i.name === "beta")!;
      const alphaSite = alpha.valuesFiles.at(-1)!;
      expect(alpha.valuesFiles.at(-2)).toContain("alpha.values.yaml");
      expect(fs.readFileSync(alphaSite, "utf-8")).toBe(
        stringifyYaml({
          global: { from: "site" },
          target: "host-a.example.test",
        }),
      );
      expect(fs.readFileSync(beta.valuesFiles.at(-1)!, "utf-8")).toBe(
        stringifyYaml({ global: { from: "site" } }),
      );
    } finally {
      plan.dispose();
    }
  });

  it("FR-046-AC-5: without a file the child values files are unchanged", async () => {
    trace("FR-046-AC-5");
    const devDir = path.join(root, "dev");
    makeApp(devDir);
    const plan = await planSourceModeUp(["obs"], config, null, devDir, {});
    try {
      expect(plan.siteValuesFiles).toEqual([]);
      const alpha = plan.installs.find((i) => i.name === "alpha")!;
      const beta = plan.installs.find((i) => i.name === "beta")!;
      expect(alpha.valuesFiles).toHaveLength(2);
      expect(beta.valuesFiles).toHaveLength(2);
      expect(
        alpha.valuesFiles.some((f) => f.endsWith(".site-values.yaml")),
      ).toBe(false);
    } finally {
      plan.dispose();
    }
  });

  it("FR-046-AC-6: a malformed file fails the plan and names the file", async () => {
    trace("FR-046-AC-6");
    const devDir = path.join(root, "dev");
    makeApp(devDir);
    const file = writeSiteFile("obs", "just a string\n");
    await expect(
      planSourceModeUp(["obs"], config, null, devDir, {}),
    ).rejects.toThrow(file);
  });
});
