import type { ReactNode } from "react";

import type { LucideIcon } from "lucide-react";

type EmptyStateProps = {
  icon: LucideIcon;
  title: string;
  description: ReactNode;
  /** Where to go next, below the description. */
  action?: ReactNode;
};

export function EmptyState({ icon: Icon, title, description, action }: EmptyStateProps) {
  return (
    <section
      data-testid="empty-state"
      className="bg-card flex flex-col items-center justify-center gap-3 rounded-xl border border-dashed px-6 py-16 text-center"
    >
      <div className="bg-muted text-foreground mb-1 flex size-12 items-center justify-center rounded-full">
        <Icon size={18} strokeWidth={1.75} aria-hidden="true" />
      </div>
      <h2 className="font-display text-card-foreground text-xl font-semibold">{title}</h2>
      <p className="text-muted-foreground max-w-md text-sm">{description}</p>
      {action}
    </section>
  );
}
