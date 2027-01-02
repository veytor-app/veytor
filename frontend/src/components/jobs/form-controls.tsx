import type { ReactNode } from "react";

import { useTranslation } from "react-i18next";

import { isTranslationKey } from "@/lib/i18n";
import { FALLBACK_FIELD_ERROR_KEY } from "@/lib/server-errors";

/**
 * The translated text of a field error. The message is a translation key: from the form's own
 * checks, or `errors.fields.<code>` from a server error. A key the bundles do not know shows the
 * generic message, never a raw key (spec §9 S5 AC 3).
 */
export function useErrorText(): (message: string | undefined) => string | undefined {
  const { t, i18n } = useTranslation();
  return (message) => {
    if (message === undefined) {
      return undefined;
    }
    return isTranslationKey(i18n, message) ? t(message) : t(FALLBACK_FIELD_ERROR_KEY);
  };
}

/** One section of the editor or of the read-only view: a heading, a hint, and its fields. */
export function EditorSection({
  testId,
  title,
  description,
  actions,
  children,
}: {
  testId: string;
  title: string;
  description?: string | undefined;
  actions?: ReactNode;
  children?: ReactNode;
}) {
  const headingId = `${testId}-heading`;
  return (
    <section aria-labelledby={headingId} data-testid={testId} className="bg-card shadow-card rounded-xl border">
      <header className="flex flex-wrap items-start justify-between gap-3 border-b px-5 py-4">
        <div className="flex min-w-0 flex-col gap-1">
          <h2 id={headingId} className="font-display text-card-foreground text-xl font-bold tracking-tight">
            {title}
          </h2>
          {description ? <p className="text-muted-foreground text-xs">{description}</p> : null}
        </div>
        {actions ? <div className="flex shrink-0 items-center gap-2">{actions}</div> : null}
      </header>
      {children ? <div className="flex flex-col gap-4 px-5 py-4">{children}</div> : null}
    </section>
  );
}

/** A list's own error, such as the weights' sum, under the list. */
export function ListError({ testId, error }: { testId: string; error: string | undefined }) {
  return error ? (
    <p role="alert" data-testid={testId} className="text-destructive text-xs font-medium">
      {error}
    </p>
  ) : null;
}

/** The text a list shows while it has no item. */
export function EmptyList({ testId, children }: { testId: string; children: ReactNode }) {
  return (
    <p data-testid={testId} className="text-muted-foreground text-sm">
      {children}
    </p>
  );
}
