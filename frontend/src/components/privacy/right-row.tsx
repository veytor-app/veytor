import type { ReactNode } from "react";

export function RightRow({
  testId,
  title,
  description,
  action,
  children,
}: {
  testId: string;
  title: string;
  description: string;
  action: ReactNode;
  children?: ReactNode;
}) {
  return (
    <li data-testid={testId} className="flex flex-col gap-3 border-b p-5 last:border-b-0">
      <div className="flex flex-col items-start justify-between gap-4 sm:flex-row">
        <div className="flex min-w-0 flex-1 flex-col gap-1">
          <h3 className="font-display text-base font-semibold tracking-tight">{title}</h3>
          <p className="text-muted-foreground text-sm">{description}</p>
        </div>
        {action}
      </div>
      {children}
    </li>
  );
}
