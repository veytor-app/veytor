import { defineConfig, devices } from "@playwright/test";

import type { AppOptions } from "../e2e/support/app-test";

// The standalone fixture needs neither a database nor the live outreach routes.
export default defineConfig<AppOptions>({
  testDir: "../e2e",
  testMatch: "enrollment-components.spec.ts",
  forbidOnly: true,
  outputDir: "../test-results/enrollment",
  use: { video: "on" },
  projects: (["en-US", "pt-BR"] as const).flatMap((appLocale) =>
    (["light", "dark"] as const).map((appTheme) => ({
      name: `${appLocale}-${appTheme}`,
      use: { ...devices["Desktop Chrome"], appLocale, appTheme, colorScheme: appTheme },
    })),
  ),
});
