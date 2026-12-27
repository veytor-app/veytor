import type { ReactNode } from "react";

import { cn } from "@/lib/utils";

type PageHeaderProps = {
  /** A picture of what the page is about, such as a person's avatar. */
  media?: ReactNode;
  /** Usually a translated string; a name from the organization's data is passed as marked content. */
  title: ReactNode;
  /** One sentence under the heading that says what the page is for. */
  description?: string;
  /** A row of states under the heading, such as a status badge. */
  meta?: ReactNode;
  /** For a working surface that needs the height, such as the board. */
  compact?: boolean;
  /** The page's main actions, aligned with the heading. */
  actions?: ReactNode;
};

export function PageHeader({ media, title, description, meta, compact = false, actions }: PageHeaderProps) {
  return (
    <header className={cn("flex flex-wrap items-start justify-between gap-4", compact ? "mb-5" : "mb-10")}>
      {/* The actions move under the heading when they would leave it less than a readable line. */}
      <div className="flex min-w-0 flex-1 basis-80 items-center gap-5">
        {media}
        <div className="flex min-w-0 flex-col gap-2.5">
          <h1
            className={cn(
              "font-display text-foreground font-bold tracking-tight",
              compact ? "text-3xl" : "text-4xl sm:text-[2.75rem] sm:leading-[1.05]",
            )}
          >
            {title}
          </h1>
          {description ? <p className="text-muted-foreground max-w-2xl text-lg">{description}</p> : null}
          {meta ? <div className="flex flex-wrap items-center gap-3">{meta}</div> : null}
        </div>
      </div>
      {actions ? <div className="flex max-w-full shrink-0 flex-wrap items-center gap-2">{actions}</div> : null}
    </header>
  );
}
