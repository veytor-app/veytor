import { useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Label } from "@/components/ui/label";
import { isApiError } from "@/lib/api-client";
import { businessUnitMembersQueryOptions } from "@/lib/business-units";
import { pipelineKey } from "@/lib/pipeline/api";
import {
  type PanelMember,
  type StageScorecards,
  scorecardsKey,
  scorecardsQuery,
  setPanel,
} from "@/lib/pipeline/scorecards";

import { scorecardError } from "./labels";
import { PanelList, ScorecardSheet } from "./scorecard-sheet";

/**
 * The scorecards of an application, stage by stage (spec §7.7): the panel with its statuses, the
 * scorecard drawer, and, for people who manage applications, the panel editor. A user who may not
 * read them (`403`, `404`) sees nothing.
 */
export function ApplicationScorecardsSection({
  unit,
  applicationId,
  canManage,
  stageName,
}: {
  unit: string;
  applicationId: string;
  canManage: boolean;
  stageName: (stage: string) => string;
}) {
  const { t } = useTranslation();
  const scorecards = useQuery({
    ...scorecardsQuery(unit, applicationId),
    retry: (count, error) => !(isApiError(error) && [403, 404].includes(error.status)) && count < 2,
  });
  const [open, setOpen] = useState<string>();
  const [editing, setEditing] = useState<StageScorecards>();
  if (scorecards.isPending || scorecards.isError || scorecards.data.stages.length === 0) return null;
  return (
    <div data-testid="application-scorecards">
      <h3 className="font-display mb-2 text-sm font-semibold">{t("pipeline.scorecards.stagesTitle")}</h3>
      <ul className="space-y-3">
        {scorecards.data.stages.map((entry) => (
          <li
            key={entry.stage_id}
            className="bg-card space-y-3 rounded-md border p-3"
            data-testid={`application-scorecards-${entry.stage_id}`}
          >
            <h4 className="text-sm font-semibold break-words">
              <bdi {...USER_CONTENT}>{stageName(entry.stage_id)}</bdi>
            </h4>
            <PanelList panel={entry.panel} />
            <div className="flex flex-wrap gap-2">
              <Button
                variant="outline"
                size="sm"
                data-testid={`scorecard-open-${entry.stage_id}`}
                onClick={() => setOpen(entry.stage_id)}
              >
                {t("pipeline.scorecards.open")}
              </Button>
              {canManage && (
                <Button
                  variant="outline"
                  size="sm"
                  data-testid={`panel-edit-${entry.stage_id}`}
                  onClick={() => setEditing(entry)}
                >
                  {t("pipeline.scorecards.editPanel")}
                </Button>
              )}
            </div>
          </li>
        ))}
      </ul>
      {open && (
        <ScorecardSheet
          unit={unit}
          applicationId={applicationId}
          stageId={open}
          stageLabel={stageName(open)}
          close={() => setOpen(undefined)}
        />
      )}
      {editing && (
        <PanelEditor
          unit={unit}
          applicationId={applicationId}
          stageId={editing.stage_id}
          stageLabel={stageName(editing.stage_id)}
          panel={editing.panel}
          close={() => setEditing(undefined)}
        />
      )}
    </div>
  );
}

function PanelEditor({
  unit,
  applicationId,
  stageId,
  stageLabel,
  panel,
  close,
}: {
  unit: string;
  applicationId: string;
  stageId: string;
  stageLabel: string;
  panel: PanelMember[];
  close: () => void;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const members = useQuery(businessUnitMembersQueryOptions(unit));
  const submitted = new Set(panel.filter(({ status }) => status === "submitted").map(({ user }) => user.id));
  const [selected, setSelected] = useState(() => new Set(panel.map(({ user }) => user.id)));
  const eligible = members.data?.filter(({ access }) => access !== "client_reviewer");
  const mutation = useMutation({
    mutationFn: () => setPanel(unit, applicationId, stageId, [...selected]),
    onSuccess: async () => {
      await client.invalidateQueries({ queryKey: scorecardsKey(unit, applicationId) });
      void client.invalidateQueries({ queryKey: pipelineKey(unit), refetchType: "inactive" });
      close();
    },
    onError: (error) => {
      if (isApiError(error) && error.status === 409) {
        void client.invalidateQueries({ queryKey: scorecardsKey(unit, applicationId) });
      }
    },
  });
  const toggle = (id: string, checked: boolean) =>
    setSelected((previous) => {
      const next = new Set(previous);
      if (checked) next.add(id);
      else next.delete(id);
      return next;
    });
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !mutation.isPending) close();
      }}
    >
      <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto" data-testid="panel-editor-dialog">
        <form
          className="grid gap-4 p-6"
          onSubmit={(event) => {
            event.preventDefault();
            if (!mutation.isPending) mutation.mutate();
          }}
        >
          <DialogTitle className="font-display">{t("pipeline.scorecards.editPanel")}</DialogTitle>
          <DialogDescription>{t("pipeline.scorecards.panelDescription", { stage: stageLabel })}</DialogDescription>
          {members.isPending && <p className="text-muted-foreground text-sm">{t("pipeline.loading")}</p>}
          {members.isError && (
            <p role="alert" className="text-destructive text-sm">
              {t("pipeline.error.generic")}
            </p>
          )}
          <ul className="max-h-72 space-y-1 overflow-y-auto">
            {eligible?.map(({ user_id, display_name }) => (
              <li key={user_id} className="flex items-center gap-2 py-1">
                <Checkbox
                  id={`panel-member-${user_id}`}
                  data-testid={`panel-member-${user_id}`}
                  checked={selected.has(user_id)}
                  disabled={submitted.has(user_id) || mutation.isPending}
                  onCheckedChange={(checked) => toggle(user_id, checked === true)}
                />
                <Label htmlFor={`panel-member-${user_id}`} className="min-w-0 break-words">
                  <bdi {...USER_CONTENT}>{display_name ?? user_id}</bdi>
                  {submitted.has(user_id) && (
                    <span className="text-muted-foreground text-xs">
                      {" "}
                      · {t("pipeline.scorecards.status.submitted")}
                    </span>
                  )}
                </Label>
              </li>
            ))}
          </ul>
          {mutation.error && (
            <p role="alert" className="text-destructive text-sm" data-testid="panel-editor-error">
              {scorecardError(t, mutation.error)}
            </p>
          )}
          <div className="flex justify-end gap-2">
            <Button type="button" variant="outline" disabled={mutation.isPending} onClick={close}>
              {t("pipeline.cancel")}
            </Button>
            <Button type="submit" disabled={mutation.isPending || members.isPending} data-testid="panel-editor-save">
              {t("pipeline.save")}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
