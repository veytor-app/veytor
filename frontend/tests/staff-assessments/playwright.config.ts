import { defineConfig } from "@playwright/test";

export default defineConfig({
  testDir: ".",
  workers: 1,
  forbidOnly: true,
  use: { video: "on", timezoneId: "UTC" },
  projects: ["en-US", "pt-BR"].flatMap((locale) =>
    (["light", "dark"] as const).map((colorScheme) => ({
      name: `${locale}-${colorScheme}`,
      use: { locale, colorScheme },
    })),
  ),
});
