import { useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Textarea } from "@/components/ui/textarea";
import { isApiError } from "@/lib/api-client";
import { pipelineKey, type Stage } from "@/lib/pipeline/api";
import { jobTemplateQuery, putTemplate, type TemplateAttributeInput, templateQuery } from "@/lib/pipeline/scorecards";

import { scorecardError, stageName } from "./labels";

const MAX_ATTRIBUTES = 20;
type Draft = { key: string; value: TemplateAttributeInput };

const draftOf = (value: TemplateAttributeInput): Draft => ({ key: value.id ?? crypto.randomUUID(), value });

/** The scorecard template of one stage: its attributes, or a copy of the job's template (spec §5.5). */
export function ScorecardTemplateEditor({
  unit,
  job,
  stage,
  close,
}: {
  unit: string;
  job: string;
  stage: Stage;
  close: () => void;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const existing = useQuery({
    ...templateQuery(unit, job, stage.id),
    retry: (count, error) => !(isApiError(error) && error.status === 404) && count < 2,
  });
  const [drafts, setDrafts] = useState<Draft[]>();
  const [copying, setCopying] = useState(false);
  const jobTemplate = useQuery(jobTemplateQuery(unit, job, copying));
  const loaded =
    existing.isSuccess || (existing.isError && isApiError(existing.error) && existing.error.status === 404);
  const rows =
    drafts ??
    (existing.isSuccess
      ? existing.data.attributes.map(({ criterion_id, ...rest }) => draftOf({ ...rest, criterion_id }))
      : []);
  const valid = rows.length > 0 && rows.every(({ value }) => value.name.trim());
  const mutation = useMutation({
    mutationFn: () =>
      putTemplate(
        unit,
        job,
        stage.id,
        rows.map(({ value }) => ({ ...value, name: value.name.trim(), description: value.description?.trim() ?? "" })),
      ),
    onSuccess: async () => {
      await client.invalidateQueries({ queryKey: pipelineKey(unit) });
      close();
    },
  });
  function change(key: string, patch: Partial<TemplateAttributeInput>) {
    setDrafts(rows.map((draft) => (draft.key === key ? { key, value: { ...draft.value, ...patch } } : draft)));
  }
  async function copyFromJob() {
    setCopying(true);
    const result = await jobTemplate.refetch();
    const attributes = result.data?.attributes;
    if (attributes) {
      setDrafts(
        attributes
          .slice(0, MAX_ATTRIBUTES)
          .map(({ name, description, criterion_id }) =>
            draftOf({ name, description, criterion_id: criterion_id ?? null }),
          ),
      );
    }
  }
  const busy = mutation.isPending;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) close();
      }}
    >
      <DialogContent
        className="top-[50%] max-h-[calc(100dvh-2rem)] -translate-y-1/2 overflow-y-auto"
        data-testid="scorecard-template-dialog"
      >
        <form
          className="grid min-w-0 gap-4 p-6"
          onSubmit={(event) => {
            event.preventDefault();
            if (!busy && valid) mutation.mutate();
          }}
        >
          <DialogTitle className="font-display">{t("pipeline.scorecards.template.title")}</DialogTitle>
          <DialogDescription>
            {t("pipeline.scorecards.template.description", { stage: stageName(t, stage) })}
          </DialogDescription>
          {existing.isPending && <p className="text-muted-foreground text-sm">{t("pipeline.loading")}</p>}
          {existing.isError && !loaded && (
            <p role="alert" className="text-destructive text-sm">
              {scorecardError(t, existing.error)}
            </p>
          )}
          {loaded && (
            <>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="w-fit"
                disabled={busy || jobTemplate.isFetching}
                data-testid="scorecard-template-copy"
                onClick={() => void copyFromJob()}
              >
                {t("pipeline.scorecards.template.copy")}
              </Button>
              {copying && jobTemplate.isSuccess && jobTemplate.data.attributes.length === 0 && (
                <p className="text-muted-foreground text-sm" data-testid="scorecard-template-copy-empty">
                  {t("pipeline.scorecards.template.copyEmpty")}
                </p>
              )}
              {jobTemplate.isError && (
                <p role="alert" className="text-destructive text-sm">
                  {scorecardError(t, jobTemplate.error)}
                </p>
              )}
              {rows.map(({ key, value }, index) => (
                <fieldset
                  key={key}
                  disabled={busy}
                  className="grid min-w-0 gap-2 rounded-md border p-3"
                  data-testid={`scorecard-template-attribute-${index}`}
                >
                  <Label htmlFor={`scorecard-template-name-${key}`}>{t("pipeline.scorecards.template.name")}</Label>
                  <Input
                    id={`scorecard-template-name-${key}`}
                    data-testid={`scorecard-template-name-${index}`}
                    value={value.name}
                    maxLength={120}
                    required
                    onChange={(event) => change(key, { name: event.target.value })}
                  />
                  <Label htmlFor={`scorecard-template-description-${key}`}>
                    {t("pipeline.scorecards.template.attributeDescription")}
                  </Label>
                  <Textarea
                    id={`scorecard-template-description-${key}`}
                    data-testid={`scorecard-template-description-${index}`}
                    value={value.description ?? ""}
                    maxLength={500}
                    onChange={(event) => change(key, { description: event.target.value })}
                  />
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    className="w-fit"
                    data-testid={`scorecard-template-remove-${index}`}
                    onClick={() => setDrafts(rows.filter((draft) => draft.key !== key))}
                  >
                    {t("pipeline.scorecards.template.remove")}
                  </Button>
                </fieldset>
              ))}
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="w-fit"
                disabled={busy || rows.length >= MAX_ATTRIBUTES}
                data-testid="scorecard-template-add"
                onClick={() => setDrafts([...rows, draftOf({ name: "", description: "" })])}
              >
                {t("pipeline.scorecards.template.add")}
              </Button>
            </>
          )}
          {mutation.error && (
            <p role="alert" className="text-destructive text-sm" data-testid="scorecard-template-error">
              {scorecardError(t, mutation.error)}
            </p>
          )}
          <div className="flex justify-end gap-2">
            <Button type="button" variant="outline" disabled={busy} onClick={close}>
              {t("pipeline.cancel")}
            </Button>
            <Button type="submit" disabled={busy || !loaded || !valid} data-testid="scorecard-template-save">
              {t("pipeline.save")}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
