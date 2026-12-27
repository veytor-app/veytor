import { Badge } from "@/components/ui/badge";
import type { JobStatus } from "@/lib/jobs/api";

import { useJobLabels } from "./job-labels";

/** Open jobs are cobalt, jobs that wait for someone ember; drafts are neutral; closed and filled ones recede. */
const VARIANTS: Record<JobStatus, { variant: "accent" | "ember" | "secondary" | "outline"; className?: string }> = {
  draft: { variant: "secondary" },
  pending_approval: { variant: "ember" },
  open: { variant: "accent" },
  closed: { variant: "outline", className: "text-muted-foreground" },
  filled: { variant: "outline", className: "text-muted-foreground" },
};

/** A job's status as a badge, with the status ID in `data-status` for tests. */
export function JobStatusBadge({ status, testId }: { status: JobStatus; testId: string }) {
  const labels = useJobLabels();
  const { variant, className } = VARIANTS[status];
  return (
    <Badge variant={variant} className={className} data-status={status} data-testid={testId}>
      {labels.status(status)}
    </Badge>
  );
}
