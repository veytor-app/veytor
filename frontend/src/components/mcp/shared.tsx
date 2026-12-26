import { type ReactNode, useId, useState } from "react";

import { Check, CircleAlert, Copy } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";

/** A titled block of the page, separated by a 1px border. */
export function Section({
  id,
  testId,
  title,
  description,
  actions,
  tabIndex,
  children,
}: {
  id?: string;
  /** `-1` lets the section take focus from a control that left it. */
  tabIndex?: -1;
  testId: string;
  title: string;
  description?: string;
  actions?: ReactNode;
  children: ReactNode;
}) {
  const headingId = useId();
  return (
    <section
      id={id}
      data-testid={testId}
      aria-labelledby={headingId}
      tabIndex={tabIndex}
      className="focus-visible:ring-ring flex flex-col gap-4 border-t pt-6 outline-none first-of-type:border-t-0 first-of-type:pt-0 focus-visible:ring-2"
    >
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="flex min-w-0 flex-col gap-1">
          <h2 id={headingId} className="font-display text-foreground text-base font-semibold">
            {title}
          </h2>
          {description ? <p className="text-muted-foreground max-w-2xl text-sm">{description}</p> : null}
        </div>
        {actions}
      </div>
      {children}
    </section>
  );
}

export function ErrorText({ testId, children }: { testId: string; children: ReactNode }) {
  return (
    <p role="alert" data-testid={testId} className="text-destructive flex items-start gap-2 text-sm font-medium">
      <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
      {children}
    </p>
  );
}

export function CopyButton({ value, testId }: { value: string; testId: string }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(value);
      setCopied(true);
    } catch {
      // The text stays selectable, so it can still be copied by hand.
    }
  };
  const Icon = copied ? Check : Copy;
  return (
    <Button type="button" variant="outline" size="sm" onClick={() => void copy()} data-testid={testId}>
      <Icon size={16} strokeWidth={1.75} aria-hidden="true" />
      {t(copied ? "settings.mcp.copy.copied" : "settings.mcp.copy.copy")}
    </Button>
  );
}
