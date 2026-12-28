import { type RefObject, useEffect, useLayoutEffect, useRef, useState } from "react";

import { useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { useFormatDateTime } from "@/components/privacy/portal-format";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { refreshActive } from "@/lib/background-reads";
import type { Stage } from "@/lib/pipeline/api";
import {
  awaitsRun,
  isRefusedViewer,
  PENDING_RUN_MS,
  rediscoveryKey,
  rediscoveryQuery,
  type Suggestion,
} from "@/lib/pipeline/rediscovery";
import { contactLine } from "@/lib/talent-pool";

import { RediscoveredBadge } from "./rediscovered-badge";
import { RediscoverySheet } from "./rediscovery-sheet";

const TOP_SKILLS = 3;

type Props = {
  unit: string;
  job: string;
  stages: Stage[];
  /** How many applications the board counts: when it changes, a suggestion may no longer be one. */
  applications: number;
  canManage: boolean;
  /** Reads the board again after an add. */
  added: () => void;
  showApplication: (id: string) => void;
};

/** The leading column of a job's board: the people the talent pool suggests (spec §9 S5). */
export function RediscoveryColumn({ unit, job, stages, applications, canManage, added, showApplication }: Props) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  const client = useQueryClient();
  const query = useQuery(rediscoveryQuery(unit, job));
  const [open, setOpen] = useState<Suggestion>();
  const heading = useRef<HTMLHeadingElement>(null);
  const trigger = useRef<HTMLElement | null>(null);
  const run = query.data?.run;
  const items = query.data?.items ?? [];
  const pending = awaitsRun(run?.status, query.error);

  useEffect(() => {
    if (!pending) return;
    const timer = setInterval(() => {
      const key = rediscoveryKey(unit, job);
      if (!client.isFetching({ queryKey: key })) void refreshActive(client, key).catch(() => undefined);
    }, PENDING_RUN_MS);
    return () => clearInterval(timer);
  }, [client, unit, job, pending]);

  const counted = useRef(applications);
  useEffect(() => {
    if (counted.current === applications) return;
    counted.current = applications;
    void refreshActive(client, rediscoveryKey(unit, job)).catch(() => undefined);
  }, [client, unit, job, applications]);

  // A viewer the API refuses has a board without this column, never an error in its place.
  if (isRefusedViewer(query.error)) return null;

  return (
    <section
      aria-label={t("pipeline.rediscovery.title")}
      data-testid="rediscovery-column"
      className="bg-muted/70 flex w-80 max-w-[84vw] shrink-0 flex-col rounded-2xl border border-dashed"
    >
      <div className="flex items-center gap-2.5 px-5 pt-5 pb-3">
        <h2
          ref={heading}
          tabIndex={-1}
          title={t("pipeline.rediscovery.title")}
          className="font-display focus-visible:outline-ring min-w-0 flex-1 truncate text-lg font-bold tracking-tight focus-visible:outline-2"
        >
          {t("pipeline.rediscovery.title")}
        </h2>
        {query.data && (
          <span
            data-testid="rediscovery-count"
            className="bg-card text-foreground rounded-full px-2.5 py-1 text-xs font-bold tabular-nums"
          >
            {items.length}
          </span>
        )}
      </div>
      <div className="h-[clamp(20.5rem,calc(100dvh-24rem),54rem)] overflow-y-auto overscroll-y-contain px-2.5 pb-2.5">
        {query.isPending ? (
          <QueryLoading testId="rediscovery-loading" label={t("pipeline.loading")} />
        ) : !query.data ? (
          <QueryError
            error={query.error}
            testId="rediscovery-error"
            message={t("pipeline.rediscovery.loadFailed")}
            retryLabel={t("pipeline.retry")}
            onRetry={() => void query.refetch()}
          />
        ) : (
          <>
            <div role="status" className="text-muted-foreground px-2.5 pb-1 text-xs" data-testid="rediscovery-run">
              {pending && <p>{t("pipeline.rediscovery.pending")}</p>}
              {run?.status === "succeeded" && run.completed_at && (
                <p>{t("pipeline.rediscovery.completed", { time: formatDate(run.completed_at) })}</p>
              )}
              {run?.status === "failed" && <p>{t("pipeline.rediscovery.failed")}</p>}
              {run?.status === "skipped" && <p>{t("pipeline.rediscovery.skipped")}</p>}
              {run?.semantic === "unavailable" && (
                <p data-testid="rediscovery-semantic-unavailable">{t("pipeline.rediscovery.semanticUnavailable")}</p>
              )}
            </div>
            {items.length === 0 && !pending && (
              <p className="text-muted-foreground px-2.5 py-4 text-sm" data-testid="rediscovery-empty">
                {run
                  ? t("pipeline.rediscovery.empty", { time: formatDate(run.created_at) })
                  : t("pipeline.rediscovery.neverOpened")}
              </p>
            )}
            <ul>
              {items.map((suggestion) => (
                <li key={suggestion.id} className="py-1.5">
                  <SuggestionCard
                    suggestion={suggestion}
                    heading={heading}
                    onOpen={(button) => {
                      trigger.current = button;
                      setOpen(suggestion);
                    }}
                  />
                </li>
              ))}
            </ul>
          </>
        )}
      </div>
      <RediscoverySheet
        unit={unit}
        job={job}
        stages={stages}
        suggestion={open}
        canManage={canManage}
        close={() => setOpen(undefined)}
        added={added}
        decided={() => {
          // The card is about to leave: focus goes to the heading, not to a button that disappears.
          trigger.current = null;
        }}
        showApplication={showApplication}
        restoreFocus={() => {
          const target = trigger.current;
          if (target?.isConnected) target.focus();
          else heading.current?.focus();
        }}
      />
    </section>
  );
}

function SuggestionCard({
  suggestion,
  onOpen,
  heading,
}: {
  suggestion: Suggestion;
  /** Takes the focus of a card that leaves the list while it holds it. */
  heading: RefObject<HTMLHeadingElement | null>;
  onOpen: (button: HTMLButtonElement) => void;
}) {
  const { t } = useTranslation();
  const card = useRef<HTMLElement>(null);
  // A layout cleanup runs while the card is still in the document, so its focus is not yet on the body.
  useLayoutEffect(() => {
    const element = card.current;
    return () => {
      if (element?.contains(document.activeElement)) heading.current?.focus();
    };
  }, [heading]);
  const { candidate, justification, rank, id } = suggestion;
  const name = candidate.anonymized ? t("pipeline.anonymizedCandidate") : candidate.full_name;
  const line = contactLine(candidate);
  const skills = justification.matched_skills?.slice(0, TOP_SKILLS) ?? [];
  return (
    <article
      ref={card}
      className="bg-card shadow-card flex flex-col gap-2 rounded-xl border px-4 py-3"
      data-testid={`rediscovery-card-${id}`}
    >
      <div className="flex min-w-0 items-center gap-3">
        <PersonAvatar id={candidate.id} name={candidate.full_name} />
        <button
          type="button"
          className="min-w-0 flex-1 truncate text-start text-base font-semibold hover:underline"
          data-testid={`rediscovery-open-${id}`}
          title={name}
          onClick={(event) => onOpen(event.currentTarget)}
        >
          <bdi {...USER_CONTENT}>{name}</bdi>
        </button>
        <span className="text-muted-foreground text-sm tabular-nums" data-testid={`rediscovery-rank-${id}`}>
          #{rank}
        </span>
      </div>
      {line.kind === "value" ? (
        <p
          className="text-muted-foreground truncate text-sm"
          data-testid={`rediscovery-contact-${id}`}
          {...USER_CONTENT}
        >
          {line.value}
        </p>
      ) : line.kind === "none" && !candidate.anonymized ? (
        <p className="text-muted-foreground text-sm italic" data-testid={`rediscovery-contact-${id}`}>
          {t("talentPool.noEmail")}
        </p>
      ) : null}
      {skills.length > 0 && (
        <p className="truncate text-sm" data-testid={`rediscovery-skills-${id}`} {...USER_CONTENT}>
          {skills.map((skill) => skill.skill).join(", ")}
        </p>
      )}
      <div>
        <RediscoveredBadge testId={`rediscovery-badge-${id}`} />
      </div>
    </article>
  );
}
