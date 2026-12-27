import type { ReactNode } from "react";

import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { OverlapArt } from "@/components/brand/overlap-art";
import { LocaleSwitcher } from "@/components/shell/locale-switcher";
import type { PageMeta } from "@/components/shell/page-meta";
import { useDocumentTitle } from "@/components/shell/use-document-title";
import { ThemeToggle } from "@/components/theme/theme-toggle";
import { cn } from "@/lib/utils";

/**
 * The minimal layout of the `/auth/*` pages and of the privacy portal: wordmark, theme toggle,
 * locale switcher, no sidebar (AC-A1). In the portal (`portalOrganizationSlug`), the wordmark leads
 * to the portal's home rather than to the staff app.
 */
export function AuthLayout({
  page,
  portalOrganizationSlug,
  standalone = false,
  localeSwitcher = true,
  showcase = false,
  children,
}: {
  page: PageMeta;
  portalOrganizationSlug?: string;
  /** A page whose reader has no home in this app: the wordmark is not a link. */
  standalone?: boolean;
  /** Off when the page's language is set by its content. */
  localeSwitcher?: boolean;
  /** The brand panel beside the page on wide screens, for the staff sign-in pages. */
  showcase?: boolean;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  useDocumentTitle(page);
  const homeLink =
    portalOrganizationSlug === undefined
      ? ({ to: "/" } as const)
      : ({ to: "/privacy/$organizationSlug", params: { organizationSlug: portalOrganizationSlug } } as const);

  const wordmark = (
    <>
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
    </>
  );

  const content = (
    <div data-testid="auth-layout" className="bg-background text-foreground flex min-h-svh min-w-0 flex-1 flex-col">
      <header
        className={cn("flex h-16 shrink-0 items-center justify-between gap-3 px-4 sm:px-6", !showcase && "border-b")}
      >
        {standalone ? (
          <span role="img" aria-label={t("common.appName")}>
            {wordmark}
          </span>
        ) : (
          <Link
            {...homeLink}
            aria-label={portalOrganizationSlug === undefined ? t("shell.home") : t("privacy.home.wordmark")}
            data-testid="auth-home"
            className="focus-visible:ring-ring/50 rounded-md outline-hidden focus-visible:ring-[3px]"
          >
            {wordmark}
          </Link>
        )}
        <div className="flex items-center gap-1">
          {localeSwitcher && <LocaleSwitcher />}
          <ThemeToggle />
        </div>
      </header>
      <main className="flex flex-1 justify-center px-4 py-12 sm:items-center">{children}</main>
    </div>
  );
  if (!showcase) return content;
  return (
    <div className="flex min-h-svh">
      {content}
      <BrandPanel />
    </div>
  );
}

function BrandPanel() {
  const { t } = useTranslation();
  return (
    <aside
      data-testid="auth-brand-panel"
      className="bg-ink sticky top-0 hidden h-svh w-[46%] max-w-3xl shrink-0 overflow-hidden lg:block"
    >
      {/* Ink in both themes, so what is on it always uses the dark tokens. */}
      <div className="dark text-ink-foreground flex h-full flex-col justify-between gap-10 p-12 xl:p-16">
        <OverlapArt className="min-h-0 w-full max-w-md flex-1 self-center" />
        <div className="flex flex-col gap-4">
          <p className="font-display text-4xl font-bold tracking-tight text-balance xl:text-5xl">
            {t("common.tagline")}
          </p>
          <p className="text-ink-muted max-w-md text-base">{t("common.description")}</p>
        </div>
      </div>
    </aside>
  );
}
