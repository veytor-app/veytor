import { expect } from "@playwright/test";
import tailwindcss from "@tailwindcss/vite";
import { createServer } from "vite";

import { test as base } from "../support/app-test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

/** Serves one fixture host of this folder; `open` loads it in the project's locale and theme. */
export const fixtureTest = (entry: string) =>
  base.extend<{ open: (scenario?: string) => Promise<void> }, { origin: string }>({
    origin: [
      // biome-ignore lint/correctness/noEmptyPattern: Playwright requires a destructured fixture argument.
      async ({}, use) => {
        const cacheDir = await mkdtemp(join(tmpdir(), "room-attempt-"));
        const server = await createServer({
          root: join(import.meta.dirname, "../.."),
          configFile: false,
          cacheDir,
          optimizeDeps: { entries: [`e2e/interview-room/${entry}`] },
          plugins: [tailwindcss()],
          resolve: { tsconfigPaths: true },
          server: { host: "127.0.0.1", port: 0, strictPort: true, hmr: false },
        });
        try {
          await server.listen();
          const address = server.httpServer?.address();
          if (!address || typeof address === "string") throw new Error("Missing fixture server address");
          await use(`http://127.0.0.1:${address.port}`);
        } finally {
          await server.close();
          await rm(cacheDir, { recursive: true, force: true });
        }
      },
      { scope: "worker" },
    ],
    open: async ({ page, origin, appLocale, appTheme }, use) => {
      await page.route("**/fixture.html*", (route) =>
        route.fulfill({
          contentType: "text/html",
          body: `<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1"><body><div id="root"></div><script type="module" src="/e2e/interview-room/${entry}"></script>`,
        }),
      );
      await use(async (scenario = "setup") => {
        await page.goto(`${origin}/fixture.html?locale=${appLocale}&scenario=${scenario}`);
        await expect(page.locator("html")).toHaveClass(appTheme);
        await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
        await expect(page.getByTestId("human")).toBeVisible();
      });
    },
  });
