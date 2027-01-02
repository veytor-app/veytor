import { type ReactNode, useEffect, useId, useLayoutEffect, useRef, useState } from "react";

import { useQuery } from "@tanstack/react-query";

import { History } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { stageName } from "@/components/pipeline/labels";
import { useFormatDateTime } from "@/components/privacy/portal-format";
import { EmptyState } from "@/components/shell/empty-state";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import type { components, operations } from "@/lib/api-types.gen";
import type { Stage } from "@/lib/pipeline/api";
import { stageTones } from "@/lib/pipeline/stage-tone";
import { ENTERPRISE_FEATURE_TYPE } from "@/lib/team";

type Schema = components["schemas"];
type Interview = Schema["Interview"];
type Invitation = Schema["Invitation"];
type ApplicationPath = operations["inviteAiInterview"]["parameters"]["path"];
type InterviewPath = operations["listInterviewAttempts"]["parameters"]["path"];
type StageChoice = Pick<Stage, "id" | "category" | "name" | "default_key" | "archived_at">;
type Action = "resend" | "cancel";
type Notice =
  | "sent"
  | "resent"
  | "revoked"
  | "duplicate"
  | "conflict"
  | "failed"
  | "refreshFailed"
  | "missing"
  | "anonymous"
  | "unavailable";

export interface AiInterviewControlsProps {
  edition: Schema["EditionName"];
  canManage: boolean;
  canRead: boolean;
  /** Changes on sign-in, sign-out or a change of staff identity. */
  identity: string;
  application: ApplicationPath;
  candidateId: string;
  email: string | null;
  anonymized: boolean;
  stages: readonly StageChoice[];
  currentStageId: string;
  interviews: readonly Interview[];
  /** The way to an interview's own page, for who may read it. */
  link?: ((interview: Interview) => ReactNode) | undefined;
  send: (path: ApplicationPath, body: Invitation, signal: AbortSignal) => Promise<Interview>;
  resend: (path: InterviewPath, signal: AbortSignal) => Promise<Interview>;
  cancel: (path: InterviewPath, signal: AbortSignal) => Promise<Interview>;
  attempts: (path: InterviewPath, signal: AbortSignal) => Promise<Schema["AttemptHistory"]>;
  /** Publish only to this application's list. The duplicate ID is a hint, never authority to read it. */
  refresh: (path: ApplicationPath, signal: AbortSignal, interviewId?: string) => Promise<void>;
}

function isOpen(interview: Interview) {
  return interview.status === "invited" || interview.status === "in_progress";
}

/** The edition or its license refuses the feature: trying again cannot help. */
function isUnavailable(error: unknown) {
  return typeof error === "object" && !!error && "type" in error && error.type === ENTERPRISE_FEATURE_TYPE;
}

function failure(error: unknown): { notice: Notice; id?: string } {
  if (isUnavailable(error)) return { notice: "unavailable" };
  if (typeof error === "object" && error && "status" in error) {
    if (error.status === 410) return { notice: "anonymous" };
    if (
      error.status === 422 &&
      "errors" in error &&
      Array.isArray(error.errors) &&
      error.errors.some((field) => field?.code === "candidate.no_email")
    )
      return { notice: "missing" };
    if (error.status === 409) {
      const duplicate =
        "type" in error && typeof error.type === "string" && error.type.endsWith("interview-already-open");
      const id =
        duplicate && "interview_id" in error && typeof error.interview_id === "string" ? error.interview_id : undefined;
      return { notice: duplicate ? "duplicate" : "conflict", id };
    }
  }
  return { notice: "failed" };
}

export function AiInterviewControls(props: AiInterviewControlsProps) {
  if (props.edition !== "enterprise" || (!props.canManage && !props.canRead)) return null;
  const { application, identity, candidateId, email, anonymized, canManage, canRead, currentStageId } = props;
  const scope = JSON.stringify([
    identity,
    application.business_unit_id,
    application.application_id,
    candidateId,
    email,
    anonymized,
    canManage,
    canRead,
    currentStageId,
  ]);
  return <Controls key={scope} {...props} />;
}

function Controls(props: AiInterviewControlsProps) {
  const { t } = useTranslation();
  const { application, stages, interviews, canRead, canManage, email, anonymized } = props;
  const [notice, setNotice] = useState<Notice>();
  const [busy, setBusy] = useState(false);
  const [unavailable, setUnavailable] = useState(false);
  const [historyVersions, setHistoryVersions] = useState<Record<string, number>>({});
  const request = useRef<AbortController | null>(null);
  useLayoutEffect(() => () => request.current?.abort(), []);
  const records = interviews.filter(
    (row) => row.kind === "ai_autonomous_voice" && row.application_id === application.application_id,
  );
  const active = stages.filter((stage) => stage.category === "active" && !stage.archived_at);
  const tones = stageTones(stages);
  const missing = !email?.trim() || notice === "missing";
  const blocked = anonymized || notice === "anonymous";
  const locked = busy || blocked || unavailable || notice === "refreshFailed";
  const open = records.some(isOpen);

  async function run(write?: (signal: AbortSignal) => Promise<Interview>, success?: Notice) {
    if (request.current || !canManage || blocked) return;
    const controller = new AbortController();
    request.current = controller;
    const { signal } = controller;
    setBusy(true);
    let result: { notice?: Notice; id?: string } = {};
    try {
      if (write) {
        const row = await write(signal);
        if (row.application_id !== application.application_id || row.kind !== "ai_autonomous_voice") throw new Error();
        result = { notice: success, id: row.id };
      }
    } catch (error) {
      result = failure(error);
    }
    if (signal.aborted) return;
    if (result.notice === "unavailable") setUnavailable(true);
    try {
      if (result.notice !== "anonymous" && result.notice !== "missing" && result.notice !== "unavailable") {
        await props.refresh(application, signal, result.id);
        // Resending can end a practice attempt without changing the interview or its counters.
        if (canRead && !signal.aborted) {
          const id = result.id;
          setHistoryVersions((versions) => {
            const next = { ...versions };
            for (const row of records) {
              if (!id || row.id === id) next[row.id] = (versions[row.id] ?? 0) + 1;
            }
            return next;
          });
        }
      }
    } catch {
      result = { notice: "refreshFailed" };
    }
    if (signal.aborted) return;
    request.current = null;
    setBusy(false);
    setNotice(result.notice);
  }

  if (!canManage && !records.length) return null;
  return (
    <section data-testid="ai-interview" className="grid min-w-0 gap-4" aria-busy={busy}>
      <h4 className="font-display font-semibold">{t("interviews.ai.title")}</h4>
      {blocked && <p role="alert">{t("interviews.ai.anonymous")}</p>}
      {!blocked && canManage && missing && <p role="alert">{t("interviews.ai.missing")}</p>}
      {!blocked && unavailable && (
        <p role="alert" data-testid="ai-unavailable">
          {t("interviews.ai.unavailable")}
        </p>
      )}
      {notice && notice !== "anonymous" && notice !== "missing" && notice !== "unavailable" && (
        <div role="status" data-testid="ai-notice" className="grid gap-2">
          {t(`interviews.ai.${notice}`)}
          {notice === "refreshFailed" && (
            <Button type="button" variant="outline" disabled={busy} data-testid="ai-retry" onClick={() => void run()}>
              {t("interviews.ai.retry")}
            </Button>
          )}
        </div>
      )}
      {canManage && !open && !blocked && (
        <InvitationForm
          stages={active}
          initialStage={props.currentStageId}
          disabled={locked || missing}
          send={(body) => void run((signal) => props.send(application, body, signal), "sent")}
        />
      )}
      {records.map((row) => {
        const path = { business_unit_id: application.business_unit_id, interview_id: row.id };
        const stage = stages.find((item) => item.id === row.stage_id);
        return (
          <article
            key={row.id}
            data-testid={`ai-interview-${row.id}`}
            className="bg-card shadow-card grid min-w-0 gap-3 rounded-xl border p-4"
          >
            <div className="flex flex-wrap items-center gap-2">
              <span className="flex items-center gap-2 font-medium">
                {stage && (
                  <span
                    aria-hidden
                    className="size-3 shrink-0 rounded-full"
                    style={{ backgroundColor: tones.get(stage.id) }}
                  />
                )}
                <span className="wrap-anywhere" {...USER_CONTENT}>
                  {stageName(t, stage)}
                </span>
              </span>
              {row.status !== "ready" && row.status !== "awaiting_speakers" && (
                <Badge variant="secondary" className="max-w-full whitespace-normal">
                  {t(`interviews.ai.states.${row.status}`)}
                </Badge>
              )}
              {!blocked && props.link && <span className="ml-auto">{props.link(row)}</span>}
            </div>
            <Counters interview={row} />
            {canManage && isOpen(row) && !blocked && (
              <div className="flex flex-wrap gap-2">
                {(["resend", "cancel"] as const).map((action) => (
                  <Confirm
                    key={action}
                    action={action}
                    id={row.id}
                    disabled={locked || (action === "resend" && missing)}
                    confirm={() =>
                      void run((signal) => props[action](path, signal), action === "cancel" ? "revoked" : "resent")
                    }
                  />
                ))}
              </div>
            )}
            {canRead && !blocked && (
              <AttemptList
                path={path}
                load={props.attempts}
                interview={row}
                version={historyVersions[row.id] ?? 0}
                onUnavailable={setUnavailable}
              />
            )}
          </article>
        );
      })}
    </section>
  );
}

function InvitationForm({
  stages,
  initialStage,
  disabled,
  send,
}: {
  stages: readonly StageChoice[];
  initialStage: string;
  disabled: boolean;
  send: (body: Invitation) => void;
}) {
  const { t } = useTranslation();
  const id = useId();
  const [selected, select] = useState(initialStage);
  const stage = stages.find((item) => item.id === selected);
  if (!stages.length) return <p>{t("interviews.ai.noStage")}</p>;
  return (
    <form
      className="grid max-w-xl gap-3"
      onSubmit={(event) => {
        event.preventDefault();
        if (!stage || disabled) return;
        const fields = new FormData(event.currentTarget);
        send({
          stage_id: stage.id,
          question_count: Number(fields.get("questions")),
          expires_in_days: Number(fields.get("days")),
        });
      }}
    >
      <div className="grid gap-2">
        <Label htmlFor={id}>{t("interviews.ai.stage")}</Label>
        <Select value={stage?.id ?? ""} onValueChange={select} disabled={disabled}>
          <SelectTrigger id={id} className="w-full min-w-0" data-testid="ai-stage">
            <SelectValue placeholder={t("interviews.ai.noStage")} />
          </SelectTrigger>
          <SelectContent>
            {stages.map((item) => (
              <SelectItem key={item.id} value={item.id} data-testid={`ai-stage-${item.id}`}>
                <span {...USER_CONTENT}>{stageName(t, item)}</span>
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>
      <div className="grid gap-3 sm:grid-cols-2">
        <div className="grid gap-2">
          <Label htmlFor={`${id}-questions`}>{t("interviews.ai.questions")} (3–8)</Label>
          <Input
            id={`${id}-questions`}
            name="questions"
            data-testid="ai-questions"
            type="number"
            required
            min={3}
            max={8}
            defaultValue={5}
            disabled={disabled}
          />
        </div>
        <div className="grid gap-2">
          <Label htmlFor={`${id}-days`}>{t("interviews.ai.days")} (1–14)</Label>
          <Input
            id={`${id}-days`}
            name="days"
            data-testid="ai-days"
            type="number"
            required
            min={1}
            max={14}
            defaultValue={7}
            disabled={disabled}
          />
        </div>
      </div>
      <p className="text-muted-foreground">{t("interviews.ai.choice")}</p>
      <Button type="submit" data-testid="ai-send" disabled={disabled || !stage}>
        {t("interviews.ai.send")}
      </Button>
    </form>
  );
}

function Confirm({
  action,
  id,
  disabled,
  confirm,
}: {
  action: Action;
  id: string;
  disabled: boolean;
  confirm: () => void;
}) {
  const { t } = useTranslation();
  const label = t(`interviews.ai.${action}`);
  return (
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button type="button" variant="outline" data-testid={`ai-${action}-${id}`} disabled={disabled}>
          {label}
        </Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{label}</AlertDialogTitle>
          <AlertDialogDescription>{t(`interviews.ai.${action}Warning`)}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel data-testid="ai-keep">{t("interviews.ai.keep")}</AlertDialogCancel>
          <AlertDialogAction
            data-testid="ai-confirm"
            variant={action === "cancel" ? "destructive" : "default"}
            disabled={disabled}
            onClick={confirm}
          >
            {label}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

function Counters({ interview }: { interview: Interview }) {
  const { t } = useTranslation();
  const date = useFormatDateTime();
  const { attempts, expires_at } = interview;
  return (
    <dl className="flex flex-wrap gap-x-6 gap-y-2 tabular-nums">
      {attempts &&
        (["practice", "official"] as const).map((mode) => (
          <div key={mode}>
            <dt className="text-muted-foreground">{t(`interviews.ai.${mode}`)}</dt>
            <dd data-testid={`ai-${mode}-${interview.id}`}>
              {t("interviews.ai.used", { used: attempts[`${mode}_used`], max: attempts[`max_${mode}`] })}
            </dd>
          </div>
        ))}
      {expires_at && (
        <div>
          <dt className="text-muted-foreground">{t("interviews.ai.expires")}</dt>
          <dd data-testid={`ai-expiry-${interview.id}`}>
            <time dateTime={expires_at}>{date(expires_at)}</time>
          </dd>
        </div>
      )}
    </dl>
  );
}

function AttemptList({
  path,
  load,
  interview,
  version,
  onUnavailable,
}: {
  path: InterviewPath;
  load: AiInterviewControlsProps["attempts"];
  interview: Interview;
  version: number;
  onUnavailable: (unavailable: true) => void;
}) {
  const { t } = useTranslation();
  const date = useFormatDateTime();
  const scope = useId();
  const history = useQuery({
    queryKey: ["staff-interview-attempts", scope, path, interview.status, interview.attempts, version],
    queryFn: ({ signal }) => load(path, signal),
    retry: false,
    gcTime: 0,
  });
  const refused = history.isError && isUnavailable(history.error);
  useEffect(() => {
    if (refused) onUnavailable(true);
  }, [refused, onUnavailable]);
  // The controls show the one notice for it: no retry, and no "no access" page.
  if (refused) return null;
  if (history.isPending) return <QueryLoading testId="ai-loading" label={t("interviews.ai.loading")} />;
  if (history.isError)
    return (
      <QueryError
        testId="ai-history-error"
        error={history.error}
        message={t("interviews.ai.loadFailed")}
        retryLabel={t("pipeline.retry")}
        onRetry={() => void history.refetch()}
      />
    );
  if (!history.data.items.length)
    return <EmptyState icon={History} title={t("interviews.ai.empty")} description={t("interviews.ai.emptyHelp")} />;
  return (
    <Table aria-label={t("interviews.ai.history")} data-testid={`ai-history-${interview.id}`}>
      <TableHeader>
        <TableRow>
          <TableHead>{t("interviews.ai.attempt")}</TableHead>
          <TableHead>{t("interviews.ai.status")}</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {history.data.items.map((item) => (
          <TableRow key={item.id} data-testid={`ai-attempt-${item.id}`} className="tabular-nums">
            <TableCell className="align-top whitespace-normal">
              {t(`interviews.ai.${item.mode}`)} {item.number}
              <div className="text-muted-foreground">{t("interviews.ai.started")}</div>
              <time dateTime={item.started_at}>{date(item.started_at)}</time>
            </TableCell>
            <TableCell className="align-top whitespace-normal">
              <Badge variant="outline" className="whitespace-normal">
                {t(`interviews.ai.states.${item.status}`)}
              </Badge>
              <div className="text-muted-foreground">
                {item.ended_at ? t("interviews.ai.ended") : t("interviews.ai.deadline")}
              </div>
              <time dateTime={item.ended_at ?? item.deadline_at}>{date(item.ended_at ?? item.deadline_at)}</time>
            </TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>
  );
}
