import type { ReactNode } from "react";

import { Link } from "@tanstack/react-router";

import { ArrowLeft } from "lucide-react";
import { useTranslation } from "react-i18next";

/** One titled section of a portal page, its heading one level under the page's. */
export function PortalSection({
  id,
  title,
  description,
  children,
}: {
  id: string;
  title: string;
  description?: string;
  children: ReactNode;
}) {
  return (
    <section aria-labelledby={`${id}-title`} data-testid={id} className="flex flex-col gap-3">
      <header className="flex flex-col gap-1">
        <h2 id={`${id}-title`} className="font-display text-lg font-semibold tracking-tight">
          {title}
        </h2>
        {description ? <p className="text-muted-foreground text-sm">{description}</p> : null}
      </header>
      {children}
    </section>
  );
}

/** A label and its value in a portal definition list. */
export function PortalDetail({ label, testId, children }: { label: string; testId: string; children: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-0.5">
      <dt className="text-muted-foreground text-xs">{label}</dt>
      <dd className="text-sm break-words" data-testid={testId}>
        {children}
      </dd>
    </div>
  );
}

/** A row of a portal record (a receipt, a request): the label beside its value on wide screens. */
export function PortalRow({ label, testId, children }: { label: string; testId: string; children: ReactNode }) {
  return (
    <div className="grid gap-1 border-b py-3 last:border-b-0 sm:grid-cols-[12rem_1fr] sm:gap-4">
      <dt className="text-muted-foreground text-sm">{label}</dt>
      <dd className="min-w-0 text-sm" data-testid={testId}>
        {children}
      </dd>
    </div>
  );
}

/** The link back to the portal home, at the top of every portal sub-page. */
export function PortalBackLink({
  organizationSlug,
  testId,
  onClick,
}: {
  organizationSlug: string;
  testId: string;
  onClick?: () => void;
}) {
  const { t } = useTranslation();
  return (
    <Link
      to="/privacy/$organizationSlug"
      params={{ organizationSlug }}
      data-testid={testId}
      onClick={onClick}
      className="text-foreground focus-visible:ring-ring/50 inline-flex w-fit items-center gap-1.5 rounded-sm text-sm font-medium underline-offset-4 outline-hidden hover:underline focus-visible:ring-[3px]"
    >
      <ArrowLeft size={16} strokeWidth={1.75} aria-hidden="true" />
      {t("privacy.receipt.back")}
    </Link>
  );
}

/** The heading block of a portal sub-page. */
export function PortalPageHeader({ id, title, description }: { id: string; title: string; description: string }) {
  return (
    <header className="flex flex-col gap-1.5">
      <h1 id={id} className="font-display text-2xl font-semibold tracking-tight">
        {title}
      </h1>
      <p className="text-muted-foreground text-sm">{description}</p>
    </header>
  );
}
