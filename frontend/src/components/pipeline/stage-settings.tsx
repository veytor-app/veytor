import { useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { NotFoundContent } from "@/components/shell/not-found-page";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { isApiError } from "@/lib/api-client";
import {
  archiveStage,
  createStage,
  pipelineKey,
  type Stage,
  type StageUpdate,
  stagesQuery,
  updateStage,
} from "@/lib/pipeline/api";
import { bindToIdentity } from "@/lib/session";

import { AutomationEditor } from "./automation-editor";
import { pipelineError, stageName } from "./labels";

type StageEditorMode = { mode: "add" } | { mode: "rename" | "reorder" | "archive"; stage: Stage };
type Editor = StageEditorMode | { mode: "automation"; stage: Stage };
type StageWrite = { name: string; after: string | null } | { id: string; update: StageUpdate } | { archive: string };
const FIRST = "first";

export function StageSettingsPage({ job }: { job: string }) {
  const { unit } = useActiveBusinessUnit();
  return unit ? <UnitStageSettings key={`${unit.id}:${job}`} unit={unit.id} job={job} /> : null;
}

function UnitStageSettings({ unit, job }: { unit: string; job: string }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [editor, setEditor] = useState<Editor | null>(null);
  const stages = useQuery(stagesQuery(unit, job));
  const mutation = useMutation({
    mutationFn: async (write: StageWrite) => {
      const identity = bindToIdentity();
      if ("archive" in write) await archiveStage(unit, job, write.archive);
      else if ("update" in write) await updateStage(unit, job, write.id, write.update);
      else await createStage(unit, job, write.name, write.after);
      await identity(() => client.invalidateQueries({ queryKey: pipelineKey(unit) }));
      return identity;
    },
    onSuccess: (identity) => {
      identity(() => setEditor(null));
    },
  });
  function open(next: Editor) {
    mutation.reset();
    setEditor(next);
  }
  function close() {
    if (!mutation.isPending) setEditor(null);
  }
  const items = stages.data?.items ?? [];
  const active = items.filter((stage) => stage.category === "active" && stage.archived_at === null);
  const error = mutation.error ? pipelineError(t, mutation.error) : undefined;
  return (
    <div data-testid="pipeline-settings" className="max-w-4xl">
      <PageHeader title={t("pipeline.settings.title")} description={t("pipeline.settings.description")} />
      <div className="mb-4 flex flex-wrap gap-2">
        <Button asChild variant="outline" size="sm">
          <Link to="/jobs/$jobId/pipeline" params={{ jobId: job }} search={{}} data-testid="pipeline-settings-back">
            {t("pipeline.settings.back")}
          </Link>
        </Button>
        {stages.isSuccess && (
          <Button size="sm" data-testid="pipeline-stage-add" onClick={() => open({ mode: "add" })}>
            {t("pipeline.settings.add")}
          </Button>
        )}
      </div>
      {stages.isPending && <QueryLoading testId="pipeline-settings-loading" label={t("pipeline.loading")} />}
      {stages.isError &&
        (isApiError(stages.error) && stages.error.status === 404 ? (
          <NotFoundContent />
        ) : (
          <QueryError
            error={stages.error}
            testId="pipeline-settings-error"
            message={pipelineError(t, stages.error)}
            retryLabel={t("pipeline.retry")}
            onRetry={() => void stages.refetch()}
          />
        ))}
      {stages.isSuccess && (
        <ol className="bg-card divide-y rounded-md border">
          {items.map((stage) => (
            <li
              key={stage.id}
              data-testid={`pipeline-stage-${stage.id}`}
              className="flex flex-wrap items-center justify-between gap-3 p-3"
            >
              <div className="min-w-0">
                <h2 className="font-display text-sm font-semibold break-words">
                  <bdi {...USER_CONTENT}>{stageName(t, stage)}</bdi>
                </h2>
                <p className="text-muted-foreground text-xs">
                  {stage.archived_at
                    ? t("pipeline.settings.archived")
                    : t("pipeline.settings.automationCount", { count: stage.entry_automations.length })}
                </p>
              </div>
              {!stage.archived_at && (
                <div className="flex flex-wrap gap-1">
                  <Button
                    variant="ghost"
                    size="sm"
                    data-testid={`pipeline-stage-rename-${stage.id}`}
                    onClick={() => open({ mode: "rename", stage })}
                  >
                    {t("pipeline.settings.rename")}
                  </Button>
                  {stage.category === "active" && (
                    <Button
                      variant="ghost"
                      size="sm"
                      data-testid={`pipeline-stage-reorder-${stage.id}`}
                      onClick={() => open({ mode: "reorder", stage })}
                    >
                      {t("pipeline.settings.reorder")}
                    </Button>
                  )}
                  <Button
                    variant="ghost"
                    size="sm"
                    data-testid={`pipeline-stage-automation-${stage.id}`}
                    onClick={() => open({ mode: "automation", stage })}
                  >
                    {t("pipeline.settings.automations")}
                  </Button>
                  {stage.category === "active" && (
                    <Button
                      variant="ghost"
                      size="sm"
                      data-testid={`pipeline-stage-archive-${stage.id}`}
                      onClick={() => open({ mode: "archive", stage })}
                    >
                      {t("pipeline.settings.archive")}
                    </Button>
                  )}
                </div>
              )}
            </li>
          ))}
        </ol>
      )}
      {editor?.mode === "automation" && (
        <AutomationEditor
          unit={unit}
          stage={editor.stage}
          busy={mutation.isPending}
          error={error}
          close={close}
          save={(automations) => mutation.mutate({ id: editor.stage.id, update: { entry_automations: automations } })}
        />
      )}
      {editor && editor.mode !== "automation" && (
        <StageEditor
          editor={editor}
          active={active}
          busy={mutation.isPending}
          error={error}
          close={close}
          save={mutation.mutate}
        />
      )}
    </div>
  );
}

function StageEditor({
  editor,
  active,
  busy,
  error,
  close,
  save,
}: {
  editor: StageEditorMode;
  active: Stage[];
  busy: boolean;
  error: string | undefined;
  close: () => void;
  save: (write: StageWrite) => void;
}) {
  const { t } = useTranslation();
  const stage = "stage" in editor ? editor.stage : undefined;
  const index = active.findIndex(({ id }) => id === stage?.id);
  const previous = index > 0 ? active[index - 1]?.id : undefined;
  const [name, setName] = useState(stage?.name ?? "");
  const [after, setAfter] = useState((editor.mode === "add" ? active.at(-1)?.id : previous) ?? FIRST);
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <DialogContent data-testid={`pipeline-stage-${editor.mode}-dialog`}>
        <form
          className="grid gap-4 p-6"
          onSubmit={(event) => {
            event.preventDefault();
            if (busy) return;
            const destination = after === FIRST ? null : after;
            if (editor.mode === "add" && name.trim()) save({ name: name.trim(), after: destination });
            if (stage && editor.mode === "rename") save({ id: stage.id, update: { name: name.trim() || null } });
            if (stage && editor.mode === "reorder") save({ id: stage.id, update: { after_stage_id: destination } });
            if (stage && editor.mode === "archive") save({ archive: stage.id });
          }}
        >
          <DialogTitle className="font-display">{t(`pipeline.settings.${editor.mode}`)}</DialogTitle>
          <DialogDescription>
            {editor.mode === "archive"
              ? t("pipeline.settings.archiveDescription", { stage: stageName(t, stage) })
              : stage
                ? stageName(t, stage)
                : t("pipeline.settings.addDescription")}
          </DialogDescription>
          {(editor.mode === "add" || editor.mode === "rename") && (
            <div className="grid gap-2">
              <Label htmlFor="pipeline-stage-name">{t("pipeline.settings.name")}</Label>
              <Input
                id="pipeline-stage-name"
                data-testid="pipeline-stage-name"
                value={name}
                placeholder={stage?.default_key ? stageName(t, { ...stage, name: null }) : undefined}
                required={!stage?.default_key}
                maxLength={60}
                onChange={(event) => setName(event.target.value)}
              />
              {stage?.default_key && <p className="text-muted-foreground text-xs">{t("pipeline.settings.nameHint")}</p>}
            </div>
          )}
          {(editor.mode === "add" || editor.mode === "reorder") && (
            <div className="grid gap-2">
              <Label htmlFor="pipeline-stage-after">{t("pipeline.settings.position")}</Label>
              <Select value={after} onValueChange={setAfter}>
                <SelectTrigger id="pipeline-stage-after" data-testid="pipeline-stage-after" className="w-full">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent position="popper">
                  <SelectItem value={FIRST} data-testid="pipeline-stage-after-first">
                    {t("pipeline.settings.first")}
                  </SelectItem>
                  {active
                    .filter(({ id }) => id !== stage?.id)
                    .map((item) => (
                      <SelectItem key={item.id} value={item.id} data-testid={`pipeline-stage-after-${item.id}`}>
                        {t("pipeline.settings.after", { stage: stageName(t, item) })}
                      </SelectItem>
                    ))}
                </SelectContent>
              </Select>
            </div>
          )}
          {error && (
            <p role="alert" data-testid="pipeline-stage-error" className="text-destructive text-sm">
              {error}
            </p>
          )}
          <div className="flex justify-end gap-2">
            <Button type="button" variant="outline" onClick={close} disabled={busy} data-testid="pipeline-stage-cancel">
              {t("pipeline.cancel")}
            </Button>
            <Button
              type="submit"
              variant={editor.mode === "archive" ? "outline" : "default"}
              className={editor.mode === "archive" ? "text-destructive hover:text-destructive" : undefined}
              disabled={
                busy || ((editor.mode === "add" || (editor.mode === "rename" && !stage?.default_key)) && !name.trim())
              }
              data-testid="pipeline-stage-save"
            >
              {editor.mode === "archive" ? t("pipeline.settings.archive") : t("pipeline.save")}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
