import { CircleAlert, RotateCw } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { isApiError } from "@/lib/api-client";

import { ForbiddenContent } from "./forbidden-page";

/** A page section that is loading: a skeleton, announced to screen readers by `label`. */
export function QueryLoading({ testId, label }: { testId: string; label: string }) {
  return (
    <div role="status" data-testid={testId} className="flex flex-col gap-2">
      <span className="sr-only">{label}</span>
      <Skeleton className="h-14 w-full" />
      <Skeleton className="h-14 w-full" />
      <Skeleton className="h-14 w-full" />
    </div>
  );
}

/**
 * A page section whose data could not be loaded, with a retry. A `403` from the API (the user's
 * role changed since `Me` was read) shows the `403` page instead (spec §11 S5 AC 5).
 */
export function QueryError({
  error,
  testId,
  message,
  retryLabel,
  onRetry,
}: {
  error: unknown;
  testId: string;
  message: string;
  retryLabel: string;
  onRetry: () => void;
}) {
  if (isApiError(error) && error.status === 403) {
    return <ForbiddenContent />;
  }
  return <QueryErrorMessage testId={testId} message={message} retryLabel={retryLabel} onRetry={onRetry} />;
}

function QueryErrorMessage({
  testId,
  message,
  retryLabel,
  onRetry,
}: {
  testId: string;
  message: string;
  retryLabel: string;
  onRetry: () => void;
}) {
  return (
    <div
      role="alert"
      data-testid={testId}
      className="bg-card flex items-center gap-3 shadow-card rounded-xl border p-5"
    >
      <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="text-destructive shrink-0" />
      <p className="text-card-foreground flex-1 text-sm">{message}</p>
      <Button type="button" variant="outline" size="sm" onClick={onRetry} data-testid={`${testId}-retry`}>
        <RotateCw size={16} strokeWidth={1.75} aria-hidden="true" />
        {retryLabel}
      </Button>
    </div>
  );
}
