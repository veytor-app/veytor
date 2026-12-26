import { useState } from "react";

import { useInfiniteQuery } from "@tanstack/react-query";
import { useParams } from "@tanstack/react-router";

import { CircleAlert } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { isApiError } from "@/lib/api-client";
import {
  fetchOlderEvaluations,
  isSignedOutOfPortal,
  type PortalAiEvaluation,
  PortalSessionReplaced,
  portalEvaluationsQueryKey,
} from "@/lib/portal";

import { useLeavePortal } from "./use-leave-portal";

/**
 * The evaluations older than the ones the overview holds, read one page at a time and only when the
 * candidate asks. `cursor` is `ai_evaluations_next_cursor` of that overview: a new overview with
 * another cursor starts again, so no evaluation falls between the two lists.
 */
export function useOlderEvaluations(sessionReference: string, cursor: string | null) {
  const { organizationSlug } = useParams({ strict: false });
  const leavePortal = useLeavePortal(organizationSlug ?? "");
  const [loaded, setLoaded] = useState(0);
  const query = useInfiniteQuery({
    queryKey: portalEvaluationsQueryKey(sessionReference, cursor),
    queryFn: ({ pageParam, signal }) => fetchOlderEvaluations(sessionReference, pageParam, signal),
    initialPageParam: cursor ?? "",
    getNextPageParam: (page) => page.next_cursor,
    enabled: false,
    gcTime: 0,
    retry: false,
  });
  const items: PortalAiEvaluation[] = query.data?.pages.flatMap((page) => page.items) ?? [];

  /** Reads the next page. Answers with its evaluations, or `undefined` when it failed. */
  const load = async () => {
    setLoaded(0);
    const before = query.data?.pages.length ?? 0;
    const result = await query.fetchNextPage({ cancelRefetch: false });
    if (result.isError) {
      const { error } = result;
      if (isSignedOutOfPortal(error)) {
        leavePortal("session-ended");
      } else if (error instanceof PortalSessionReplaced || (isApiError(error) && error.status === 403)) {
        leavePortal("session-changed");
      }
      return undefined;
    }
    // A cancelled read (a sign-out) answers with the pages of before: nothing new to announce.
    const pages = result.data?.pages ?? [];
    const page = pages.length > before ? pages.at(-1) : undefined;
    if (page) setLoaded(page.items.length);
    return page?.items;
  };

  return {
    items,
    load,
    // A list that started again holds no page, so nothing is announced as loaded.
    loaded: query.data ? loaded : 0,
    hasMore: cursor !== null && (query.data === undefined || query.hasNextPage),
    isLoading: query.isFetching,
    isError: query.isError && !query.isFetching,
  };
}

/**
 * The button that reads older evaluations, with its failure and the announcement of what arrived.
 * The button keeps the focus while it loads (`aria-disabled`, not `disabled`). The announcement
 * stays in the page after the last page removes the button.
 */
export function OlderEvaluationsControl({
  older,
  onLoaded,
}: {
  older: ReturnType<typeof useOlderEvaluations>;
  /** Runs after a page arrived, when the page can move the focus. */
  onLoaded?: (items: PortalAiEvaluation[]) => void;
}) {
  const { t } = useTranslation();
  const load = async () => {
    if (older.isLoading) return;
    const items = await older.load();
    if (items) onLoaded?.(items);
  };

  return (
    <div className="flex flex-col items-start gap-2">
      <div role="alert">
        {older.isError ? (
          <p
            className="text-destructive flex items-start gap-2 text-sm font-medium"
            data-testid="privacy-evaluations-older-error"
          >
            <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
            {t("privacy.evaluations.older.failed")}
          </p>
        ) : null}
      </div>
      {older.hasMore ? (
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="aria-disabled:opacity-70"
          aria-disabled={older.isLoading}
          data-testid="privacy-evaluations-older"
          onClick={() => void load()}
        >
          {older.isLoading ? t("privacy.evaluations.older.loading") : t("privacy.evaluations.older.load")}
        </Button>
      ) : null}
      <p role="status" className="text-muted-foreground text-sm" data-testid="privacy-evaluations-older-status">
        {older.loaded > 0 ? t("privacy.evaluations.older.loaded", { count: older.loaded }) : ""}
      </p>
    </div>
  );
}
