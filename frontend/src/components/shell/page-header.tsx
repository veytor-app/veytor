import type { ReactNode } from "react";

type PageHeaderProps = {
  /** A picture of what the page is about, such as a person's avatar. */
  media?: ReactNode;
  /** Usually a translated string; a name from the organization's data is passed as marked content. */
  title: ReactNode;
  /** One sentence under the heading that says what the page is for. */
  description?: string;
  /** The page's main actions, aligned with the heading. */
  actions?: ReactNode;
};

export function PageHeader({ media, title, description, actions }: PageHeaderProps) {
  return (
    <header className="mb-10 flex flex-wrap items-start justify-between gap-4 sm:flex-nowrap">
      <div className="flex min-w-0 items-center gap-5">
        {media}
        <div className="flex min-w-0 flex-col gap-2.5">
          <h1 className="font-display text-foreground text-4xl font-bold tracking-tight sm:text-[2.75rem] sm:leading-[1.05]">
            {title}
          </h1>
          {description ? <p className="text-muted-foreground max-w-2xl text-lg">{description}</p> : null}
        </div>
      </div>
      {actions ? <div className="flex max-w-full shrink-0 flex-wrap items-center gap-2">{actions}</div> : null}
    </header>
  );
}
