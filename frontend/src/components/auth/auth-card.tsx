import type { ReactNode } from "react";

import { CircleAlert, Info } from "lucide-react";

type AuthCardProps = {
  testId: string;
  title: string;
  description: string;
  children?: ReactNode;
  footer?: ReactNode;
};

/** The centered card around an auth form: heading, one-line description, form, and cross-links. */
export function AuthCard({ testId, title, description, children, footer }: AuthCardProps) {
  return (
    <section data-testid={testId} aria-labelledby={`${testId}-title`} className="w-full max-w-sm">
      <div className="bg-card text-card-foreground flex flex-col gap-6 rounded-md border p-6">
        <header className="flex flex-col gap-1.5">
          <h1 id={`${testId}-title`} className="font-display text-xl font-semibold tracking-tight">
            {title}
          </h1>
          <p className="text-muted-foreground text-sm">{description}</p>
        </header>
        {children}
      </div>
      {footer ? (
        <div className="text-muted-foreground mt-4 flex flex-wrap justify-center gap-x-1 text-center text-sm">
          {footer}
        </div>
      ) : null}
    </section>
  );
}

/**
 * A message inside an auth card: `info` for a confirmation, `error` for a failure. Place it inside
 * a live region that is always in the DOM (`role="status"` or `role="alert"`), so screen readers
 * announce it when it appears.
 */
export function AuthNotice({
  testId,
  tone = "info",
  children,
}: {
  testId: string;
  tone?: "info" | "error";
  children: ReactNode;
}) {
  const Icon = tone === "error" ? CircleAlert : Info;
  return (
    <div
      data-testid={testId}
      className={
        tone === "error"
          ? "bg-card text-destructive border-destructive/40 flex items-start gap-2 rounded-md border p-3 text-sm"
          : "bg-muted text-foreground flex items-start gap-2 rounded-md border p-3 text-sm"
      }
    >
      <Icon
        size={16}
        strokeWidth={1.75}
        aria-hidden="true"
        className={tone === "error" ? "mt-0.5 shrink-0" : "text-muted-foreground mt-0.5 shrink-0"}
      />
      <div className="flex min-w-0 flex-col gap-1">{children}</div>
    </div>
  );
}
