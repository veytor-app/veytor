import { useEffect } from "react";

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { pollActive } from "@/lib/background-reads";
import { SPAM_SUMMARY_INTERVAL_MS, spamSummaryKey, spamSummaryQuery } from "@/lib/spam/api";

/**
 * The board's note that applications of this job wait in suspected spam clusters (spec §8.7).
 * The board renders it only for a user with `applications.manage`, so nobody else asks for it.
 */
export function SpamBanner({ unit, job }: { unit: string; job: string }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const summary = useQuery(spamSummaryQuery(unit, job));
  useEffect(() => pollActive(client, spamSummaryKey(unit, job), SPAM_SUMMARY_INTERVAL_MS), [client, unit, job]);
  const data = summary.data;
  return (
    // Always in the DOM, so screen readers announce the banner when it appears.
    <div role="status">
      {data && data.open_clusters > 0 ? (
        <div
          data-testid="spam-banner"
          className="bg-ember-subtle text-ember-foreground mb-4 flex flex-wrap items-center justify-between gap-3 rounded-xl border px-4 py-3 text-sm"
        >
          <p className="min-w-0">
            <span className="font-semibold">
              {t("spam.banner.message", {
                count: data.applications_in_open_clusters,
                clusters: t("spam.banner.clusters", { count: data.open_clusters }),
              })}
            </span>
            {data.can_review ? null : <span data-testid="spam-banner-ask"> {t("spam.banner.ask")}</span>}
          </p>
          {data.can_review ? (
            <Button asChild variant="outline" size="xs">
              <Link to="/spam-review" search={{ job }} data-testid="spam-banner-review">
                {t("spam.banner.review")}
              </Link>
            </Button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
