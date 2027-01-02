import { useEffect, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { ConsentStatusBadge } from "@/components/privacy/consent-status-badge";
import { useFormatDateTime } from "@/components/privacy/portal-format";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { hasUnitPermission, useMe } from "@/lib/access";
import { candidateQueryOptions } from "@/lib/candidates";
import { type Stage, stagesQuery } from "@/lib/pipeline/api";
import type { ApplicationScorecards } from "@/lib/pipeline/scorecards";
import {
  attachRecording,
  createInterview,
  currentRead,
  interviewError,
  interviewsQuery,
  isResubmitUnsafe,
  listKey,
} from "@/lib/recorded-interviews";
import { poolCandidatesQuery } from "@/lib/scheduling/pools";
import { bindToIdentity } from "@/lib/session";

import { stageName } from "./labels";
import { useAiInterviews } from "./recorded-ai-interviews";

type Props = {
  unit: string;
  applicationId: string;
  candidateId: string;
  jobId: string;
  scorecards?: ApplicationScorecards;
  stageId: string;
};

export function RecordedInterviews(props: Props) {
  const { unit, applicationId, scorecards, candidateId, jobId } = props;
  const { t } = useTranslation();
  const me = useMe();
  const formatDate = useFormatDateTime();
  const [open, setOpen] = useState(false);
  const manage = hasUnitPermission(me, unit, "interviews.manage");
  const read = hasUnitPermission(me, unit, "interviews.read");
  const panel =
    scorecards?.stages.filter((stage) => stage.panel.some((member) => member.user.id === me?.user?.id)) ?? [];
  // A manager without `interviews.read` sends invitations but reads no list.
  const listed = read || panel.length > 0;
  const visible = listed || manage;
  const list = useQuery({ ...interviewsQuery(unit, applicationId), enabled: listed });
  const items = currentRead(list)?.items;
  const stages = useQuery({ ...stagesQuery(unit, jobId), enabled: visible });
  const consent = useQuery({
    ...candidateQueryOptions(unit, candidateId),
    enabled: visible && hasUnitPermission(me, unit, "candidates.read"),
    select: (candidate) => candidate.consents.interview_recording.status,
  });
  // A live reload resets the stages: an open upload dialog keeps its options meanwhile.
  const [lastStages, setLastStages] = useState(stages.data?.items);
  useEffect(() => {
    if (stages.data) setLastStages(stages.data.items);
  }, [stages.data]);
  const stageItems = stages.data?.items ?? lastStages;
  const ai = useAiInterviews({
    ...props,
    stages: stageItems,
    items,
    identity: `${me?.organization.id}:${me?.user?.id}`,
    manage,
    read,
    readCandidate: hasUnitPermission(me, unit, "candidates.read"),
  });
  const rows = items?.filter((item) => !ai.shown.has(item.id));
  if (!visible || !me?.user || (!listed && !ai.enterprise)) return null;
  const options =
    stageItems?.filter((stage) => (manage ? !stage.archived_at : panel.some((row) => row.stage_id === stage.id))) ?? [];
  const upload = listed && (manage || panel.length > 0) && options.length > 0;
  return (
    <section className="space-y-3" data-testid="recorded-interviews">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="font-display text-base font-semibold">{t("interviews.recorded.title")}</h3>
        {upload && (
          <Button variant="outline" size="sm" data-testid="interview-upload" onClick={() => setOpen(true)}>
            {t("interviews.recorded.upload")}
          </Button>
        )}
      </div>
      <div className="flex flex-wrap items-center gap-2 text-sm">
        <span>{t("interviews.recorded.consent")}</span>
        {consent.isSuccess ? (
          <ConsentStatusBadge status={consent.data} testId="interview-consent" />
        ) : (
          <span data-testid="interview-consent-unverified">{t("interviews.recorded.unverified")}</span>
        )}
      </div>
      {listed && !items && !list.isError && <QueryLoading testId="recorded-loading" label={t("pipeline.loading")} />}
      {list.isError && (
        <QueryError
          error={list.error}
          message={interviewError(t, list.error)}
          retryLabel={t("pipeline.retry")}
          testId="recorded-error"
          onRetry={() => void list.refetch()}
        />
      )}
      {items && items.length === 0 && <p className="text-muted-foreground text-sm">{t("interviews.recorded.empty")}</p>}
      {rows && rows.length > 0 && (
        <ul className="bg-card divide-y rounded-xl border">
          {rows.map((item) => (
            <li key={item.id} className="space-y-2 p-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <Button asChild variant="link" size="xs">
                  <Link
                    data-testid={`interview-open-${item.id}`}
                    to="/recorded-interviews/$interviewId"
                    params={{ interviewId: item.id }}
                  >
                    {t(`interviews.recorded.kind.${item.kind}`)}
                  </Link>
                </Button>
                <Badge variant="secondary">{t(`interviews.recorded.status.${item.status}`)}</Badge>
              </div>
              <div className="text-muted-foreground flex flex-wrap justify-between gap-2 text-sm">
                <bdi {...USER_CONTENT} className="break-words">
                  {stageName(
                    t,
                    stageItems?.find((stage) => stage.id === item.stage_id),
                  )}
                </bdi>
                <time dateTime={item.created_at} className="tabular-nums">
                  {formatDate(item.created_at)}
                </time>
              </div>
            </li>
          ))}
        </ul>
      )}
      {ai.section}
      {open && upload && (
        <UploadDialog {...props} options={options} manage={manage} user={me.user} close={() => setOpen(false)} />
      )}
    </section>
  );
}

function UploadDialog({
  unit,
  applicationId,
  stageId,
  options,
  manage,
  user,
  close,
}: Props & {
  options: Stage[];
  manage: boolean;
  user: { id: string; display_name: string };
  close: () => void;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const navigate = useNavigate();
  const members = useQuery({ ...poolCandidatesQuery(unit), enabled: manage });
  const [stage, setStage] = useState(options.find((row) => row.id === stageId)?.id ?? options[0]?.id ?? "");
  const [interviewer, setInterviewer] = useState(user.id);
  const [transcript, setTranscript] = useState<File>();
  const [recording, setRecording] = useState<File>();
  const [created, setCreated] = useState<string>();
  const showInterview = (id: string) =>
    void navigate({ to: "/recorded-interviews/$interviewId", params: { interviewId: id } });
  const save = useMutation({
    networkMode: "always",
    mutationFn: async () => {
      const sameIdentity = bindToIdentity();
      if (!transcript) return;
      try {
        const interviewId = created ?? (await createInterview(unit, applicationId, stage, interviewer, transcript)).id;
        // Keep the created ID for a recording retry, even if the separate media request fails.
        if (!created) sameIdentity(() => setCreated(interviewId));
        if (recording) await sameIdentity(() => attachRecording(unit, interviewId, recording));
        sameIdentity(() => showInterview(interviewId));
      } finally {
        sameIdentity(() => void client.invalidateQueries({ queryKey: listKey(unit, applicationId) }));
      }
    },
  });
  const unsafe = isResubmitUnsafe(save.error, created);
  const busy = save.isPending;
  return (
    <Dialog
      open
      onOpenChange={(value) => {
        if (!value && !busy) close();
      }}
    >
      <DialogContent className="gap-4 p-6" data-testid="interview-upload-dialog">
        <div className="space-y-2">
          <DialogTitle>{t("interviews.recorded.upload")}</DialogTitle>
          <DialogDescription>{t("interviews.recorded.help")}</DialogDescription>
        </div>
        <form
          className="space-y-4"
          onSubmit={(event) => {
            event.preventDefault();
            if (!busy && !unsafe) save.mutate();
          }}
        >
          <div className="space-y-2">
            <Label htmlFor="interview-stage">{t("interviews.recorded.stage")}</Label>
            <Select value={stage} onValueChange={setStage} disabled={busy || !!created}>
              <SelectTrigger id="interview-stage" data-testid="interview-stage" className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {options.map((row) => (
                  <SelectItem key={row.id} value={row.id} data-testid={`interview-stage-${row.id}`}>
                    {stageName(t, row)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <div className="space-y-2">
            <Label htmlFor="interview-person">{t("interviews.recorded.interviewer")}</Label>
            <Select value={interviewer} onValueChange={setInterviewer} disabled={!manage || busy || !!created}>
              <SelectTrigger id="interview-person" className="w-full" data-testid="interview-person">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value={user.id} data-testid={`interview-person-${user.id}`}>
                  {user.display_name}
                </SelectItem>
                {members.data
                  ?.filter((member) => member.user_id !== user.id && member.display_name)
                  .map((person) => (
                    <SelectItem
                      key={person.user_id}
                      value={person.user_id}
                      data-testid={`interview-person-${person.user_id}`}
                    >
                      {person.display_name}
                    </SelectItem>
                  ))}
              </SelectContent>
            </Select>
            {members.isError && <p role="alert">{t("interviews.recorded.membersFailed")}</p>}
          </div>
          <div className="space-y-2">
            <Label htmlFor="interview-vtt">{t("interviews.recorded.transcript")}</Label>
            <Input
              id="interview-vtt"
              type="file"
              data-testid="interview-vtt"
              accept=".vtt,text/vtt"
              required
              disabled={busy || !!created}
              onChange={(e) => setTranscript(e.target.files?.[0])}
            />
          </div>
          <div className="space-y-2">
            <Label htmlFor="interview-file">{t("interviews.recorded.recording")}</Label>
            <Input
              id="interview-file"
              type="file"
              data-testid="interview-file"
              accept="video/mp4,video/webm,audio/webm"
              disabled={busy}
              onChange={(e) => setRecording(e.target.files?.[0])}
            />
          </div>
          {save.isError && (
            <p role="alert" className="text-destructive" data-testid="interview-upload-error">
              {created && t("interviews.recorded.saved")}{" "}
              {interviewError(t, save.error, created ? "recording" : "transcript")}
            </p>
          )}
          <div className="flex flex-wrap justify-end gap-2">
            {created && (
              <Button
                type="button"
                variant="outline"
                data-testid="interview-continue"
                disabled={busy}
                onClick={() => showInterview(created)}
              >
                {t("interviews.recorded.continue")}
              </Button>
            )}
            <Button
              type="submit"
              data-testid="interview-submit"
              disabled={busy || unsafe || !stage || !transcript || (created !== undefined && !recording)}
            >
              {t(created ? "interviews.recorded.retryRecording" : "interviews.recorded.upload")}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
