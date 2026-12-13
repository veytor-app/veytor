import type { ReactNode } from "react";

import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { LocaleSwitcher } from "@/components/shell/locale-switcher";
import type { PageMeta } from "@/components/shell/page-meta";
import { useDocumentTitle } from "@/components/shell/use-document-title";
import { ThemeToggle } from "@/components/theme/theme-toggle";

/**
 * The minimal layout of the `/auth/*` pages and of the privacy portal: wordmark, theme toggle,
 * locale switcher, no sidebar (AC-A1). In the portal (`portalOrganizationSlug`), the wordmark leads
 * to the portal's home rather than to the staff app.
 */
export function AuthLayout({
  page,
  portalOrganizationSlug,
  children,
}: {
  page: PageMeta;
  portalOrganizationSlug?: string;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  useDocumentTitle(page);
  const homeLink =
    portalOrganizationSlug === undefined
      ? ({ to: "/" } as const)
      : ({ to: "/privacy/$organizationSlug", params: { organizationSlug: portalOrganizationSlug } } as const);

  return (
    <div data-testid="auth-layout" className="bg-background text-foreground flex min-h-svh flex-col">
      <header className="flex h-13 shrink-0 items-center justify-between gap-3 border-b px-4">
        <Link
          {...homeLink}
          aria-label={portalOrganizationSlug === undefined ? t("shell.home") : t("privacy.home.wordmark")}
          data-testid="auth-home"
          className="focus-visible:ring-ring/50 rounded-md outline-hidden focus-visible:ring-[3px]"
        >
          {/* The wordmark as shipped in assets/brand/, one file per theme. */}
          <img
            src="/veytor-wordmark-dark.svg"
            alt=""
            width={130}
            height={32}
            className="h-8 w-auto dark:hidden"
            data-testid="auth-wordmark-light-theme"
          />
          <img
            src="/veytor-wordmark-light.svg"
            alt=""
            width={130}
            height={32}
            className="hidden h-8 w-auto dark:block"
            data-testid="auth-wordmark-dark-theme"
          />
        </Link>
        <div className="flex items-center gap-1">
          <LocaleSwitcher />
          <ThemeToggle />
        </div>
      </header>
      <main className="flex flex-1 justify-center px-4 py-12 sm:items-center">{children}</main>
    </div>
  );
}
