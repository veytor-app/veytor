import type { ReactNode } from "react";

import { CircleAlert } from "lucide-react";

/** Why a form's write was refused or failed. */
export function FormAlert({ testId, children }: { testId: string; children: ReactNode }) {
  return (
    <p role="alert" data-testid={testId} className="text-destructive flex items-start gap-2 text-sm font-medium">
      <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
      {children}
    </p>
  );
}
