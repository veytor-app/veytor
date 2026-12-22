import { useRequestLabels } from "@/components/candidates/candidate-labels";
import { Badge } from "@/components/ui/badge";

/**
 * A privacy request's status in the portal, with the status ID in `data-status` for tests. A waiting, open
 * or scheduled request waits on the organization; the others are done.
 */
export function PortalRequestStatus({ status, testId }: { status: string; testId: string }) {
  const labels = useRequestLabels();
  const pending = status === "awaiting_identity_check" || status === "open" || status === "scheduled";
  return (
    <Badge
      variant={pending ? "secondary" : "outline"}
      className="font-normal"
      data-testid={testId}
      data-status={status}
    >
      {labels.status(status)}
    </Badge>
  );
}
