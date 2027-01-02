import { useState } from "react";

import { onlineManager, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { activeTemplates } from "@/components/assessments/staff-api";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { NotFoundContent } from "@/components/shell/not-found-page";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { isApiError } from "@/lib/api-client";
import { assertOnline, isNotSent } from "@/lib/not-sent";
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
import { isAutomationConflict, pipelineError, stageName } from "./labels";
import { ScorecardTemplateEditor } from "./scorecard-template-editor";

type StageEditorMode = { mode: "add" } | { mode: "rename" | "reorder" | "archive"; stage: Stage };
type Editor = StageEditorMode | { mode: "automation"; stage: Stage } | { mode: "template"; stage: Stage };
type StageCreate = { name: string; after: string | null; requestKey: string };
type StageWrite = StageCreate | { id: string; update: StageUpdate } | { archive: string };
const FIRST = "first";

function readStageCreate(key: string): StageCreate | undefined {
  try {
    const stored = sessionStorage.getItem(key);
    if (!stored) return undefined;
    const value: Partial<StageCreate> | null = JSON.parse(stored);
    if (
      value &&
      typeof value.name === "string" &&
      (typeof value.after === "string" || value.after === null) &&
      typeof value.requestKey === "string"
    ) {
      return { name: value.name, after: value.after, requestKey: value.requestKey };
    }
  } catch {
    // A new create still has to persist its request before the POST.
  }
}

export function StageSettingsPage({ job }: { job: string }) {
  const { unit } = useActiveBusinessUnit();
  const me = useMe();
  const actor = me?.user?.id ?? me?.api_key?.id;
  if (!unit || !me || !actor) return null;
  const createKey = `veytor.pipeline.stage-create.${me.organization.id}.${actor}.${unit.id}.${job}`;
  return <UnitStageSettings key={createKey} unit={unit.id} job={job} createKey={createKey} />;
}

function UnitStageSettings({ unit, job, createKey }: { unit: string; job: string; createKey: string }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [editor, setEditor] = useState<Editor | null>(null);
  const [createAttempt, setCreateAttempt] = useState<StageCreate>();
  const [editorVersion, setEditorVersion] = useState(0);
  const [reloading, setReloading] = useState(false);
  const [reloadFailed, setReloadFailed] = useState(false);
  const stages = useQuery(stagesQuery(unit, job));
  const me = useMe();
  const canConfigure =
    editor?.mode === "automation" &&
    editor.stage.category === "active" &&
    hasUnitPermission(me, unit, "assessments.manage");
  const templates = useQuery({
    ...activeTemplates(unit, `${me?.organization.id}:${me?.user?.id ?? me?.api_key?.id}`),
    enabled: canConfigure,
  });
  function clearCreate(write: StageCreate) {
    if (readStageCreate(createKey)?.requestKey === write.requestKey) sessionStorage.removeItem(createKey);
    setCreateAttempt(undefined);
  }

  const mutation = useMutation({
    mutationFn: async (write: StageWrite) => {
      assertOnline();
      if ("archive" in write) await archiveStage(unit, job, write.archive);
      else if ("update" in write) await updateStage(unit, job, write.id, write.update);
      else await createStage(unit, job, write.name, write.after, write.requestKey);
    },
    onMutate: (write) => {
      if ("requestKey" in write && onlineManager.isOnline()) {
        // Save before sending so a reload or navigation cannot turn a retry into a new create.
        sessionStorage.setItem(createKey, JSON.stringify(write));
        setCreateAttempt(write);
      }
      return bindToIdentity();
    },
    onSuccess: async (_data, write, identity) => {
      identity(() => {
        if ("requestKey" in write) clearCreate(write);
      });
      await identity(() => client.invalidateQueries({ queryKey: pipelineKey(unit) }));
      identity(() => setEditor(null));
    },
    onError: (error, write, identity) => {
      if ("requestKey" in write && isApiError(error) && (error.status === 409 || error.status === 422)) {
        identity?.(() => clearCreate(write));
      }
    },
  });

  async function reloadAutomations(stage: Stage) {
    const identity = bindToIdentity();
    setReloading(true);
    setReloadFailed(false);
    try {
      const latest = await stages.refetch({ throwOnError: true });
      const current = latest.data?.items.find(({ id, archived_at }) => id === stage.id && !archived_at);
      identity(() => {
        if (!current) {
          setReloadFailed(true);
          return;
        }
        mutation.reset();
        setEditor({ mode: "automation", stage: current });
        setEditorVersion((version) => version + 1);
      });
    } catch {
      identity(() => setReloadFailed(true));
    } finally {
      identity(() => setReloading(false));
    }
  }

  function open(next: Editor) {
    if (next.mode === "add") setCreateAttempt(readStageCreate(createKey));
    mutation.reset();
    setReloadFailed(false);
    setEditor(next);
  }
  function close() {
    if (!mutation.isPending && !reloading) setEditor(null);
  }
  const items = stages.data?.items ?? [];
  const active = items.filter((stage) => stage.category === "active" && stage.archived_at === null);
  const error = !mutation.error
    ? undefined
    : isNotSent(mutation.error)
      ? t("errors.notSent")
      : pipelineError(t, mutation.error);
  const automationConflict = isAutomationConflict(mutation.error);
  return (
    <div data-testid="pipeline-settings" className="max-w-4xl">
      <PageHeader title={t("pipeline.settings.title")} description={t("pipeline.settings.description")} />
      <div className="mb-4 flex flex-wrap gap-2">
        <Button asChild variant="outline" size="sm">
          <Link to="/jobs/$jobId/pipeline" params={{ jobId: job }} search={{}} data-testid="pipeline-settings-back">
            {t("pipeline.settings.back")}
          </Link>
        </Button>
        {stages.data && (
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
      {stages.data && (
        <ol className="bg-card divide-y shadow-card rounded-xl border">
          {items.map((stage) => (
            <li
              key={stage.id}
              data-testid={`pipeline-stage-${stage.id}`}
              className="flex flex-wrap items-center justify-between gap-3 p-3"
            >
              <div className="min-w-0">
                <h2 className="font-display text-xl font-bold break-words">
                  <bdi {...USER_CONTENT}>{stageName(t, stage)}</bdi>
                </h2>
                <p className="text-muted-foreground text-xs">
                  {stage.archived_at
                    ? t("pipeline.settings.archived")
                    : [
                        t("pipeline.settings.automationCount", { count: stage.entry_automations.length }),
                        t(
                          stage.has_scorecard_template
                            ? "pipeline.scorecards.template.has"
                            : "pipeline.scorecards.template.none",
                        ),
                      ].join(" · ")}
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
                  <Button
                    variant="ghost"
                    size="sm"
                    data-testid={`pipeline-stage-template-${stage.id}`}
                    onClick={() => open({ mode: "template", stage })}
                  >
                    {t("pipeline.scorecards.template.open")}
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
          key={editorVersion}
          unit={unit}
          stage={editor.stage}
          assessment={
            canConfigure && templates.data
              ? {
                  templates: templates.data,
                  currentStageId: editor.stage.id,
                  stages: items.map((stage) => ({ ...stage, label: stageName(t, stage) })),
                }
              : undefined
          }
          assessmentStatus={
            !canConfigure || templates.data ? undefined : templates.isError ? (
              <QueryError
                error={templates.error}
                testId="assessment-templates-error"
                message={t("assessments.staff.templatesError")}
                retryLabel={t("assessments.staff.retry")}
                onRetry={() => void templates.refetch()}
              />
            ) : (
              <QueryLoading testId="assessment-templates-loading" label={t("assessments.staff.loading")} />
            )
          }
          busy={mutation.isPending || reloading}
          error={error}
          reload={automationConflict ? () => void reloadAutomations(editor.stage) : undefined}
          reloadFailed={reloadFailed}
          close={close}
          save={(automations) =>
            mutation.mutate({
              id: editor.stage.id,
              update: { entry_automations: automations, expected_entry_automations: editor.stage.entry_automations },
            })
          }
        />
      )}
      {editor?.mode === "template" && (
        <ScorecardTemplateEditor unit={unit} job={job} stage={editor.stage} close={close} />
      )}
      {editor && editor.mode !== "automation" && editor.mode !== "template" && (
        <StageEditor
          editor={editor}
          active={active}
          pendingCreate={editor.mode === "add" ? createAttempt : undefined}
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
  pendingCreate,
  busy,
  error,
  close,
  save,
}: {
  editor: StageEditorMode;
  active: Stage[];
  pendingCreate: StageCreate | undefined;
  busy: boolean;
  error: string | undefined;
  close: () => void;
  save: (write: StageWrite) => void;
}) {
  const { t } = useTranslation();
  const stage = "stage" in editor ? editor.stage : undefined;
  const index = active.findIndex(({ id }) => id === stage?.id);
  const previous = index > 0 ? active[index - 1]?.id : undefined;
  const [name, setName] = useState(pendingCreate?.name ?? stage?.name ?? "");
  const [after, setAfter] = useState(
    pendingCreate ? (pendingCreate.after ?? FIRST) : ((editor.mode === "add" ? active.at(-1)?.id : previous) ?? FIRST),
  );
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
            if (editor.mode === "add" && name.trim()) {
              save(pendingCreate ?? { name: name.trim(), after: destination, requestKey: crypto.randomUUID() });
            }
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
                disabled={busy || !!pendingCreate}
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
              <Select value={after} onValueChange={setAfter} disabled={busy || !!pendingCreate}>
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
          {(error || (pendingCreate && !busy)) && (
            <p role="alert" data-testid="pipeline-stage-error" className="text-destructive text-sm">
              {pendingCreate ? t("pipeline.error.stageCreateUncertain") : error}
            </p>
          )}
          <div className="flex justify-end gap-2">
            <Button type="button" variant="outline" onClick={close} disabled={busy} data-testid="pipeline-stage-cancel">
              {t("pipeline.cancel")}
            </Button>
            <Button
              type="submit"
              variant={editor.mode === "archive" ? "outline" : "default"}
              className={
                editor.mode === "archive"
                  ? "text-destructive hover:bg-background hover:text-destructive dark:hover:bg-background hover:underline"
                  : undefined
              }
              disabled={
                busy || ((editor.mode === "add" || (editor.mode === "rename" && !stage?.default_key)) && !name.trim())
              }
              data-testid="pipeline-stage-save"
            >
              {editor.mode === "archive"
                ? t("pipeline.settings.archive")
                : pendingCreate && !busy
                  ? t("pipeline.retry")
                  : t("pipeline.save")}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
