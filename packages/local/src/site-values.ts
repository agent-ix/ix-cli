import fs from "node:fs";
import path from "node:path";
import { configRoot } from "@agent-ix/ix-cli-core";
import { implementing } from "@agent-ix/ix-trace-ts";
import { parse as parseYaml } from "yaml";

/** An operator-owned site values file that exists and parsed as a mapping. */
export interface SiteValues {
  /** Absolute path of the file, passed to Helm with `-f`. */
  path: string;
  values: Record<string, unknown>;
}

/** FR-046-AC-1: `values.d/<app>.yaml` beside `config.d/` in the ix config root. */
export const siteValuesPath = implementing("FR-046-AC-1")(
  function siteValuesPath(app: string): string {
    return path.join(configRoot(), "values.d", `${app}.yaml`);
  },
);

/**
 * FR-046-AC-6: read the optional site values file for `app`. Returns null
 * when the file does not exist; throws, naming the file, when it cannot be
 * read or is not a YAML mapping.
 */
export const loadSiteValues = implementing("FR-046-AC-6")(
  function loadSiteValues(app: string): SiteValues | null {
    const file = siteValuesPath(app);
    let text: string;
    try {
      text = fs.readFileSync(file, "utf-8");
    } catch (err) {
      if ((err as NodeJS.ErrnoException).code === "ENOENT") return null;
      throw new Error(
        `Site values file ${file} cannot be read: ${(err as Error).message}`,
      );
    }
    let parsed: unknown;
    try {
      parsed = parseYaml(text);
    } catch (err) {
      throw new Error(
        `Site values file ${file} is not valid YAML: ${(err as Error).message}`,
      );
    }
    if (
      parsed === null ||
      typeof parsed !== "object" ||
      Array.isArray(parsed)
    ) {
      throw new Error(`Site values file ${file} is not a YAML mapping`);
    }
    return { path: file, values: parsed as Record<string, unknown> };
  },
);

/** The `-f` arguments for an optional site values file. */
export function siteValuesArgs(file: string | null | undefined): string[] {
  return file ? ["-f", file] : [];
}
