import { useRef, useState } from "react";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";

import type { Conflict, Manage, Send, Submission, VoidReason } from "./contract";

export type Action = { kind: "send" } | { kind: "resend" | "share" | "cancel" | "void"; item: Submission };

type Problem = Pick<Conflict, "status" | "code" | "submission_id">;

function errorKey(problem: Problem) {
  switch (problem.code) {
    case "application-held":
      return "held";
    case "assessment-already-sent":
      return "duplicate";
    case "template-archived":
      return "archived";
    case "assessment-finalized":
      return "finalized";
    case "candidate-anonymized":
      return "gone";
    case "service-unavailable":
      return "unavailable";
    default:
      return problem.status === 422 ? "invalid" : "failed";
  }
}

function Choice({
  id,
  label,
  placeholder,
  options,
  value,
  onChange,
}: {
  id: string;
  label: string;
  placeholder: string;
  options: readonly { id: string; label: string }[];
  value: string;
  onChange: (id: string) => void;
}) {
  return (
    <div className="grid gap-2">
      <Label htmlFor={id}>{label}</Label>
      <Select value={value} onValueChange={onChange} required>
        <SelectTrigger id={id} data-testid={id} className="w-full">
          <SelectValue placeholder={placeholder} />
        </SelectTrigger>
        <SelectContent>
          {options.map((option) => (
            <SelectItem key={option.id} value={option.id} data-testid={`${id}-${option.id}`}>
              {option.label}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </div>
  );
}

function SendFields({ manage, input, update }: { manage: Manage; input: Send; update: (value: Send) => void }) {
  const { t } = useTranslation();
  const template = manage.templates.find((item) => item.id === input.template_id);
  const current = manage.stages.findIndex((stage) => stage.id === manage.currentStageId);
  const targets =
    current < 0
      ? []
      : manage.stages.slice(current + 1).filter((stage) => stage.category === "active" && !stage.archived_at);
  const limit = template?.time_limit_minutes ?? 0;
  return (
    <>
      <Choice
        id="assessment-template"
        label={t("assessments.staff.template")}
        placeholder={t("assessments.staff.choose")}
        value={input.template_id}
        onChange={(template_id) => update({ template_id, expires_in_days: input.expires_in_days })}
        options={manage.templates.map((item) => ({ id: item.id, label: item.title }))}
      />
      {template && (
        <div className="grid gap-2">
          <Label htmlFor="assessment-time">{t(limit ? "assessments.staff.extra" : "assessments.staff.limit")}</Label>
          <Input
            type="number"
            id="assessment-time"
            data-testid="assessment-time"
            min={1}
            max={480 - limit}
            value={input.time_limit_minutes == null ? "" : input.time_limit_minutes - limit}
            onChange={(event) =>
              update({
                ...input,
                time_limit_minutes: event.target.value ? limit + Number(event.target.value) : undefined,
              })
            }
          />
        </div>
      )}
      {template?.scored && template.kind !== "disc" && targets.length > 0 && (
        <>
          <div className="grid gap-2">
            <Label htmlFor="assessment-passing">{t("assessments.staff.passing")}</Label>
            <Input
              type="number"
              id="assessment-passing"
              data-testid="assessment-passing"
              min={0}
              max={100}
              value={input.passing_score ?? ""}
              onChange={(event) =>
                update({
                  ...input,
                  passing_score: event.target.value ? Number(event.target.value) : undefined,
                  advance_to_stage_id: event.target.value ? input.advance_to_stage_id : undefined,
                })
              }
            />
          </div>
          {input.passing_score != null && (
            <Choice
              id="assessment-target"
              label={t("assessments.staff.target")}
              placeholder={t("assessments.staff.chooseStage")}
              options={targets}
              value={input.advance_to_stage_id ?? ""}
              onChange={(advance_to_stage_id) => update({ ...input, advance_to_stage_id })}
            />
          )}
        </>
      )}
    </>
  );
}

function SharedLink({ url, close }: { url: string; close: () => void }) {
  const { t } = useTranslation();
  const [feedback, setFeedback] = useState<string>();
  return (
    <>
      <DialogDescription id="assessment-description">{t("assessments.staff.once")}</DialogDescription>
      <p className="wrap-anywhere select-all" data-testid="assessment-url">
        {url}
      </p>
      <p role="status">{feedback}</p>
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="outline" data-testid="assessment-close" onClick={close}>
          {t("assessments.staff.close")}
        </Button>
        <Button
          data-testid="assessment-copy"
          onClick={async () => {
            try {
              await navigator.clipboard.writeText(url);
              setFeedback(t("assessments.staff.copied"));
            } catch {
              setFeedback(t("assessments.staff.copyError"));
            }
          }}
        >
          {t("assessments.staff.copy")}
        </Button>
      </div>
    </>
  );
}

const reasons: VoidReason[] = ["wrong_recipient", "sent_in_error", "other"];

export function AssessmentDialog({
  action,
  manage,
  close,
  focusExisting,
  reload,
}: {
  action: Action;
  manage: Manage;
  close: () => void;
  focusExisting: (id: string) => void;
  reload: (voided?: Submission) => void;
}) {
  const { t } = useTranslation();
  const destination = useRef<string>(undefined);
  const [input, setInput] = useState<Send>({
    template_id: "",
    expires_in_days: action.kind === "send" ? 7 : undefined,
  });
  const [reason, setReason] = useState<VoidReason>();
  const [problem, setProblem] = useState<Problem>();
  const [pending, setPending] = useState(false);
  const [url, setUrl] = useState<string>();
  const { kind } = action;
  async function submit() {
    if (pending) return;
    setPending(true);
    setProblem(undefined);
    let voided: Submission | undefined;
    try {
      switch (action.kind) {
        case "send":
          await manage.send(input);
          break;
        case "resend":
          await manage.resend(action.item.id, { expires_in_days: input.expires_in_days });
          break;
        case "cancel":
          await manage.cancel(action.item.id);
          break;
        case "void":
          if (reason) voided = await manage.voidResult(action.item.id, { reason });
          break;
        case "share":
          setUrl((await manage.share(action.item.id)).url);
          return;
      }
      close();
    } catch (failure) {
      const error = failure as Partial<Conflict> | undefined;
      setProblem({
        status: error?.status ?? 0,
        code: error?.code ?? error?.type?.split(":").at(-1),
        submission_id: error?.submission_id,
      });
    } finally {
      reload(voided);
      setPending(false);
    }
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <DialogContent
        aria-describedby={kind === "send" ? undefined : "assessment-description"}
        className="min-w-0 grid-cols-1 gap-4 p-5"
        onCloseAutoFocus={(event) => {
          if (!destination.current) return;
          event.preventDefault();
          focusExisting(destination.current);
        }}
        data-testid="assessment-dialog"
      >
        <DialogTitle>{t(`assessments.staff.${kind}`)}</DialogTitle>
        {url ? (
          <SharedLink url={url} close={close} />
        ) : (
          <form
            className="grid gap-4"
            onSubmit={(event) => {
              event.preventDefault();
              void submit();
            }}
          >
            {kind !== "send" && (
              <DialogDescription id="assessment-description">
                {t(`assessments.staff.confirm.${kind}`)}
              </DialogDescription>
            )}
            {kind === "send" && <SendFields manage={manage} input={input} update={setInput} />}
            {kind === "void" && (
              <Choice
                id="assessment-reason"
                label={t("assessments.staff.reason")}
                placeholder={t("assessments.staff.reason")}
                value={reason ?? ""}
                onChange={(id) => setReason(id as VoidReason)}
                options={reasons.map((id) => ({ id, label: t(`assessments.staff.reasons.${id}`) }))}
              />
            )}
            {(kind === "send" || (kind === "resend" && action.item.status === "invited")) && (
              <div className="grid gap-2">
                <Label htmlFor="assessment-expiry">{t("assessments.staff.expiry")}</Label>
                <Input
                  type="number"
                  id="assessment-expiry"
                  data-testid="assessment-expiry"
                  min={1}
                  max={30}
                  value={input.expires_in_days ?? ""}
                  onChange={(event) =>
                    setInput({ ...input, expires_in_days: event.target.value ? Number(event.target.value) : undefined })
                  }
                />
              </div>
            )}
            {problem && (
              <div role="alert" className="grid gap-2">
                <p>{t(`assessments.staff.error.${errorKey(problem)}`)}</p>
                {problem.code === "assessment-already-sent" && problem.submission_id && (
                  <Button
                    type="button"
                    variant="link"
                    data-testid="assessment-existing"
                    onClick={() => {
                      destination.current = problem.submission_id;
                      close();
                    }}
                  >
                    {t("assessments.staff.error.existing")}
                  </Button>
                )}
              </div>
            )}
            <div className="flex flex-wrap justify-end gap-2">
              <Button type="button" variant="outline" onClick={close} data-testid="assessment-back">
                {t("assessments.staff.back")}
              </Button>
              <Button
                type="submit"
                data-testid="assessment-confirm"
                variant={kind === "void" || kind === "cancel" ? "destructive" : "default"}
                disabled={
                  pending ||
                  (kind === "send" && !input.template_id) ||
                  (kind === "void" && !reason) ||
                  (input.passing_score != null && !input.advance_to_stage_id)
                }
              >
                {t(`assessments.staff.${kind}`)}
              </Button>
            </div>
          </form>
        )}
      </DialogContent>
    </Dialog>
  );
}
