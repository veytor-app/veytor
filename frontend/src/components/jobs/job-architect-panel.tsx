import { useEffect, useRef, useState } from "react";

import { useMutation } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import type { TFunction } from "i18next";
import { CircleAlert, PenLine } from "lucide-react";
import { useFormContext, useFormState, useWatch } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Label } from "@/components/ui/label";
import { Sheet, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { Textarea } from "@/components/ui/textarea";
import { hasOrgPermission, useMe } from "@/lib/access";
import { isApiError } from "@/lib/api-client";
import {
  AI_NOT_CONFIGURED_TYPE,
  type ArchitectAnswer,
  BUDGET_EXHAUSTED_TYPE,
  type ComplianceFinding,
  draftWithAi,
  MAX_BRIEF_CHARS,
  RATE_LIMITED_TYPE,
} from "@/lib/jobs/api";

import {
  appliedScorecard,
  applyProposal,
  CONTEXT_FIELDS,
  contextKey,
  findingsOf,
  formatBudgetRenewal,
  PROPOSAL_PARTS,
  type ProposalPart,
  unassignedFindings,
} from "./job-architect";
import { characterCount, type JobFormValues } from "./job-form";
import { USER_CONTENT } from "./user-content";

export type JobArchitectPanelProps = {
  businessUnitId: string;
  jobId: string;
  /** Called after the person applied parts: the editor tells them to review and save. */
  onApplied: () => void;
};

/**
 * "Draft with AI" (job requisitions spec §9 S7): a brief in, the proposal out next to the current
 * values with the guardrail's findings, and the parts the person picks go into the editor's form.
 * Nothing is stored before the usual save.
 */
export function JobArchitectPanel({ businessUnitId, jobId, onApplied }: JobArchitectPanelProps) {
  const { t } = useTranslation();
  const { getValues, setValue, formState, control } = useFormContext<JobFormValues>();
  // The Current column and the staleness check read the live form, not a copy taken at generation.
  const live = useWatch({ control }) as JobFormValues;
  const { dirtyFields } = useFormState({ control, name: [...CONTEXT_FIELDS] });
  const contextChanged = CONTEXT_FIELDS.some((field) => dirtyFields[field]);
  const abortRef = useRef<AbortController | null>(null);
  const [open, setOpen] = useState(false);
  const [brief, setBrief] = useState("");
  const [answer, setAnswer] = useState<{ result: ArchitectAnswer; context: string; contextWasUnsaved: boolean } | null>(
    null,
  );
  const [selected, setSelected] = useState<ReadonlySet<ProposalPart>>(new Set(PROPOSAL_PARTS));

  const mutation = useMutation({
    mutationFn: async () => {
      abortRef.current?.abort();
      const controller = new AbortController();
      abortRef.current = controller;
      const result = await draftWithAi(businessUnitId, jobId, brief.trim(), controller.signal);
      // A request that finished as the sheet closed must not store a proposal the person abandoned.
      if (controller.signal.aborted) {
        throw controller.signal.reason;
      }
      return result;
    },
    onSuccess: (result) => {
      setAnswer({ result, context: contextKey(getValues()), contextWasUnsaved: contextChanged });
      setSelected(new Set(PROPOSAL_PARTS));
    },
  });

  const close = () => {
    abortRef.current?.abort();
    abortRef.current = null;
    mutation.reset();
    setOpen(false);
  };
  // Leaving the editor ends a request still in flight.
  useEffect(() => () => abortRef.current?.abort(), []);

  // The API drafted against the saved job: the report is stale when the form's context was unsaved
  // then, or has changed since.
  const stale = answer !== null && (answer.contextWasUnsaved || answer.context !== contextKey(live));

  const briefLength = characterCount(brief.trim());
  const canDraft = briefLength >= 1 && briefLength <= MAX_BRIEF_CHARS && !mutation.isPending;

  const apply = () => {
    if (!answer || stale) {
      return;
    }
    const next = applyProposal(getValues(), answer.result.proposal, selected);
    const options = { shouldDirty: true, shouldValidate: formState.isSubmitted };
    for (const field of ["title", "description", "criteria", "knockout_questions", "attributes"] as const) {
      setValue(field, next[field], options);
    }
    close();
    onApplied();
  };

  return (
    <>
      <Button type="button" variant="outline" onClick={() => setOpen(true)} data-testid="job-architect-open">
        <PenLine size={16} strokeWidth={1.75} aria-hidden="true" />
        {t("jobs.architect.open")}
      </Button>
      <Sheet
        open={open}
        onOpenChange={(next) => {
          if (next) {
            setOpen(true);
          } else {
            close();
          }
        }}
      >
        <SheetContent
          side="right"
          closeLabel={t("jobs.architect.close")}
          className="w-full gap-0 overflow-y-auto sm:max-w-4xl"
          data-testid="job-architect-panel"
        >
          <SheetHeader className="border-b">
            <SheetTitle className="font-display text-lg tracking-tight">{t("jobs.architect.title")}</SheetTitle>
            <SheetDescription>{t("jobs.architect.description")}</SheetDescription>
          </SheetHeader>
          <div className="flex flex-col gap-5 p-4">
            <FieldShell
              testId="job-architect-brief"
              label={t("jobs.architect.brief.label")}
              hint={t("jobs.architect.brief.hint", { max: String(MAX_BRIEF_CHARS) })}
            >
              {(props) => (
                <Textarea
                  {...props}
                  rows={5}
                  value={brief}
                  onChange={(event) => setBrief(event.target.value)}
                  data-testid="field-job-architect-brief"
                  placeholder={t("jobs.architect.brief.placeholder")}
                  {...USER_CONTENT}
                />
              )}
            </FieldShell>
            {contextChanged ? (
              <p
                role="note"
                data-testid="job-architect-unsaved-warning"
                className="bg-muted text-muted-foreground rounded-md border p-3 text-sm"
              >
                {t("jobs.architect.unsavedContext")}
              </p>
            ) : null}
            <div className="flex flex-wrap items-center gap-3">
              <Button
                type="button"
                onClick={() => mutation.mutate()}
                disabled={!canDraft}
                data-testid="job-architect-generate"
              >
                <PenLine size={16} strokeWidth={1.75} aria-hidden="true" />
                {mutation.isPending
                  ? t("jobs.architect.generating")
                  : answer
                    ? t("jobs.architect.regenerate")
                    : t("jobs.architect.generate")}
              </Button>
              <p
                data-testid="job-architect-brief-count"
                className="text-muted-foreground font-mono text-xs tabular-nums"
                data-over={briefLength > MAX_BRIEF_CHARS}
              >
                {t("jobs.architect.brief.count", { current: String(briefLength), max: String(MAX_BRIEF_CHARS) })}
              </p>
            </div>
            <p role="status" className="sr-only" data-testid="job-architect-status">
              {mutation.isPending
                ? t("jobs.architect.generating")
                : answer
                  ? findingsSummary(t, answer.result.compliance.findings.length, answer.result.compliance.blocking)
                  : ""}
            </p>
            {mutation.isError ? <ArchitectError error={mutation.error} onRetry={() => mutation.mutate()} /> : null}
            {answer ? (
              <Proposal
                answer={answer}
                current={live}
                stale={stale}
                selected={selected}
                onToggle={(part, on) =>
                  setSelected((previous) => {
                    const next = new Set(previous);
                    if (on) {
                      next.add(part);
                    } else {
                      next.delete(part);
                    }
                    return next;
                  })
                }
              />
            ) : null}
          </div>
          {answer ? (
            <SheetFooter className="bg-background sticky bottom-0 flex-row flex-wrap justify-end border-t">
              <Button type="button" variant="outline" onClick={close} data-testid="job-architect-cancel">
                {t("jobs.architect.cancel")}
              </Button>
              <Button
                type="button"
                onClick={apply}
                disabled={selected.size === 0 || stale}
                data-testid="job-architect-apply"
              >
                {selected.size === PROPOSAL_PARTS.length
                  ? t("jobs.architect.applyAll")
                  : t("jobs.architect.applySelected", { count: selected.size })}
              </Button>
            </SheetFooter>
          ) : null}
        </SheetContent>
      </Sheet>
    </>
  );
}

/** The translated message of a failed call, with what the person can do next. */
function ArchitectError({ error, onRetry }: { error: unknown; onRetry: () => void }) {
  const { t, i18n } = useTranslation();
  const me = useMe();
  const status = isApiError(error) ? error.status : undefined;
  const alert = "border-destructive/40 flex flex-col gap-2 rounded-md border p-3 text-sm";

  if (isApiError(error) && error.type === AI_NOT_CONFIGURED_TYPE) {
    const canConfigure = hasOrgPermission(me, "llm_credentials.manage");
    return (
      <div role="alert" data-testid="job-architect-error" data-kind="not-configured" className={alert}>
        <p className="text-card-foreground flex items-start gap-2 font-medium">
          <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="text-destructive mt-0.5 shrink-0" />
          {t("jobs.architect.errors.notConfigured")}
        </p>
        {canConfigure ? (
          <Link
            to="/settings/ai"
            className="text-primary w-fit underline underline-offset-4"
            data-testid="job-architect-settings-link"
          >
            {t("jobs.architect.errors.notConfiguredLink")}
          </Link>
        ) : (
          <p className="text-muted-foreground" data-testid="job-architect-ask-admin">
            {t("jobs.architect.errors.notConfiguredAsk")}
          </p>
        )}
      </div>
    );
  }
  if (isApiError(error) && (error.type === RATE_LIMITED_TYPE || error.type === BUDGET_EXHAUSTED_TYPE)) {
    const kind = error.type === BUDGET_EXHAUSTED_TYPE ? "budgetExhausted" : "rateLimited";
    const wait = error.retryAfterSeconds;
    let errorMessage = t(`jobs.architect.errors.${kind}`);
    if (wait !== undefined) {
      errorMessage =
        kind === "budgetExhausted"
          ? t("jobs.architect.errors.budgetExhaustedUntil", {
              moment: formatBudgetRenewal(wait, new Date(), i18n.language),
            })
          : t("jobs.architect.errors.rateLimitedAfter", { count: wait });
    }
    return (
      <div
        role="alert"
        data-testid="job-architect-error"
        data-kind={kind === "budgetExhausted" ? "budget-exhausted" : "rate-limited"}
        className={alert}
      >
        <p className="text-card-foreground flex items-start gap-2 font-medium">
          <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="text-destructive mt-0.5 shrink-0" />
          {errorMessage}
        </p>
      </div>
    );
  }
  return (
    <div
      role="alert"
      data-testid="job-architect-error"
      data-kind={status === 502 ? "upstream" : "failed"}
      className={alert}
    >
      <p className="text-card-foreground flex items-start gap-2 font-medium">
        <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="text-destructive mt-0.5 shrink-0" />
        {status === 502 ? t("jobs.architect.errors.upstream") : t("jobs.architect.errors.failed")}
      </p>
      <Button
        type="button"
        variant="outline"
        size="sm"
        className="w-fit"
        onClick={onRetry}
        data-testid="job-architect-retry"
      >
        {t("jobs.architect.errors.retry")}
      </Button>
    </div>
  );
}

function findingsSummary(t: TFunction, count: number, blocking: boolean): string {
  if (count === 0) {
    return t("jobs.architect.findings.none");
  }
  return blocking ? t("jobs.architect.findings.blocking", { count }) : t("jobs.architect.findings.warnings", { count });
}

function FindingRow({ finding, testId }: { finding: ComplianceFinding; testId: string }) {
  const { t } = useTranslation();
  return (
    <li className="flex flex-wrap items-center gap-2 text-sm" data-testid={testId} data-severity={finding.severity}>
      <Badge variant={finding.severity === "block" ? "destructive" : "outline"}>
        {t(`jobs.architect.findings.severity.${finding.severity}`)}
      </Badge>
      <span className="font-mono text-xs" {...USER_CONTENT}>
        {finding.rule_id}
      </span>
      {finding.excerpt ? (
        <span className="text-muted-foreground" {...USER_CONTENT}>
          “{finding.excerpt}”
        </span>
      ) : null}
      <span className="text-muted-foreground text-xs" {...USER_CONTENT}>
        {finding.legal_reference}
      </span>
    </li>
  );
}

/** Findings outside every part (pay, location): shown on their own, so the count matches the list. */
function UnassignedFindings({ findings }: { findings: ComplianceFinding[] }) {
  const { t } = useTranslation();
  if (findings.length === 0) {
    return null;
  }
  return (
    <div className="flex flex-col gap-2" data-testid="job-architect-general-findings">
      <h4 className="font-display text-card-foreground text-sm font-semibold">
        {t("jobs.architect.findings.general")}
      </h4>
      <ul className="flex flex-col gap-2">
        {findings.map((finding) => (
          <FindingRow
            key={`${finding.pointer}:${finding.rule_id}:${finding.start ?? ""}`}
            finding={finding}
            testId="job-architect-general-finding"
          />
        ))}
      </ul>
    </div>
  );
}

function Proposal({
  answer,
  current,
  stale,
  selected,
  onToggle,
}: {
  answer: { result: ArchitectAnswer };
  current: JobFormValues;
  stale: boolean;
  selected: ReadonlySet<ProposalPart>;
  onToggle: (part: ProposalPart, on: boolean) => void;
}) {
  const { t } = useTranslation();
  const { result } = answer;
  const { findings, blocking } = result.compliance;
  return (
    <section
      aria-labelledby="job-architect-proposal-heading"
      data-testid="job-architect-proposal"
      className="flex flex-col gap-4"
    >
      <h3 id="job-architect-proposal-heading" className="font-display text-card-foreground text-base font-semibold">
        {t("jobs.architect.proposal.title")}
      </h3>
      <p
        role="note"
        data-testid="job-architect-ai-notice"
        className="bg-muted text-muted-foreground rounded-md border p-3 text-sm"
      >
        {t("jobs.architect.proposal.notice")}
      </p>
      {stale ? (
        <p
          role="alert"
          data-testid="job-architect-stale"
          className="border-destructive/40 text-card-foreground rounded-md border p-3 text-sm"
        >
          {t("jobs.architect.stale")}
        </p>
      ) : null}
      <p
        data-testid="job-architect-findings-summary"
        data-blocking={blocking}
        className={blocking ? "text-destructive text-sm font-medium" : "text-muted-foreground text-sm"}
      >
        {findingsSummary(t, findings.length, blocking)}
      </p>
      <UnassignedFindings findings={unassignedFindings(findings)} />
      {PROPOSAL_PARTS.map((part) => (
        <ProposalPartCard
          key={part}
          part={part}
          answer={answer}
          current={current}
          selected={selected}
          checked={selected.has(part)}
          onToggle={(on) => onToggle(part, on)}
        />
      ))}
      <p className="text-muted-foreground font-mono text-xs" data-testid="job-architect-generation">
        {t("jobs.architect.generation", {
          provider: result.generation.provider,
          model: result.generation.model,
        })}
      </p>
    </section>
  );
}

function ProposalPartCard({
  part,
  answer,
  current,
  selected,
  checked,
  onToggle,
}: {
  part: ProposalPart;
  answer: { result: ArchitectAnswer };
  current: JobFormValues;
  selected: ReadonlySet<ProposalPart>;
  checked: boolean;
  onToggle: (on: boolean) => void;
}) {
  const { t } = useTranslation();
  const { proposal, compliance } = answer.result;
  const mustHave = t("jobs.architect.mustHave");
  const linkText = (key: string | null | undefined, names: readonly { id: string; name: string }[]) => {
    const target = key ? names.find((entry) => entry.id === key) : undefined;
    return target ? t("jobs.architect.link", { name: target.name }) : t("jobs.architect.noLink");
  };
  const currentCriteria = current.criteria.map(({ key, name }) => ({ id: key, name }));
  // What the scorecard card would apply, shown even while the part is unticked.
  const preview = appliedScorecard(current, proposal, new Set([...selected, "scorecard"]));
  const { cleared } = appliedScorecard(current, proposal, selected);
  const findings = findingsOf(compliance.findings, part);
  const id = `job-architect-part-${part}`;

  const currentView = (() => {
    switch (part) {
      case "title":
        return <TextValue value={current.title} />;
      case "description":
        return <TextValue value={current.description} />;
      case "criteria":
        return (
          <ItemList
            items={current.criteria.map((criterion) => ({
              text: criterion.name,
              detail: criterion.weight === "" ? undefined : criterion.weight,
              badge: criterion.must_have ? mustHave : undefined,
              note: criterion.description,
            }))}
          />
        );
      case "knockout":
        return <ItemList items={current.knockout_questions.map(({ question }) => ({ text: question }))} />;
      case "scorecard":
        return (
          <ItemList
            items={current.attributes.map((attribute) => ({
              text: attribute.name,
              note: attribute.description,
              sub: linkText(attribute.criterion_key, currentCriteria),
            }))}
          />
        );
    }
  })();
  const proposedView = (() => {
    switch (part) {
      case "title":
        return <TextValue value={proposal.title} />;
      case "description":
        return <TextValue value={proposal.description} />;
      case "criteria":
        return (
          <ItemList
            items={proposal.criteria.map((criterion) => ({
              text: criterion.name,
              detail: String(criterion.weight),
              badge: criterion.must_have ? mustHave : undefined,
              note: criterion.description,
            }))}
          />
        );
      case "knockout":
        return (
          <ItemList
            items={proposal.knockout_questions.map((question) => ({
              text: question.question,
              detail: t(`jobs.disqualifyingAnswers.${question.disqualifying_answer}`),
              detailIsUserContent: false,
            }))}
          />
        );
      case "scorecard":
        return (
          <ItemList
            items={preview.attributes.map((attribute) => ({
              text: attribute.name,
              note: attribute.description,
              sub: linkText(attribute.criterion_key, [
                ...proposal.criteria.map(({ id, name }) => ({ id, name })),
                ...currentCriteria,
              ]),
            }))}
          />
        );
    }
  })();

  return (
    <div data-testid={id} className="bg-card flex flex-col gap-3 rounded-md border p-4">
      <div className="flex flex-wrap items-center gap-3">
        <Checkbox
          id={id}
          checked={checked}
          onCheckedChange={(value) => onToggle(value === true)}
          data-testid={`field-${id}`}
        />
        <Label htmlFor={id} className="font-display text-card-foreground text-sm font-semibold">
          {t(`jobs.architect.parts.${part}`)}
        </Label>
      </div>
      <div className="grid gap-4 md:grid-cols-2">
        <div className="flex min-w-0 flex-col gap-1" data-testid={`${id}-current`}>
          <p className="text-muted-foreground text-xs font-medium uppercase">{t("jobs.architect.current")}</p>
          {currentView}
        </div>
        <div className="flex min-w-0 flex-col gap-1" data-testid={`${id}-proposed`}>
          <p className="text-muted-foreground text-xs font-medium uppercase">{t("jobs.architect.proposed")}</p>
          {proposedView}
        </div>
      </div>
      {cleared.length > 0 && (part === "scorecard" || part === "criteria") ? (
        <p role="note" className="text-muted-foreground text-sm" data-testid={`${id}-cleared-links`}>
          {t("jobs.architect.clearedLinks", { names: cleared.join(", ") })}
        </p>
      ) : null}
      {findings.length > 0 ? (
        <ul className="flex flex-col gap-2 border-t pt-3" data-testid={`${id}-findings`}>
          {findings.map((finding) => (
            <FindingRow
              key={`${finding.pointer}:${finding.rule_id}:${finding.start ?? ""}`}
              finding={finding}
              testId={`${id}-finding`}
            />
          ))}
        </ul>
      ) : null}
    </div>
  );
}

function TextValue({ value }: { value: string }) {
  const { t } = useTranslation();
  return value.trim() === "" ? (
    <p className="text-muted-foreground text-sm">{t("jobs.architect.empty")}</p>
  ) : (
    <p className="text-card-foreground text-sm break-words whitespace-pre-wrap" {...USER_CONTENT}>
      {value}
    </p>
  );
}

function ItemList({
  items,
}: {
  items: {
    text: string;
    detail?: string | undefined;
    detailIsUserContent?: boolean;
    badge?: string | undefined;
    note?: string | undefined;
    sub?: string | undefined;
  }[];
}) {
  const { t } = useTranslation();
  if (items.length === 0) {
    return <p className="text-muted-foreground text-sm">{t("jobs.architect.empty")}</p>;
  }
  return (
    <ol className="flex flex-col gap-1">
      {items.map((item, index) => (
        // The list is a snapshot that never reorders.
        // biome-ignore lint/suspicious/noArrayIndexKey: static snapshot
        <li key={index} className="flex flex-col gap-0.5 text-sm" data-testid="job-architect-item">
          <div className="flex items-baseline justify-between gap-3">
            <span className="text-card-foreground min-w-0 break-words" {...USER_CONTENT}>
              {item.text}
              {item.badge ? (
                <Badge variant="outline" className="ml-2" data-testid="job-architect-must-have">
                  {item.badge}
                </Badge>
              ) : null}
            </span>
            {item.detail ? (
              <span
                className="text-muted-foreground shrink-0 font-mono text-xs tabular-nums"
                {...(item.detailIsUserContent === false ? {} : USER_CONTENT)}
              >
                {item.detail}
              </span>
            ) : null}
          </div>
          {item.note ? (
            <span
              className="text-muted-foreground text-xs break-words"
              data-testid="job-architect-item-note"
              {...USER_CONTENT}
            >
              {item.note}
            </span>
          ) : null}
          {item.sub ? (
            <span className="text-muted-foreground text-xs" data-testid="job-architect-item-link">
              {item.sub}
            </span>
          ) : null}
        </li>
      ))}
    </ol>
  );
}
