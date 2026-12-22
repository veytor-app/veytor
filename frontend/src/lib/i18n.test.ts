import { afterEach, describe, expect, it, vi } from "vitest";

import enUS from "@/locales/en-US.json";
import ptBR from "@/locales/pt-BR.json";

import { createI18n } from "./i18n";

describe("i18n", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("defaults to en-US and translates pt-BR", () => {
    const english = createI18n("en-US");
    const portuguese = createI18n("pt-BR");
    expect(english.t("nav.overview")).toBe(enUS.nav.overview);
    expect(portuguese.t("nav.overview")).toBe(ptBR.nav.overview);
    expect(ptBR.nav.overview).not.toBe(enUS.nav.overview);
  });

  it("logs console.error for a missing key (i18n rule 7)", () => {
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => undefined);
    const instance = createI18n("pt-BR");
    // Cast: the key is intentionally missing from the typed resources.
    instance.t("nav.doesNotExist" as "nav.overview");
    expect(consoleError).toHaveBeenCalledWith(expect.stringContaining('Missing i18n key "nav.doesNotExist"'));
  });

  it("formats the document title as <page heading> · Veytor", () => {
    const portuguese = createI18n("pt-BR");
    expect(portuguese.t("common.titleTemplate", { page: portuguese.t("nav.overview") })).toBe(
      `${ptBR.nav.overview} · Veytor`,
    );
  });
});
