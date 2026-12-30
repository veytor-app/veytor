import { useState } from "react";

import { useQuery } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import type { Manage } from "@/components/assessments/contract";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { businessUnitMembersQueryOptions } from "@/lib/business-units";
import type { Automation, Stage } from "@/lib/pipeline/api";

import {
  type AssessmentAutomation,
  AssessmentAutomationFields,
  type SavedAssessmentAutomation,
  validAssessmentAutomation,
} from "./assessment-automation";
import { stageName } from "./labels";

const EMAIL = "send_candidate_email";
const USERS = "notify_users";
const placeholderNames = ["candidate_name", "job_title", "company_name"] as const;

type Draft = Automation | AssessmentAutomation;
type Options = Pick<Manage, "templates" | "stages" | "currentStageId">;
type EditorContract =
  | { stage: Stage; assessment?: never; save: (automations: Automation[]) => void }
  | {
      stage: Omit<Stage, "entry_automations"> & {
        entry_automations: (Stage["entry_automations"][number] | SavedAssessmentAutomation)[];
      };
      assessment: Options;
      save: (automations: Draft[]) => void;
    };

function blank(type: Draft["type"]): Draft {
  if (type === "send_assessment") return { type, template_id: "", expires_in_days: 7 };
  return type === EMAIL ? { type, subject: "", body: "" } : { type, user_ids: [] };
}

export function AutomationEditor({
  unit,
  stage,
  assessment,
  busy,
  error,
  reload,
  reloadFailed,
  close,
  save,
}: {
  unit: string;
  busy: boolean;
  error: string | undefined;
  reload: (() => void) | undefined;
  reloadFailed: boolean;
  close: () => void;
} & EditorContract) {
  const { t } = useTranslation();
  const [drafts, setDrafts] = useState<{ key: string; value: Draft }[]>(() =>
    stage.entry_automations.map((value) => ({ key: value.id, value })),
  );
  const members = useQuery({
    ...businessUnitMembersQueryOptions(unit),
    enabled: drafts.some(({ value }) => value.type === USERS),
  });
  const recipients = members.data?.filter(
    ({ access }) => access === "organization" || access === "recruiter" || access === "hiring_manager",
  );
  const hasAssessment = drafts.some(({ value }) => value.type === "send_assessment");
  const valid = drafts.every(({ value }) => {
    if (value.type === "send_assessment") return assessment && validAssessmentAutomation(value, assessment);
    return value.type === EMAIL ? Boolean(value.subject.trim() && value.body.trim()) : value.user_ids.length > 0;
  });
  function change(key: string, value: Draft) {
    setDrafts((previous) => previous.map((draft) => (draft.key === key ? { key, value } : draft)));
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <DialogContent
        className="top-[50%] max-h-[calc(100dvh-2rem)] -translate-y-1/2 overflow-y-auto"
        data-testid="pipeline-automation-dialog"
      >
        <form
          className="grid min-w-0 gap-4 p-6"
          onSubmit={(event) => {
            event.preventDefault();
            if (busy || reload || !valid) return;
            const values = drafts.map(({ value }) => value);
            if (assessment) save(values);
            else if (values.every((value) => value.type !== "send_assessment")) save(values);
          }}
        >
          <DialogTitle className="font-display">{t("pipeline.settings.automations")}</DialogTitle>
          <DialogDescription>
            {t("pipeline.settings.automationDescription", { stage: stageName(t, stage) })}
          </DialogDescription>
          {drafts.length === 0 && (
            <p className="text-muted-foreground text-sm">{t("pipeline.settings.noAutomations")}</p>
          )}
          {drafts.map(({ key, value }, index) => (
            <fieldset
              key={key}
              disabled={busy}
              className="grid min-w-0 gap-3 rounded-md border p-3"
              data-testid={`pipeline-automation-${index}`}
            >
              <div className="flex flex-wrap items-end justify-between gap-2">
                <div className="grid min-w-0 gap-1">
                  <Label htmlFor={`pipeline-automation-type-${key}`}>{t("pipeline.settings.type")}</Label>
                  <Select
                    value={value.type}
                    onValueChange={(type) => {
                      if (
                        type === EMAIL ||
                        type === USERS ||
                        (type === "send_assessment" && assessment && !hasAssessment)
                      ) {
                        change(key, { ...blank(type), ...(value.id ? { id: value.id } : {}) });
                      }
                    }}
                  >
                    <SelectTrigger
                      id={`pipeline-automation-type-${key}`}
                      data-testid={`pipeline-automation-type-${index}`}
                    >
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent position="popper">
                      <SelectItem value={EMAIL} data-testid={`pipeline-automation-email-${index}`}>
                        {t("pipeline.settings.emailCandidate")}
                      </SelectItem>
                      <SelectItem value={USERS} data-testid={`pipeline-automation-users-${index}`}>
                        {t("pipeline.settings.notifyUsers")}
                      </SelectItem>
                      {assessment && (
                        <SelectItem
                          value="send_assessment"
                          disabled={hasAssessment && value.type !== "send_assessment"}
                          data-testid={`pipeline-automation-assessment-${index}`}
                        >
                          {t("assessments.staff.send")}
                        </SelectItem>
                      )}
                    </SelectContent>
                  </Select>
                </div>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  data-testid={`pipeline-automation-remove-${index}`}
                  onClick={() => setDrafts((previous) => previous.filter((draft) => draft.key !== key))}
                >
                  {t("pipeline.settings.removeAutomation")}
                </Button>
              </div>
              {value.type === "send_assessment" ? (
                assessment && (
                  <AssessmentAutomationFields
                    value={value}
                    options={assessment}
                    change={(draft) => change(key, draft)}
                  />
                )
              ) : value.type === EMAIL ? (
                <>
                  <Label htmlFor={`pipeline-subject-${key}`}>{t("pipeline.settings.subject")}</Label>
                  <Input
                    id={`pipeline-subject-${key}`}
                    data-testid={`pipeline-automation-subject-${index}`}
                    maxLength={200}
                    required
                    value={value.subject}
                    onChange={(event) => change(key, { ...value, subject: event.target.value })}
                  />
                  <Label htmlFor={`pipeline-body-${key}`}>{t("pipeline.settings.body")}</Label>
                  <Textarea
                    id={`pipeline-body-${key}`}
                    data-testid={`pipeline-automation-body-${index}`}
                    maxLength={5000}
                    required
                    value={value.body}
                    onChange={(event) => change(key, { ...value, body: event.target.value })}
                  />
                  <div className="text-muted-foreground text-xs">
                    {t("pipeline.settings.placeholders")}
                    <ul className="mt-1 flex flex-wrap gap-2">
                      {placeholderNames.map((name) => (
                        <li key={name}>
                          <code className="font-mono">{`{{${name}}}`}</code>
                        </li>
                      ))}
                    </ul>
                  </div>
                </>
              ) : value.type === USERS ? (
                <>
                  <fieldset className="grid gap-2">
                    <legend className="pb-2 text-sm font-medium">{t("pipeline.settings.recipients")}</legend>
                    {members.isPending && (
                      <p role="status" className="text-sm">
                        {t("pipeline.loading")}
                      </p>
                    )}
                    {members.isError && (
                      <Button
                        type="button"
                        variant="outline"
                        size="sm"
                        data-testid="pipeline-members-retry"
                        onClick={() => void members.refetch()}
                      >
                        {t("pipeline.settings.retryMembers")}
                      </Button>
                    )}
                    {recipients?.length === 0 && (
                      <p className="text-muted-foreground text-sm">{t("pipeline.settings.noRecipients")}</p>
                    )}
                    {recipients?.map((member) => (
                      <Label key={member.user_id} className="font-normal">
                        <Checkbox
                          checked={value.user_ids.includes(member.user_id)}
                          disabled={!value.user_ids.includes(member.user_id) && value.user_ids.length >= 20}
                          data-testid={`pipeline-automation-recipient-${index}-${member.user_id}`}
                          onCheckedChange={(checked) =>
                            change(key, {
                              ...value,
                              user_ids:
                                checked === true
                                  ? [...value.user_ids, member.user_id]
                                  : value.user_ids.filter((id) => id !== member.user_id),
                            })
                          }
                        />
                        <bdi {...USER_CONTENT}>
                          {member.display_name ?? member.email ?? t("pipeline.settings.unnamedMember")}
                        </bdi>
                      </Label>
                    ))}
                    {recipients &&
                      value.user_ids
                        .filter((id) => !recipients.some((member) => member.user_id === id))
                        .map((id) => (
                          <Label key={id} className="font-normal">
                            <Checkbox
                              checked
                              data-testid={`pipeline-automation-stale-recipient-${index}-${id}`}
                              onCheckedChange={() =>
                                change(key, { ...value, user_ids: value.user_ids.filter((item) => item !== id) })
                              }
                            />
                            {t("pipeline.settings.unavailableRecipient")}
                          </Label>
                        ))}
                  </fieldset>
                  <Label htmlFor={`pipeline-message-${key}`}>{t("pipeline.settings.message")}</Label>
                  <Textarea
                    id={`pipeline-message-${key}`}
                    data-testid={`pipeline-automation-message-${index}`}
                    maxLength={1000}
                    value={value.message ?? ""}
                    onChange={(event) => change(key, { ...value, message: event.target.value })}
                  />
                </>
              ) : null}
            </fieldset>
          ))}
          {error && (
            <p role="alert" data-testid="pipeline-stage-error" className="text-destructive text-sm">
              {error}
              {reloadFailed && <span> {t("pipeline.error.automationReloadFailed")}</span>}
            </p>
          )}
          <div className="flex flex-wrap justify-end gap-2">
            {reload && (
              <Button
                type="button"
                variant="outline"
                onClick={reload}
                disabled={busy}
                data-testid="pipeline-automation-reload"
              >
                {t("pipeline.settings.reloadAutomations")}
              </Button>
            )}
            <Button
              type="button"
              variant="outline"
              disabled={busy || drafts.length >= 5}
              data-testid="pipeline-automation-add"
              onClick={() => setDrafts((previous) => [...previous, { key: crypto.randomUUID(), value: blank(EMAIL) }])}
            >
              {t("pipeline.settings.addAutomation")}
            </Button>
            <Button
              type="button"
              variant="outline"
              disabled={busy}
              data-testid="pipeline-automation-cancel"
              onClick={close}
            >
              {t("pipeline.cancel")}
            </Button>
            <Button type="submit" disabled={busy || !!reload || !valid} data-testid="pipeline-automation-save">
              {t("pipeline.save")}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
