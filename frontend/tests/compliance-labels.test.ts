import { describe, expect, it } from "vitest";

import enUS from "@/locales/en-US.json";
import ptBR from "@/locales/pt-BR.json";

import { FRONTEND_ROOT } from "./source-files";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

const PACKS = join(FRONTEND_ROOT, "../crates/ats-core/src/country_packs");

const ruleIds = readdirSync(PACKS, { withFileTypes: true })
  .filter((entry) => existsSync(join(PACKS, entry.name, "job_rules.tsv")))
  .flatMap((pack) =>
    readFileSync(join(PACKS, pack.name, "job_rules.tsv"), "utf8")
      .split("\n")
      .filter((line) => line !== "" && !line.startsWith("#"))
      .map((line) => line.slice(0, line.indexOf("\t"))),
  );

describe("compliance rule labels", () => {
  it.each([
    ["en-US", enUS],
    ["pt-BR", ptBR],
  ])("%s labels every rule of every country pack", (_locale, bundle) => {
    const label = (id: string) =>
      id.split(".").reduce<unknown>((node, key) => (node as Record<string, unknown> | undefined)?.[key], {
        ...bundle.jobs.workflow.rules,
      });

    expect(ruleIds.length).toBeGreaterThan(0);
    expect(ruleIds.filter((id) => typeof label(id) !== "string")).toEqual([]);
  });
});
