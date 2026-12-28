import { tanstackStart } from "@tanstack/react-start/plugin/vite";

import tailwindcss from "@tailwindcss/vite";
import viteReact from "@vitejs/plugin-react";
import { defineConfig, searchForWorkspaceRoot } from "vite";

import { apiProxyTarget, viteApiProxy } from "./scripts/api-proxy.ts";

// One origin (ADR 0003 §3): the API's paths are forwarded to the API, so the app and the API share
// the browser origin and the API needs no CORS. See `scripts/api-proxy.ts`.
const apiProxy = viteApiProxy(apiProxyTarget());
const previewProxy = viteApiProxy(apiProxyTarget(), { careersPages: true });

// TanStack Start in SPA/static mode (docs/adr/0001-frontend-spa-static-rendering.md):
// `vite build` prerenders one HTML shell and emits static files only. Any static
// server or CDN that falls back to `index.html` can serve `dist/client`.
export default defineConfig({
  // Brand assets are served exactly as shipped in `assets/brand/`, never copied or redrawn.
  publicDir: "../assets/brand",
  resolve: { tsconfigPaths: true },
  // `cors: false`: with one origin nothing needs CORS, and Vite would otherwise add it for loopback origins.
  server: {
    strictPort: true,
    cors: false,
    proxy: apiProxy,
    // The job editor imports the Country Packs' committed currency and subdivision tables
    // (`src/lib/jobs/reference-data.ts`), the same files the API validates against.
    fs: { allow: [searchForWorkspaceRoot(import.meta.dirname), "../crates/ats-core/src/country_packs"] },
  },
  preview: { strictPort: true, cors: false, proxy: previewProxy },
  environments: {
    client: {
      build: {
        rolldownOptions: {
          output: {
            // React lives in its own long-lived chunk: it caches across releases and keeps every chunk small.
            codeSplitting: {
              groups: [
                { name: "react", test: /[\\/]node_modules[\\/](?:\.pnpm[\\/])?(?:react|react-dom|scheduler)[@\\/]/ },
              ],
            },
          },
        },
      },
    },
  },
  plugins: [
    tailwindcss(),
    tanstackStart({
      spa: {
        enabled: true,
        prerender: { outputPath: "/index.html", crawlLinks: false },
      },
    }),
    viteReact(),
  ],
});
