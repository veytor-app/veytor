import { useMutation, useQueryClient } from "@tanstack/react-query";

import { Share2 } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { Button } from "@/components/ui/button";
import { isApiError } from "@/lib/api-client";
import { getReferralLink } from "@/lib/referrals";

import { CopyLinkButton } from "./copy-link-button";

/** "Get referral link" on an open job: the caller's own link, shown where they asked for it. */
export function JobReferral({ businessUnitId, jobId }: { businessUnitId: string; jobId: string }) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const link = useMutation({ mutationFn: () => getReferralLink(queryClient, businessUnitId, jobId) });

  return (
    <div className="mb-4 flex flex-col items-start gap-2" data-testid="job-referral">
      {link.data ? (
        <div className="bg-card flex max-w-full flex-wrap items-center gap-3 shadow-card rounded-xl border px-3 py-2">
          <span className="min-w-0 font-mono text-xs break-all" data-testid="job-referral-url" {...USER_CONTENT}>
            {link.data.url}
          </span>
          <CopyLinkButton url={link.data.url} label={t("referrals.copyLink")} testId="job-referral-copy" />
        </div>
      ) : (
        <Button
          variant="outline"
          size="sm"
          disabled={link.isPending}
          onClick={() => link.mutate()}
          data-testid="job-referral-get"
        >
          <Share2 size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("referrals.get")}
        </Button>
      )}
      {link.isError ? (
        <p role="alert" className="text-destructive text-sm" data-testid="job-referral-error">
          {isApiError(link.error) && link.error.status === 409 ? t("referrals.jobNotOpen") : t("referrals.getFailed")}
        </p>
      ) : null}
    </div>
  );
}
