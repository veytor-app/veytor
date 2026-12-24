import { useState } from "react";

import { Check, Copy } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";

export function CopyLinkButton({ url, label, testId }: { url: string; label: string; testId: string }) {
  const { t } = useTranslation();
  const [state, setState] = useState<"idle" | "copied" | "failed">("idle");

  async function copy() {
    try {
      await navigator.clipboard.writeText(url);
      setState("copied");
    } catch {
      setState("failed");
    }
  }

  return (
    <span className="flex flex-wrap items-center gap-2">
      <Button variant="outline" size="sm" onClick={() => void copy()} aria-label={label} data-testid={testId}>
        {state === "copied" ? (
          <Check size={16} strokeWidth={1.75} aria-hidden="true" />
        ) : (
          <Copy size={16} strokeWidth={1.75} aria-hidden="true" />
        )}
        {t("referrals.copy")}
      </Button>
      <span role="status" className="text-muted-foreground text-xs" data-testid={`${testId}-status`}>
        {state === "idle" ? "" : t(`referrals.${state}`)}
      </span>
    </span>
  );
}
