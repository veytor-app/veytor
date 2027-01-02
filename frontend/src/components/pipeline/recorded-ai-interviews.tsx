import { useRef, useState } from "react";

import { useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { AiInterviewControls } from "@/components/interviews/ai-interview-controls";
import { QueryError } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { candidateQueryOptions } from "@/lib/candidates";
import type { Stage } from "@/lib/pipeline/api";
import {
  aiInterviewAttempts,
  cancelAiInterview,
  type Interview,
  interviewError,
  interviewQuery,
  inviteAiInterview,
  refreshAiInterviews,
  resendAiInterview,
} from "@/lib/recorded-interviews";
import { bindToIdentity } from "@/lib/session";
import { editionQueryOptions } from "@/lib/sso";

type Options = {
  unit: string;
  applicationId: string;
  candidateId: string;
  stageId: string;
  stages: Stage[] | undefined;
  /** The recorded interviews the list returned, once it was read. */
  items: { id: string; kind: Interview["kind"] }[] | undefined;
  identity: string;
  manage: boolean;
  read: boolean;
  readCandidate: boolean;
};

// A live reload resets the queries: the controls keep what they showed, so a write under way,
// its notice and the form stay.
function useLast<T>(value: T | undefined) {
  const last = useRef(value);
  if (value !== undefined) last.current = value;
  return last.current;
}

/**
 * The AI interviews of an application, in the Enterprise Edition. `shown` holds the ids that the
 * controls list, so the recorded list does not repeat them.
 */
export function useAiInterviews(options: Options) {
  const { unit, applicationId, candidateId, stages, items, manage, read, readCandidate } = options;
  const { t } = useTranslation();
  const client = useQueryClient();
  const staff = manage || read;
  const edition = useQuery({ ...editionQueryOptions(), enabled: staff });
  const enterprise = edition.data === "enterprise";
  const ids =
    enterprise && read ? (items?.filter((item) => item.kind === "ai_autonomous_voice").map(({ id }) => id) ?? []) : [];
  const details = useQueries({ queries: ids.map((id) => interviewQuery(unit, id)) });
  const failed = details.find((query) => query.isError);
  const complete = enterprise && items !== undefined && details.every((query) => query.data);
  const loaded = useLast(complete ? details.flatMap((query) => query.data ?? []) : undefined);
  // Without `interviews.read` the reads are refused: only this session's own writes are shown.
  const [written, setWritten] = useState<Interview[]>([]);
  const interviews = read ? loaded : written;
  const candidateQuery = useQuery({
    ...candidateQueryOptions(unit, candidateId),
    enabled: enterprise && readCandidate,
  });
  const candidate = useLast(candidateQuery.data);
  const stageId = useLast(options.stageId || undefined);

  const keep = async (write: Promise<Interview>) => {
    const sameIdentity = bindToIdentity();
    const row = await write;
    sameIdentity(() => setWritten((rows) => [row, ...rows.filter((other) => other.id !== row.id)]));
    return row;
  };

  const ready = enterprise && staff && candidate && stages && interviews;
  const controls = ready ? (
    <AiInterviewControls
      edition="enterprise"
      canManage={manage}
      canRead={read}
      identity={options.identity}
      application={{ business_unit_id: unit, application_id: applicationId }}
      candidateId={candidateId}
      email={candidate.email ?? null}
      anonymized={candidate.anonymized_at != null}
      stages={stages}
      currentStageId={stageId ?? ""}
      interviews={interviews}
      send={(path, body, signal) => keep(inviteAiInterview(path.business_unit_id, path.application_id, body, signal))}
      resend={(path, signal) => keep(resendAiInterview(path.business_unit_id, path.interview_id, signal))}
      cancel={(path, signal) => keep(cancelAiInterview(path.business_unit_id, path.interview_id, signal))}
      attempts={(path, signal) => aiInterviewAttempts(path.business_unit_id, path.interview_id, signal)}
      refresh={async (path) => {
        if (read) await refreshAiInterviews(client, path.business_unit_id, path.application_id);
      }}
      link={
        read
          ? (row) => (
              <Button asChild variant="link" size="xs">
                <Link
                  data-testid={`interview-open-${row.id}`}
                  to="/recorded-interviews/$interviewId"
                  params={{ interviewId: row.id }}
                >
                  {t("interviews.ai.open")}
                </Link>
              </Button>
            )
          : undefined
      }
    />
  ) : null;
  const error = failed?.error ?? (enterprise && !candidate ? candidateQuery.error : null);
  return {
    enterprise,
    shown: new Set(ready ? interviews.map(({ id }) => id) : []),
    section: (
      <>
        {error && (
          <QueryError
            testId="ai-load-error"
            error={error}
            message={interviewError(t, error)}
            retryLabel={t("pipeline.retry")}
            onRetry={() => {
              for (const query of details) if (query.isError) void query.refetch();
              if (candidateQuery.isError) void candidateQuery.refetch();
            }}
          />
        )}
        {controls}
      </>
    ),
  };
}
