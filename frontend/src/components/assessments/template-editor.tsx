import { useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { apiClient, isApiError } from "@/lib/api-client";
import { INSTRUMENT_V1 } from "@/lib/disc";
import { JOB_LANGUAGES } from "@/lib/jobs/api";
import { bindToIdentity } from "@/lib/session";

import {
  Feedback,
  type Issue,
  type Issues,
  newQuestion,
  type Question,
  QuestionFields,
  TextField,
} from "./template-fields";
import { endpoint, kinds, type Template } from "./templates";

type Draft = Pick<Template, "kind" | "title" | "language" | "instructions" | "time_limit_minutes" | "questions">;
function byField(items: Issue[]): Issues {
  const result: Issues = {};
  for (const item of items) {
    const group = result[item.pointer] ?? [];
    group.push(item);
    result[item.pointer] = group;
  }
  return result;
}

function findings(template?: Template): Issue[] {
  return template?.compliance.findings.map((item) => ({ ...item, message: "" })) ?? [];
}

export function TemplateEditor({
  unit,
  initial,
  canManage,
  onClose,
}: {
  unit: string;
  initial: Template | undefined;
  canManage: boolean;
  onClose: () => void;
}) {
  const { t, i18n } = useTranslation();
  const cache = useQueryClient();
  const [saved, setSaved] = useState(initial);
  const [draft, setDraft] = useState<Draft>(
    () =>
      initial ?? {
        title: "",
        kind: "questionnaire",
        instructions: "",
        language: i18n.language === "pt-BR" ? "pt-BR" : "en-US",
        time_limit_minutes: null,
        questions: [newQuestion()],
      },
  );
  const [issues, setIssues] = useState<Issues>(() => byField(findings(initial)));
  const [confirm, setConfirm] = useState(false);
  const readOnly = !canManage || !!saved?.archived_at;
  const mutation = useMutation({
    mutationFn: async (action: "save" | "archive") => {
      const sameIdentity = bindToIdentity();
      const path = { business_unit_id: unit };
      const { kind, title, instructions, language, questions, time_limit_minutes } = draft;
      const body = { title, instructions, language, questions, time_limit_minutes };
      const result = !saved
        ? await apiClient.POST(endpoint, { params: { path }, body: { kind, ...body } })
        : action === "archive"
          ? await apiClient.POST("/v1/business-units/{business_unit_id}/assessment-templates/{template_id}/archive", {
              params: { path: { ...path, template_id: saved.id } },
            })
          : await apiClient.PATCH("/v1/business-units/{business_unit_id}/assessment-templates/{template_id}", {
              params: { path: { ...path, template_id: saved.id } },
              body,
            });
      sameIdentity(() => cache.invalidateQueries({ queryKey: ["assessment-templates", unit] }));
      return result;
    },
    onSuccess: (result) => {
      setSaved(result);
      setDraft(result);
      setIssues(byField(findings(result)));
      setConfirm(false);
      if (!result.compliance.findings.length) onClose();
    },
    onError: (error) => {
      if (isApiError(error) && error.errors) setIssues(byField(error.errors));
    },
  });
  const update = (patch: Partial<Draft>) => {
    setDraft({ ...draft, ...patch });
    setIssues({});
    mutation.reset();
  };
  const { questions, kind } = draft;
  const changeQuestions = (next: Question[]) => update({ questions: next });
  return (
    <Sheet
      open
      onOpenChange={(open) => {
        if (!open && !mutation.isPending) onClose();
      }}
    >
      <SheetContent
        className="w-full overflow-y-auto sm:max-w-xl"
        closeLabel={t("assessments.close")}
        closeTestId="template-close"
      >
        <SheetHeader>
          <SheetTitle>{t(saved ? "assessments.details" : "assessments.create")}</SheetTitle>
          <SheetDescription>{t("assessments.note")}</SheetDescription>
        </SheetHeader>
        <form
          className="grid min-w-0 gap-4 px-4 pb-4"
          data-testid="template-editor"
          onSubmit={(event) => {
            event.preventDefault();
            if (!readOnly && !mutation.isPending && !confirm) mutation.mutate("save");
          }}
        >
          <fieldset disabled={readOnly || mutation.isPending || confirm} className="grid min-w-0 gap-4">
            <Label htmlFor="template-kind">{t("assessments.kind")}</Label>
            <Select
              value={kind}
              disabled={!!saved || readOnly || mutation.isPending || confirm}
              onValueChange={(value) => {
                const next = kinds.find((item) => item === value);
                if (next)
                  update({
                    kind: next,
                    questions: next === "disc" ? [] : questions.length ? questions : [newQuestion()],
                  });
              }}
            >
              <SelectTrigger id="template-kind" data-testid="template-kind">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {kinds.map((item) => (
                  <SelectItem key={item} value={item} data-testid={`template-kind-${item}`}>
                    {t(`assessments.kinds.${item}`)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            <TextField
              name="template-title"
              label={t("assessments.title")}
              value={draft.title}
              change={(title) => update({ title })}
              issues={issues["/title"]}
            />
            <Label htmlFor="template-language">{t("assessments.language")}</Label>
            <Select
              value={draft.language}
              disabled={readOnly || mutation.isPending || confirm}
              onValueChange={(language) => {
                if (language === "en-US" || language === "pt-BR") update({ language });
              }}
            >
              <SelectTrigger id="template-language" data-testid="template-language">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {JOB_LANGUAGES.map((item) => (
                  <SelectItem key={item} value={item} data-testid={`template-language-${item}`}>
                    {t(`assessments.languages.${item}`)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            <TextField
              multiline
              name="template-instructions"
              label={t("assessments.instructions")}
              value={draft.instructions}
              change={(instructions) => update({ instructions })}
              issues={issues["/instructions"]}
            />
            <Label htmlFor="template-minutes">
              {t(kind === "technical" ? "assessments.requiredMinutes" : "assessments.minutes")}
            </Label>
            <Input
              id="template-minutes"
              data-testid="template-minutes"
              type="number"
              min={1}
              max={240}
              required={kind === "technical"}
              value={draft.time_limit_minutes ?? ""}
              onChange={(event) => update({ time_limit_minutes: event.target.valueAsNumber || null })}
            />
            <Feedback issues={issues["/time_limit_minutes"]} />
            {kind === "disc" ? (
              <ol className="grid gap-3" data-testid="disc-instrument">
                {INSTRUMENT_V1.blocks.map((block, index) => (
                  <li key={block.id} className="border-t pt-3">
                    <h3 className="font-medium">{t("assessments.block", { number: index + 1 })}</h3>
                    <ul>
                      {block.statements.map((statement) => (
                        <li key={statement.id}>
                          {t(`assessments.disc.v1.${statement.id}`, { defaultValue: statement.id })}
                        </li>
                      ))}
                    </ul>
                  </li>
                ))}
              </ol>
            ) : (
              <>
                {questions.map((question, index) => (
                  <QuestionFields
                    key={question.id}
                    question={question}
                    index={index}
                    disabled={readOnly || mutation.isPending || confirm}
                    count={questions.length}
                    questionnaire={kind === "questionnaire"}
                    issues={issues}
                    change={(next) => changeQuestions(questions.map((item) => (item === question ? next : item)))}
                    remove={() => changeQuestions(questions.filter((item) => item !== question))}
                    move={(step) => {
                      const next = [...questions];
                      next.splice(index, 1);
                      next.splice(index + step, 0, question);
                      changeQuestions(next);
                    }}
                  />
                ))}
                {questions.length < 100 && (
                  <Button
                    type="button"
                    variant="outline"
                    data-testid="template-add-question"
                    onClick={() => changeQuestions([...questions, newQuestion()])}
                  >
                    {t("assessments.addQuestion")}
                  </Button>
                )}
              </>
            )}
            <Feedback issues={issues["/questions"]} />
          </fieldset>
          {mutation.isError && (
            <p role="alert" className="text-destructive" data-testid="template-error">
              {t("assessments.failed")}
            </p>
          )}
          {mutation.isSuccess && <p role="status">{t("assessments.saved")}</p>}
          {!readOnly && (
            <div className="flex flex-wrap gap-2">
              {confirm ? (
                <>
                  <p className="w-full">{t("assessments.confirmArchive")}</p>
                  <Button
                    type="button"
                    variant="outline"
                    data-testid="template-cancel-archive"
                    disabled={mutation.isPending}
                    onClick={() => setConfirm(false)}
                  >
                    {t("assessments.cancel")}
                  </Button>
                  <Button
                    type="button"
                    variant="destructive"
                    data-testid="template-confirm-archive"
                    disabled={mutation.isPending}
                    onClick={() => mutation.mutate("archive")}
                  >
                    {t("assessments.archive")}
                  </Button>
                </>
              ) : (
                <>
                  {saved && (
                    <Button
                      type="button"
                      variant="outline"
                      data-testid="template-archive"
                      disabled={mutation.isPending}
                      onClick={() => setConfirm(true)}
                    >
                      {t("assessments.archive")}
                    </Button>
                  )}
                  <Button type="submit" data-testid="template-save" disabled={mutation.isPending}>
                    {t("assessments.save")}
                  </Button>
                </>
              )}
            </div>
          )}
        </form>
      </SheetContent>
    </Sheet>
  );
}
