import { useQuery } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { useMe } from "@/lib/access";
import { myInterviewsQuery } from "@/lib/scheduling/api";

import { CalendarSyncState, InterviewStatus, InterviewTime, VideoLink } from "./interview-details";

/** The signed-in user's own upcoming interviews, across units (spec S5 item 5). */
export function MyInterviews() {
  const user = useMe()?.user?.id;
  return user ? <Upcoming user={user} /> : null;
}

function Upcoming({ user }: { user: string }) {
  const { t } = useTranslation();
  const interviews = useQuery(myInterviewsQuery(user));
  return (
    <section className="mb-8" aria-labelledby="my-interviews-heading" data-testid="my-interviews">
      <h2 id="my-interviews-heading" className="font-display mb-2 text-xl font-bold">
        {t("interviews.scheduling.mine.title")}
      </h2>
      {interviews.isPending ? (
        <QueryLoading testId="my-interviews-loading" label={t("interviews.scheduling.loading")} />
      ) : null}
      {interviews.isError ? (
        <QueryError
          error={interviews.error}
          testId="my-interviews-error"
          message={t("interviews.scheduling.errors.load")}
          retryLabel={t("interviews.scheduling.retry")}
          onRetry={() => void interviews.refetch()}
        />
      ) : null}
      {interviews.data?.items.length === 0 ? (
        <p className="text-muted-foreground text-sm" data-testid="my-interviews-empty">
          {t("interviews.scheduling.mine.empty")}
        </p>
      ) : null}
      {interviews.data && interviews.data.items.length > 0 ? (
        <ul className="bg-card shadow-card divide-y rounded-xl border">
          {interviews.data.items.map((interview) => (
            <li key={interview.id} className="space-y-2 p-4 text-sm" data-testid={`my-interview-${interview.id}`}>
              <div className="flex flex-wrap items-center justify-between gap-2">
                <InterviewTime interview={interview} />
                <InterviewStatus interview={interview} />
              </div>
              <p className="flex items-center gap-3 font-medium">
                <PersonAvatar id={interview.candidate.id} name={interview.candidate.full_name} />
                <bdi {...USER_CONTENT} className="min-w-0 break-words">
                  {interview.candidate.full_name ?? t("pipeline.maskedCandidate")}
                </bdi>
              </p>
              <p className="text-muted-foreground flex flex-wrap gap-x-3 break-words">
                <span>
                  {interview.title ? (
                    <bdi {...USER_CONTENT}>{interview.title}</bdi>
                  ) : (
                    t("interviews.scheduling.untitled")
                  )}
                </span>
                <bdi {...USER_CONTENT}>{interview.job.title}</bdi>
              </p>
              <VideoLink interview={interview} />
              <CalendarSyncState interview={interview} />
            </li>
          ))}
        </ul>
      ) : null}
    </section>
  );
}
