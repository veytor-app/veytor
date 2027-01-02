import { useEffect, useRef, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { createFileRoute } from "@tanstack/react-router";

import { ChevronDown, ChevronUp, FileText } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { InterviewSynthesis } from "@/components/pipeline/interview-synthesis";
import { useFormatDateTime } from "@/components/privacy/portal-format";
import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { isApiError } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";
import { candidateQueryOptions } from "@/lib/candidates";
import { scorecardsQuery } from "@/lib/pipeline/scorecards";
import {
  currentRead,
  deniesTranscript,
  type Interview,
  interviewError,
  interviewKey,
  interviewQuery,
  isPanelInterviewer,
  listKey,
  recordingUrl,
  type SpeakerRole,
  saveSpeakers,
  synthesisAccess,
  synthesisKey,
  synthesisQuery,
  transcriptQuery,
} from "@/lib/recorded-interviews";
import { bindToIdentity } from "@/lib/session";

export const Route = createFileRoute("/_app/recorded-interviews/$interviewId")({
  staticData: { page: { titleKey: "interviews.recorded.page", groupKey: "nav.groups.workspace" } },
  component: InterviewPage,
});

function InterviewPage() {
  const { interviewId } = Route.useParams();
  const { unit } = useActiveBusinessUnit();
  const { t } = useTranslation();
  if (!unit)
    return (
      <EmptyState
        icon={FileText}
        title={t("interviews.recorded.page")}
        description={t("interviews.recorded.errors.unavailable")}
      />
    );
  return <Detail key={`${unit.id}:${interviewId}`} unit={unit.id} id={interviewId} />;
}

function Detail({ unit, id }: { unit: string; id: string }) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  const me = useMe();
  const query = useQuery(interviewQuery(unit, id));
  const [editing, setEditing] = useState(false);
  const interview = currentRead(query);
  const manage = hasUnitPermission(me, unit, "interviews.manage");
  const panel = useQuery({
    ...scorecardsQuery(unit, interview?.application_id ?? ""),
    // Enabled after the interview loads, past the mount: only stale data is read again then.
    staleTime: 0,
    enabled: !!interview && !!me?.user && (interview.has_transcript || interview.interviewer?.id === me.user.id),
    refetchOnMount: "always",
  });
  if (query.isError)
    return (
      <QueryError
        testId="interview-error"
        error={query.error}
        message={interviewError(t, query.error)}
        retryLabel={t("pipeline.retry")}
        onRetry={() => void query.refetch()}
      />
    );
  if (!interview) return <QueryLoading testId="interview-loading" label={t("pipeline.loading")} />;
  const scorecards = currentRead(panel);
  const access = synthesisAccess(interview, me?.user?.id, scorecards);
  const awaiting = interview.status === "awaiting_speakers";
  const canManage = manage || isPanelInterviewer(interview, me?.user?.id, scorecards);
  const canEdit = (awaiting || interview.status === "ready") && canManage;
  return (
    <div data-testid="interview-page">
      <PageHeader
        compact
        title={t(`interviews.recorded.kind.${interview.kind}`)}
        meta={
          <>
            <Badge variant={awaiting ? "ember" : "secondary"}>
              {t(`interviews.recorded.status.${interview.status}`)}
            </Badge>
            {interview.interviewer && (
              <bdi {...USER_CONTENT} className="break-words">
                {interview.interviewer.name}
              </bdi>
            )}
            <time dateTime={interview.created_at} className="tabular-nums">
              {formatDate(interview.created_at)}
            </time>
          </>
        }
        actions={
          canEdit &&
          !awaiting && (
            <Button variant="outline" data-testid="interview-edit-roles" onClick={() => setEditing(!editing)}>
              {t(editing ? "interviews.recorded.cancel" : "interviews.recorded.roles")}
            </Button>
          )
        }
      />
      {canEdit && (awaiting || editing) ? (
        <Roles interview={interview} unit={unit} done={() => setEditing(false)} />
      ) : interview.has_transcript ? (
        panel.isEnabled && !scorecards && !panel.isError ? (
          <QueryLoading testId="synthesis-loading" label={t("pipeline.loading")} />
        ) : (
          <Transcript
            key={access.key}
            locked={access.locked}
            unit={unit}
            interview={interview}
            canRequest={canManage && !awaiting}
            panel={scorecards}
          />
        )
      ) : (
        <EmptyState
          icon={FileText}
          title={t("interviews.recorded.noTranscript")}
          description={t(noTranscriptReason(interview))}
        />
      )}
    </div>
  );
}

function noTranscriptReason({ kind, status }: Interview) {
  if (status === "awaiting_speakers") return "interviews.recorded.waiting";
  if (kind !== "ai_autonomous_voice" || status === "ready") return "interviews.recorded.errors.unavailable";
  if (status === "invited") return "interviews.recorded.aiInvited";
  return status === "in_progress" ? "interviews.recorded.aiInProgress" : "interviews.recorded.aiEnded";
}

const choices: SpeakerRole[] = ["candidate", "interviewer", "other"];

function Roles({ unit, interview, done }: { unit: string; interview: Interview; done: () => void }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [roles, setRoles] = useState(interview.speaker_labels);
  const save = useMutation({
    networkMode: "always",
    mutationFn: async () => {
      const sameIdentity = bindToIdentity();
      const result = await saveSpeakers(
        unit,
        interview.id,
        roles.flatMap(({ label, role }) => (role ? [{ label, role }] : [])),
      );
      sameIdentity(() => {
        client.setQueryData(interviewKey(unit, interview.id), result);
        void client.invalidateQueries({ queryKey: listKey(unit, interview.application_id) });
        void client.invalidateQueries({ queryKey: [...interviewKey(unit, interview.id), "transcript"] });
        client.removeQueries({ queryKey: synthesisKey(unit, interview.id) });
        done();
      });
    },
  });
  const complete = roles.every((item) => item.role) && roles.some((item) => item.role === "candidate");
  return (
    <form
      className="max-w-xl space-y-4"
      onSubmit={(event) => {
        event.preventDefault();
        if (complete && !save.isPending) save.mutate();
      }}
    >
      <h2 className="font-display text-xl font-bold">{t("interviews.recorded.roles")}</h2>
      <p className="text-muted-foreground">{t("interviews.recorded.roleHelp")}</p>
      {roles.map(({ label, role }, index) => (
        <div className="space-y-2" key={label}>
          <Label htmlFor={`speaker-${index}`}>
            <bdi {...USER_CONTENT} className="break-words">
              {label}
            </bdi>
          </Label>
          <Select
            value={role ?? ""}
            disabled={save.isPending}
            onValueChange={(value) =>
              setRoles((rows) =>
                rows.map((row) =>
                  row.label === label ? { ...row, role: choices.find((item) => item === value) ?? null } : row,
                ),
              )
            }
          >
            <SelectTrigger className="w-full" id={`speaker-${index}`} data-testid={`speaker-${index}`}>
              <SelectValue placeholder={t("interviews.recorded.choose")} />
            </SelectTrigger>
            <SelectContent>
              {choices.map((value) => (
                <SelectItem key={value} value={value} data-testid={`speaker-${index}-${value}`}>
                  {t(`interviews.recorded.speaker.${value}`)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      ))}
      {save.isError && (
        <p role="alert" className="text-destructive">
          {interviewError(t, save.error)}
        </p>
      )}
      <Button type="submit" disabled={!complete || save.isPending} data-testid="interview-save-roles">
        {t("interviews.recorded.save")}
      </Button>
    </form>
  );
}

function timestamp(ms: number) {
  const seconds = Math.floor(ms / 1000);
  const minutes = Math.floor(seconds / 60);
  return [Math.floor(minutes / 60), minutes % 60, seconds % 60]
    .map((value) => String(value).padStart(2, "0"))
    .join(":");
}

function captionsTime(ms: number) {
  return timestamp(ms) + "." + String(ms % 1000).padStart(3, "0");
}

function useCaptions(segments: components["schemas"]["Segment"][] | undefined) {
  const { t } = useTranslation();
  const [source, setSource] = useState<string>();
  useEffect(() => {
    if (!segments) return;
    const cues = segments.map(({ start_ms, end_ms, text, speaker }) => {
      const plain = text
        .replaceAll("&", "&amp;")
        .replaceAll("<", "&lt;")
        .replaceAll(">", "&gt;")
        .replace(/\n{2,}/g, "\n");
      return `${captionsTime(start_ms)} --> ${captionsTime(end_ms)}\n${t(`interviews.recorded.speaker.${speaker}`)}: ${plain}`;
    });
    const url = URL.createObjectURL(new Blob(["WEBVTT\n\n", cues.join("\n\n")], { type: "text/vtt" }));
    setSource(url);
    return () => URL.revokeObjectURL(url);
  }, [segments, t]);
  return source;
}

function Transcript({
  locked,
  unit,
  interview,
  canRequest,
  panel,
}: {
  unit: string;
  interview: Interview;
  locked: boolean;
  canRequest: boolean;
  panel: components["schemas"]["ApplicationScorecards"] | undefined;
}) {
  const { t } = useTranslation();
  const query = useQuery({ ...synthesisQuery(unit, interview.id), enabled: !!interview.synthesis });
  const me = useMe();
  const consent = useQuery({
    ...candidateQueryOptions(unit, panel?.candidate.id ?? ""),
    enabled: !!panel && hasUnitPermission(me, unit, "candidates.read"),
    refetchOnMount: "always",
    select: (candidate) => candidate.consents.interview_recording.status,
  });
  const status = currentRead(consent);
  // A panel change remounts this observer. An older full response cannot override the blind lock.
  const synthesis = locked ? { locked: true } : interview.synthesis ? currentRead(query) : undefined;
  if (status && status !== "active")
    return (
      <EmptyState
        icon={FileText}
        title={t("interviews.recorded.consent")}
        description={t("interviews.recorded.errors.consent")}
      />
    );
  if (interview.synthesis && query.isError)
    return (
      <QueryError
        testId="synthesis-error"
        error={query.error}
        message={interviewError(t, query.error)}
        retryLabel={t("pipeline.retry")}
        onRetry={() => void query.refetch()}
      />
    );
  if ((consent.isEnabled && !status && !consent.isError) || (interview.synthesis && !synthesis))
    return <QueryLoading testId="synthesis-loading" label={t("pipeline.loading")} />;
  // A changed draft or blind lock must discard the previous selection, player and local form.
  const key = synthesis && "locked" in synthesis ? "locked" : (synthesis?.id ?? "empty");
  return (
    <Review
      key={key}
      unit={unit}
      interview={interview}
      canRequest={canRequest}
      panel={panel}
      synthesis={synthesis}
      status={status}
    />
  );
}

function Review({
  unit,
  interview,
  canRequest,
  panel,
  synthesis,
  status,
}: {
  unit: string;
  interview: Interview;
  canRequest: boolean;
  panel: components["schemas"]["ApplicationScorecards"] | undefined;
  status: components["schemas"]["ConsentStatusBody"] | undefined;
  synthesis: components["schemas"]["InterviewSynthesis"] | components["schemas"]["LockedSynthesis"] | undefined;
}) {
  const { t } = useTranslation();
  const player = useRef<HTMLVideoElement>(null);
  const [mediaError, setMediaError] = useState(false);
  const [input, setInput] = useState("");
  const [q, setQuery] = useState("");
  const [position, setPosition] = useState(0);
  const transcript = useQuery(transcriptQuery(unit, interview.id));
  const content = currentRead(transcript);
  const captions = useCaptions(interview.recording ? content?.segments : undefined);
  const search = useQuery({ ...transcriptQuery(unit, interview.id, q), enabled: !!q, retry: false });
  const results = q && !search.isFetching ? currentRead(search) : undefined;
  const matches = results?.matches ?? [];
  const highlighted = new Set(matches);
  const [citation, setCitation] = useState<number>();
  const selected = citation ?? matches[position];
  const rows = useRef<HTMLOListElement>(null);
  useEffect(() => {
    if (selected !== undefined)
      rows.current?.querySelector(`[data-segment="${selected}"]`)?.scrollIntoView({ block: "nearest" });
  }, [selected]);

  function jump({ segment_id, start_ms }: components["schemas"]["InterviewCitation"]) {
    if (player.current && !mediaError) player.current.currentTime = start_ms / 1000;
    setCitation(segment_id);
    const target = rows.current?.querySelector<HTMLElement>(`[data-segment="${segment_id}"]`);
    target?.focus({ preventScroll: true });
    target?.scrollIntoView({ block: "nearest" });
  }

  if (transcript.isError || (q && deniesTranscript(search.error))) {
    const failed = transcript.isError ? transcript : search;
    return (
      <QueryError
        testId="transcript-error"
        error={failed.error}
        message={interviewError(t, failed.error)}
        retryLabel={t("pipeline.retry")}
        onRetry={() => void failed.refetch()}
      />
    );
  }
  if (!content) return <QueryLoading testId="transcript-loading" label={t("pipeline.loading")} />;
  return (
    <div className="grid min-w-0 items-start gap-6 lg:grid-cols-2">
      <div className="min-w-0 space-y-4">
        {interview.recording && (
          <div className="min-w-0">
            <video
              data-testid="interview-player"
              ref={player}
              src={recordingUrl(unit, interview.id)}
              preload="metadata"
              controls
              aria-label={t("interviews.recorded.player")}
              className="w-full"
              onError={() => setMediaError(true)}
            >
              <track
                kind="captions"
                srcLang={interview.locale}
                src={captions}
                label={t("interviews.recorded.captions")}
              />
            </video>
            {mediaError && (
              <p role="alert" className="text-destructive">
                {t("interviews.recorded.mediaError")}
              </p>
            )}
          </div>
        )}
        <section className="min-w-0 space-y-3">
          <form
            className="space-y-2"
            onSubmit={(event) => {
              event.preventDefault();
              setCitation(undefined);
              setPosition(0);
              setQuery(input.trim());
            }}
          >
            <Label htmlFor="transcript-search">{t("interviews.recorded.search")}</Label>
            <div className="flex gap-2">
              <Input
                id="transcript-search"
                type="search"
                data-testid="transcript-search"
                value={input}
                onChange={(event) => {
                  setInput(event.target.value);
                  setQuery("");
                  setCitation(undefined);
                  setPosition(0);
                }}
              />
              <Button type="submit" data-testid="transcript-submit">
                {t("interviews.recorded.find")}
              </Button>
            </div>
          </form>
          {q &&
            search.isError &&
            (isApiError(search.error) && search.error.status === 422 ? (
              <p role="alert" className="text-destructive">
                {interviewError(t, search.error)}
              </p>
            ) : (
              <QueryError
                testId="transcript-search-error"
                error={search.error}
                message={interviewError(t, search.error)}
                retryLabel={t("pipeline.retry")}
                onRetry={() => void search.refetch()}
              />
            ))}
          {results && (
            <div className="flex flex-wrap items-center gap-2">
              <span role="status" data-testid="transcript-count" className="tabular-nums">
                {t("interviews.recorded.matches", {
                  current: matches.length ? position + 1 : 0,
                  total: matches.length,
                })}
              </span>
              <Button
                variant="outline"
                size="sm"
                type="button"
                data-testid="transcript-previous"
                disabled={!matches.length}
                onClick={() => {
                  setCitation(undefined);
                  setPosition((position + matches.length - 1) % matches.length);
                }}
              >
                <ChevronUp size={16} strokeWidth={1.75} aria-hidden="true" />
                {t("interviews.recorded.previous")}
              </Button>
              <Button
                variant="outline"
                size="sm"
                type="button"
                data-testid="transcript-next"
                disabled={!matches.length}
                onClick={() => {
                  setCitation(undefined);
                  setPosition((position + 1) % matches.length);
                }}
              >
                <ChevronDown size={16} strokeWidth={1.75} aria-hidden="true" />
                {t("interviews.recorded.next")}
              </Button>
            </div>
          )}
          <ol
            className="bg-card max-h-[55dvh] divide-y overflow-y-auto rounded-xl border"
            ref={rows}
            data-testid="interview-transcript"
          >
            {content.segments.map((segment) => (
              <li
                key={segment.segment_id}
                tabIndex={-1}
                id={`segment-${segment.segment_id}`}
                data-segment={segment.segment_id}
                data-testid={`segment-${segment.segment_id}`}
                aria-current={selected === segment.segment_id ? "true" : undefined}
                className={
                  selected === segment.segment_id
                    ? "bg-secondary p-4 font-semibold"
                    : highlighted.has(segment.segment_id)
                      ? "bg-secondary p-4"
                      : "p-4"
                }
              >
                <div className="flex flex-wrap items-center gap-2">
                  <Badge variant="outline">{t(`interviews.recorded.speaker.${segment.speaker}`)}</Badge>
                  {interview.recording ? (
                    <Button
                      variant="link"
                      size="xs"
                      disabled={mediaError}
                      data-testid={`seek-${segment.segment_id}`}
                      onClick={() => {
                        if (player.current) player.current.currentTime = segment.start_ms / 1000;
                      }}
                    >
                      {timestamp(segment.start_ms)}
                    </Button>
                  ) : (
                    <span className="text-muted-foreground tabular-nums">{timestamp(segment.start_ms)}</span>
                  )}
                </div>
                <p {...USER_CONTENT} className="mt-2 whitespace-pre-wrap break-words">
                  {segment.text}
                </p>
              </li>
            ))}
          </ol>
        </section>
      </div>
      <InterviewSynthesis
        unit={unit}
        interview={interview}
        synthesis={synthesis}
        status={status}
        panel={panel}
        canRequest={canRequest}
        jump={jump}
        segments={content.segments}
        timestamp={timestamp}
      />
    </div>
  );
}
