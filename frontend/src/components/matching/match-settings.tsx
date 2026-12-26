import { Fragment, useLayoutEffect, useRef, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { isApiError } from "@/lib/api-client";
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import { WEIGHT_TOTAL } from "@/lib/jobs/weights";
import {
  hasActiveComponent,
  type JobMatchSettings,
  MATCH_SETTINGS_CHANGED,
  type MatchSettings,
  type MatchWeights,
  matchSettingsKey,
  matchSettingsScope,
  normalizeMatchWeights,
  RECENCY_WINDOW,
  sameScoring,
  saveMatchSettings,
  weightsTotal,
} from "@/lib/match-ranking";
import { WEIGHT_KEYS } from "@/lib/matching-fit";
import { assertOnline, isNotSent } from "@/lib/not-sent";
import { pipelineKey } from "@/lib/pipeline/api";

import { CandidateVisibilitySetting } from "./candidate-visibility-setting";

const NO_LEVEL = "none";

export function MatchSettingsPanel({
  unit,
  job,
  stored,
  draft,
  onDraft,
  level,
  onLevel,
  onSaved,
  canManage,
}: {
  unit: string;
  job: string;
  stored: JobMatchSettings;
  /** The edited weights, or `null` while they are the stored ones. */
  draft: MatchWeights | null;
  onDraft: (weights: MatchWeights | null) => void;
  /** The chosen seniority level, or `undefined` while it is the stored one. */
  level: MatchSettings["seniority_level"] | undefined;
  onLevel: (level: MatchSettings["seniority_level"] | undefined) => void;
  onSaved: () => void;
  canManage: boolean;
}) {
  const { t, i18n } = useTranslation();
  const client = useQueryClient();
  const [recency, setRecency] = useState<string | null>(null);
  const weights = draft ?? stored.weights;
  const total = weightsTotal(weights);
  const window = Number(recency ?? stored.recency_window_months);
  const windowValid = Number.isInteger(window) && window >= RECENCY_WINDOW.min && window <= RECENCY_WINDOW.max;
  const seniority = level === undefined ? stored.seniority_level : level;
  const active = hasActiveComponent(weights, seniority);
  // The preview reads the saved level, so a level chosen here shows in the order only once saved.
  const previewBlocked = active && draft !== null && !hasActiveComponent(weights, stored.seniority_level);
  const changed = draft !== null || recency !== null || level !== undefined;
  const current: MatchSettings = { weights, recency_window_months: window, seniority_level: seniority };
  /** The settings the open edit started from, or was last shown to have moved to. */
  const base = useRef<JobMatchSettings | null>(null);
  const [movedOn, setMovedOn] = useState(false);
  /** The saves whose answers were lost, until a read shows which one was stored, if any. */
  const [lost, setLost] = useState<{ sent: MatchSettings[]; error: unknown } | null>(null);
  const [confirmed, setConfirmed] = useState(false);
  const clearEdit = () => {
    base.current = null;
    onDraft(null);
    setRecency(null);
    onLevel(undefined);
    setMovedOn(false);
    setLost(null);
  };
  const save = useMutation({
    // Offline, a save fails and says so, instead of waiting and being sent later.
    networkMode: "always",
    scope: matchSettingsScope(job),
    mutationFn: (body: MatchSettings) => {
      assertOnline(lost?.error);
      // Never a version the person was not shown: a newer one reaches `base` only with the notice.
      return saveMatchSettings(unit, job, { ...body, expected_version: base.current?.version ?? stored.version });
    },
    onMutate: () => setConfirmed(false),
    onSuccess: async (saved) => {
      client.setQueryData<JobMatchSettings>(matchSettingsKey(unit, job), (previous) =>
        previous ? { ...previous, ...saved } : previous,
      );
      onSaved();
      // The ranking and the board's cards follow the re-score.
      await client.invalidateQueries({ queryKey: pipelineKey(unit) });
      clearEdit();
    },
    onError: async (error, sent) => {
      // A `408` can follow a save that was stored, as in the visibility save.
      const unknown = isCandidateWriteOutcomeUnknown(error) || (isApiError(error) && error.status === 408);
      const refused = isApiError(error) && error.type === MATCH_SETTINGS_CHANGED;
      // Offline after a lost answer, the same error is thrown again and nothing left: the earlier send stays.
      // A refusal keeps it too: it says nothing about the earlier save, which only a read can settle.
      if (unknown && error !== lost?.error) setLost({ sent: [...(lost?.sent ?? []), sent], error });
      if (unknown || refused || lost)
        await client.refetchQueries({ queryKey: matchSettingsKey(unit, job), exact: true });
    },
  });

  const conflict = isApiError(save.error) && save.error.type === MATCH_SETTINGS_CHANGED;

  // Before the paint, so that the notice, the merged values and the version to send change at once.
  // A pending save waits: its own write must not read as somebody else's.
  useLayoutEffect(() => {
    if (save.isPending) return;
    if (!changed) {
      base.current = null;
      if (movedOn) setMovedOn(false);
      if (lost) setLost(null);
      // The failure was about the edit that is gone.
      if (save.isError) save.reset();
      return;
    }
    if (confirmed) setConfirmed(false);
    // With more than one lost save, only a newer version can show which one was stored.
    const stuck = lost && lost.sent.length > 1 && base.current?.version === stored.version;
    if (!stuck && lost?.sent.some((sent) => sameScoring(stored, sent))) {
      base.current = stored;
      // A later save keeps its failure: one refused, or one lost and not stored, which names a version
      // that the server can no longer accept.
      const latest = lost.sent.at(-1);
      if (conflict || (save.error === lost.error && latest && sameScoring(stored, latest))) save.reset();
      setLost(null);
      setMovedOn(false);
      // The stored save re-scored the ranking, also when a newer edit is open.
      onSaved();
      void client.invalidateQueries({ queryKey: pipelineKey(unit) });
      if (sameScoring(stored, current)) {
        clearEdit();
        setConfirmed(true);
      }
      return;
    }
    const from = base.current;
    base.current = stored;
    if (!from || from.version === stored.version) return;
    setMovedOn(true);
    // The stored values are not the lost ones, so that save says nothing about them any more.
    if (lost) setLost(null);
    // A field put back to what the edit started from was not edited: it takes the stored value.
    if (recency !== null && Number(recency) === from.recency_window_months) setRecency(null);
    if (level === from.seniority_level) onLevel(undefined);
    if (draft) {
      const merged = { ...draft };
      for (const key of WEIGHT_KEYS) if (draft[key] === from.weights[key]) merged[key] = stored.weights[key];
      if (WEIGHT_KEYS.some((key) => merged[key] !== draft[key])) onDraft(merged);
    }
  });
  const failure = isNotSent(save.error)
    ? "errors.notSent"
    : lost && (conflict || save.error === lost.error)
      ? "jobs.matching.settings.saveUnconfirmed"
      : "jobs.matching.settings.saveFailed";
  const decimal = new Intl.NumberFormat(i18n.language, { minimumFractionDigits: 2 });

  return (
    <section
      aria-labelledby="match-settings-title"
      data-testid="match-settings"
      className="bg-card flex flex-col gap-4 self-start rounded-md border p-4"
    >
      <h2 id="match-settings-title" className="font-display text-base font-semibold tracking-tight">
        {t("jobs.matching.settings.title")}
      </h2>
      {canManage ? null : (
        <p className="text-muted-foreground text-sm" data-testid="match-settings-read-only">
          {t("jobs.matching.settings.readOnly")}
        </p>
      )}
      {WEIGHT_KEYS.map((key) => (
        <div key={key} className="flex flex-col gap-1">
          <div className="flex items-baseline justify-between gap-2">
            <Label htmlFor={`match-weight-${key}`}>{t(`jobs.matching.components.${key}`)}</Label>
            <output className="font-mono text-xs tabular-nums" data-testid={`match-weight-${key}-value`}>
              {weights[key]}
            </output>
          </div>
          <input
            id={`match-weight-${key}`}
            type="range"
            min={0}
            max={WEIGHT_TOTAL}
            step={1}
            value={weights[key]}
            disabled={!canManage || save.isPending}
            onChange={(event) => onDraft({ ...weights, [key]: Number(event.target.value) })}
            className="accent-primary w-full"
            data-testid={`match-weight-${key}`}
          />
        </div>
      ))}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="text-sm" role="status">
          {t("jobs.matching.settings.total")}{" "}
          <span className="font-mono text-xs tabular-nums" data-testid="match-weight-total">
            {total}
          </span>
        </p>
        {canManage ? (
          <Button
            size="sm"
            variant="outline"
            disabled={total === WEIGHT_TOTAL || save.isPending}
            onClick={() => onDraft(normalizeMatchWeights(weights))}
            data-testid="match-weight-normalize"
          >
            {t("jobs.matching.settings.normalize")}
          </Button>
        ) : null}
      </div>
      {total !== WEIGHT_TOTAL ? (
        <p className="text-muted-foreground text-xs" data-testid="match-preview-normalized">
          {t("jobs.matching.settings.previewNormalized", {
            weights: WEIGHT_KEYS.map((key) => normalizeMatchWeights(weights)[key]).join(" / "),
          })}
        </p>
      ) : null}
      {active ? null : (
        <p role="alert" className="text-destructive text-xs" data-testid="match-no-active-component">
          {t("jobs.matching.settings.noActiveComponent")}
        </p>
      )}
      {previewBlocked ? (
        <p role="status" className="text-muted-foreground text-xs" data-testid="match-preview-needs-level">
          {t("jobs.matching.settings.previewNeedsSavedLevel")}
        </p>
      ) : null}
      <div className="flex flex-col gap-1">
        <Label htmlFor="match-recency">{t("jobs.matching.settings.recency")}</Label>
        <Input
          id="match-recency"
          type="number"
          min={RECENCY_WINDOW.min}
          max={RECENCY_WINDOW.max}
          value={recency ?? String(stored.recency_window_months)}
          disabled={!canManage || save.isPending}
          aria-invalid={!windowValid}
          onChange={(event) => setRecency(event.target.value)}
          className="font-mono tabular-nums"
          data-testid="match-recency"
        />
        {windowValid ? null : (
          <p role="alert" className="text-destructive text-xs" data-testid="match-recency-error">
            {t("jobs.matching.settings.recencyRange", RECENCY_WINDOW)}
          </p>
        )}
      </div>
      <div className="flex flex-col gap-1">
        <Label htmlFor="match-seniority">{t("jobs.matching.settings.seniority")}</Label>
        <Select
          value={seniority ?? NO_LEVEL}
          disabled={!canManage || save.isPending}
          onValueChange={(value) =>
            onLevel(stored.seniority_levels.find((entry) => entry.level === value)?.level ?? null)
          }
        >
          <SelectTrigger id="match-seniority" className="w-full" data-testid="match-seniority">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value={NO_LEVEL} data-testid="match-seniority-none">
              {t("jobs.matching.levels.none")}
            </SelectItem>
            {stored.seniority_levels.map((entry) => (
              <SelectItem key={entry.level} value={entry.level} data-testid={`match-seniority-${entry.level}`}>
                {t(`jobs.matching.levels.${entry.level}`)}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>
      {changed && movedOn ? (
        <div role="alert" className="bg-muted rounded-md border p-3 text-sm" data-testid="match-settings-moved">
          <p>{t("jobs.matching.settings.movedOn")}</p>
          <dl className="mt-2 grid grid-cols-[1fr_auto] gap-x-3 gap-y-1 text-xs">
            {WEIGHT_KEYS.map((key) => (
              <Fragment key={key}>
                <dt>{t(`jobs.matching.components.${key}`)}</dt>
                <dd className="text-right font-mono tabular-nums" data-testid={`match-moved-${key}`}>
                  {stored.weights[key]}
                </dd>
              </Fragment>
            ))}
            <dt>{t("jobs.matching.settings.recency")}</dt>
            <dd className="text-right font-mono tabular-nums" data-testid="match-moved-recency">
              {stored.recency_window_months}
            </dd>
            <dt>{t("jobs.matching.settings.seniority")}</dt>
            <dd className="text-right" data-testid="match-moved-seniority">
              {t(`jobs.matching.levels.${stored.seniority_level ?? NO_LEVEL}`)}
            </dd>
          </dl>
        </div>
      ) : null}
      {save.isError && !(conflict && movedOn) ? (
        <p role="alert" className="text-destructive text-sm" data-testid="match-settings-error">
          {t(failure)}
        </p>
      ) : null}
      {(save.isSuccess || confirmed) && !changed ? (
        <p role="status" className="text-muted-foreground text-sm" data-testid="match-settings-saved">
          {t("jobs.matching.settings.saved")}
        </p>
      ) : null}
      {canManage ? (
        <div className="flex gap-2">
          <Button
            size="sm"
            disabled={!changed || !active || total !== WEIGHT_TOTAL || !windowValid || save.isPending}
            onClick={() => save.mutate(current)}
            data-testid="match-settings-save"
          >
            {t("jobs.matching.settings.save")}
          </Button>
          <Button
            size="sm"
            variant="ghost"
            disabled={!changed || save.isPending}
            onClick={clearEdit}
            data-testid="match-settings-reset"
          >
            {t("jobs.matching.settings.reset")}
          </Button>
        </div>
      ) : null}
      <CandidateVisibilitySetting
        unit={unit}
        job={job}
        visible={stored.candidate_explanation_visible}
        canManage={canManage}
      />
      <details className="border-t pt-3 text-sm" data-testid="match-score-help">
        <summary className="cursor-pointer font-medium" data-testid="match-score-help-toggle">
          {t("jobs.matching.help.title")}
        </summary>
        <div className="text-muted-foreground mt-2 flex flex-col gap-2">
          <p>{t("jobs.matching.help.formula")}</p>
          <p>{t("jobs.matching.help.recency")}</p>
          <p>
            {t("jobs.matching.help.similarity", {
              floor: decimal.format(stored.similarity.floor),
              ceiling: decimal.format(stored.similarity.ceiling),
            })}
          </p>
          <p>{t("jobs.matching.help.seniority")}</p>
          <table className="w-full text-xs" data-testid="match-seniority-table">
            <thead>
              <tr className="border-b text-left">
                <th scope="col" className="py-1 font-medium">
                  {t("jobs.matching.help.level")}
                </th>
                <th scope="col" className="py-1 text-right font-medium">
                  {t("jobs.matching.help.minYears")}
                </th>
              </tr>
            </thead>
            <tbody>
              {stored.seniority_levels.map((entry) => (
                <tr key={entry.level} className="border-b last:border-0">
                  <td className="py-1">{t(`jobs.matching.levels.${entry.level}`)}</td>
                  <td className="py-1 text-right font-mono tabular-nums">{entry.min_years}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </details>
    </section>
  );
}
