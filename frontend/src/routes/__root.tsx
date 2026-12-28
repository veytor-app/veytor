import type { ReactNode } from "react";

import { QueryClientProvider } from "@tanstack/react-query";
import { createRootRouteWithContext, HeadContent, Scripts, useRouter } from "@tanstack/react-router";

import { I18nextProvider } from "react-i18next";

import { NotFoundPage } from "@/components/shell/not-found-page";
import { ThemeProvider } from "@/components/theme/theme-provider";
import { headEntries } from "@/lib/careers/page-head";
import { pageHead } from "@/lib/careers/server-page";
import { useServerPageLeave } from "@/lib/careers/use-careers-page";
import { i18n } from "@/lib/i18n";
import { DEFAULT_LOCALE, PREFERENCES_BOOT_SCRIPT } from "@/lib/preferences";
import type { RouterContext } from "@/router";
import appCss from "@/styles/app.css?url";

export const Route = createRootRouteWithContext<RouterContext>()({
  head: () => {
    // The document is hydrated before the careers route has a match: with the server's values here
    // too, React takes over the server's elements instead of adding the app's own beside them.
    const served = headEntries(typeof window === "undefined" ? undefined : pageHead(window.location.pathname));
    return {
      meta: [
        { charSet: "utf-8" },
        { name: "viewport", content: "width=device-width, initial-scale=1" },
        { title: i18n.t("common.appName") },
        { name: "description", content: i18n.t("common.description") },
        { property: "og:type", content: "website" },
        { property: "og:site_name", content: i18n.t("common.appName") },
        { property: "og:title", content: i18n.t("common.appName") },
        { property: "og:description", content: i18n.t("common.description") },
        { property: "og:image", content: "/og-image-1200x630.png" },
        { property: "og:image:width", content: "1200" },
        { property: "og:image:height", content: "630" },
        { name: "twitter:card", content: "summary_large_image" },
        { name: "twitter:image", content: "/og-image-1200x630.png" },
        ...(served.meta ?? []),
      ],
      links: [
        { rel: "stylesheet", href: appCss },
        { rel: "icon", href: "/favicon.svg", type: "image/svg+xml" },
        { rel: "icon", href: "/favicon-32.png", sizes: "32x32", type: "image/png" },
        { rel: "apple-touch-icon", href: "/apple-touch-icon-180.png", sizes: "180x180" },
        ...(served.links ?? []),
      ],
      // Runs before the first paint: applies the stored theme and locale (theming rule 3, i18n rule 3).
      scripts: [{ children: PREFERENCES_BOOT_SCRIPT }],
    };
  },
  shellComponent: RootDocument,
  notFoundComponent: NotFoundPage,
});

function RootDocument({ children }: { children: ReactNode }) {
  // The router owns the app's one query client, so route guards and components share its cache.
  const { queryClient } = useRouter().options.context;
  useServerPageLeave();

  return (
    <html lang={DEFAULT_LOCALE} suppressHydrationWarning>
      <head>
        <HeadContent />
      </head>
      <body>
        <QueryClientProvider client={queryClient}>
          <I18nextProvider i18n={i18n}>
            <ThemeProvider>{children}</ThemeProvider>
          </I18nextProvider>
        </QueryClientProvider>
        <Scripts />
      </body>
    </html>
  );
}
