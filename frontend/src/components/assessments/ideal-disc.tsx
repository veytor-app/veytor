import { useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { EditorSection } from "@/components/jobs/form-controls";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { apiClient, isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { type DiscVector, normalize } from "@/lib/disc";
import { invalidateJob, JOBS_QUERY_KEY, type Job, jobQueryOptions } from "@/lib/jobs/api";
import { bindToIdentity } from "@/lib/session";

import { axes, DiscRadarChart } from "./disc-radar-chart";

const endpoint = "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile";

export function IdealDisc({ unit, job, editable }: { unit: string; job: Job; editable: boolean }) {
  const { t } = useTranslation();
  const cache = useQueryClient();
  // Only explicit invalidation makes this observer stale. A failed read leaves it stale.
  const current = useQuery({ ...jobQueryOptions(unit, job.id), staleTime: Infinity });
  const stored = job.ideal_disc_vector;
  const [draft, setDraft] = useState<Record<keyof DiscVector, string> | null>(null);
  const weights = draft && { d: Number(draft.d), i: Number(draft.i), s: Number(draft.s), c: Number(draft.c) };
  const preview = weights && normalize([weights.d, weights.i, weights.s, weights.c]);
  const mutation = useMutation({
    mutationFn: async (body: DiscVector | null) => {
      const sameIdentity = bindToIdentity();
      const params = { path: { business_unit_id: unit, job_id: job.id } };
      let saved = null;
      try {
        if (body) saved = await apiClient.PUT(endpoint, { params, body });
        else await apiClient.DELETE(endpoint, { params });
      } catch (error) {
        if (isWriteOutcomeUnknown(error)) sameIdentity(() => invalidateJob(cache, unit, job.id));
        throw error;
      }
      const { queryKey } = jobQueryOptions(unit, job.id);
      await sameIdentity(() => cache.cancelQueries({ queryKey }));
      sameIdentity(() =>
        cache.setQueryData<Job>(queryKey, (current) => current && { ...current, ideal_disc_vector: saved }),
      );
      sameIdentity(() => cache.invalidateQueries({ queryKey: [...JOBS_QUERY_KEY, unit, "list"] }));
    },
    onSuccess: () => setDraft(null),
    onError: (error) => {
      if (isWriteOutcomeUnknown(error)) setDraft(null);
    },
  });
  const unconfirmed = mutation.isError && isWriteOutcomeUnknown(mutation.error);
  const awaitingRead = unconfirmed && current.isStale;
  const editing = editable && draft;
  const vector = editing ? preview : stored;
  return (
    <EditorSection
      testId="ideal-disc"
      title={t("assessments.ideal")}
      actions={
        editable &&
        !editing && (
          <Button
            variant="outline"
            data-testid="ideal-disc-edit"
            disabled={awaitingRead}
            onClick={() => {
              mutation.reset();
              setDraft({
                d: String(stored?.d ?? 1),
                i: String(stored?.i ?? 1),
                s: String(stored?.s ?? 1),
                c: String(stored?.c ?? 1),
              });
            }}
          >
            {t("assessments.edit")}
          </Button>
        )
      }
    >
      {editing && (
        <form
          className="grid max-w-xl gap-4"
          onSubmit={(event) => {
            event.preventDefault();
            if (weights && preview && !mutation.isPending) mutation.mutate(weights);
          }}
        >
          <p>{t("assessments.weights")}</p>
          <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
            {axes.map((axis) => (
              <div key={axis} className="grid gap-2">
                <Label htmlFor={`ideal-${axis}`}>{axis.toUpperCase()}</Label>
                <Input
                  id={`ideal-${axis}`}
                  data-testid={`ideal-disc-${axis}`}
                  type="number"
                  min={0}
                  max={10000}
                  required
                  value={editing[axis]}
                  disabled={mutation.isPending}
                  onChange={(event) => setDraft({ ...editing, [axis]: event.target.value })}
                />
              </div>
            ))}
          </div>
          {!preview && (
            <p role="alert" className="text-destructive">
              {t("assessments.weights")}
            </p>
          )}
          <div className="flex flex-wrap gap-2">
            <Button type="submit" data-testid="ideal-disc-save" disabled={!preview || mutation.isPending}>
              {t("assessments.save")}
            </Button>
            <Button
              type="button"
              variant="outline"
              data-testid="ideal-disc-cancel"
              disabled={mutation.isPending}
              onClick={() => {
                mutation.reset();
                setDraft(null);
              }}
            >
              {t("assessments.cancel")}
            </Button>
            {stored && (
              <Button
                type="button"
                variant="outline"
                data-testid="ideal-disc-clear"
                disabled={mutation.isPending}
                onClick={() => mutation.mutate(null)}
              >
                {t("assessments.clear")}
              </Button>
            )}
          </div>
        </form>
      )}
      {mutation.isError && (
        <p role="alert" className="text-destructive" data-testid="ideal-disc-error">
          {t(
            unconfirmed
              ? "assessments.profileUnconfirmed"
              : isApiError(mutation.error) && mutation.error.status === 409
                ? "assessments.closed"
                : "assessments.failed",
          )}
        </p>
      )}
      {awaitingRead && current.isError && (
        <Button
          variant="outline"
          data-testid="ideal-disc-retry"
          disabled={current.isFetching}
          onClick={() => void current.refetch()}
        >
          {t("assessments.retry")}
        </Button>
      )}
      {!awaitingRead &&
        (vector ? (
          <DiscRadarChart profiles={[{ label: t(editing ? "assessments.preview" : "assessments.saved"), vector }]} />
        ) : (
          !editing && <p>{t("assessments.unset")}</p>
        ))}
    </EditorSection>
  );
}
