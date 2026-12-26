import type { ReactNode } from "react";

type PageHeaderProps = {
  /** Usually a translated string; a name from the organization's data is passed as marked content. */
  title: ReactNode;
  /** One sentence under the heading that says what the page is for. */
  description?: string;
  /** The page's main actions, aligned with the heading. */
  actions?: ReactNode;
};

export function PageHeader({ title, description, actions }: PageHeaderProps) {
  return (
    <header className="mb-6 flex flex-wrap items-start justify-between gap-4 sm:flex-nowrap">
      <div className="flex min-w-0 flex-col gap-1">
        <h1 className="font-display text-foreground text-2xl font-semibold tracking-tight">{title}</h1>
        {description ? <p className="text-muted-foreground max-w-2xl text-sm">{description}</p> : null}
      </div>
      {actions ? <div className="flex max-w-full shrink-0 flex-wrap items-center gap-2">{actions}</div> : null}
    </header>
  );
}
