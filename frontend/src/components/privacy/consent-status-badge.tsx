import { useTranslation } from "react-i18next";

import { Badge } from "@/components/ui/badge";
import type { ConsentStatus } from "@/lib/portal";
import { cn } from "@/lib/utils";

/**
 * An active consent is a state of high signal (`BRAND_GUIDELINES.md` §3: "verified consent"): the only
 * place outside the sidebar that uses Signal Jade. Every other status stays neutral.
 */
const STATUS_CLASSES: Record<ConsentStatus, string> = {
  active: "bg-signal-subtle text-signal-foreground border-transparent",
  withdrawn: "border-border bg-card text-foreground",
  expired: "border-border bg-card text-foreground",
  none: "border-dashed border-input bg-transparent text-muted-foreground font-medium",
};

/**
 * A consent purpose's status as a badge, the same in the privacy portal and on the staff candidate
 * pages, with the status ID in `data-status` for tests.
 */
export function ConsentStatusBadge({
  status,
  testId,
  className,
}: {
  status: ConsentStatus;
  testId: string;
  className?: string;
}) {
  const { t } = useTranslation();
  return (
    <Badge
      variant="outline"
      className={cn(STATUS_CLASSES[status], className)}
      data-testid={testId}
      data-status={status}
    >
      {t(`privacy.consents.status.${status}`)}
    </Badge>
  );
}
