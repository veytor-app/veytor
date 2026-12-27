import { type ReactNode, useEffect, useRef, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { CircleAlert, Info } from "lucide-react";
import { useTranslation } from "react-i18next";

import { useJobLabels } from "@/components/jobs/job-labels";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { useFormatDateTime } from "@/components/privacy/portal-format";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { hasUnitPermission, useMe } from "@/lib/access";
import { isTranslationKey } from "@/lib/i18n";
import { jobProfileQueryOptions, jobQueryOptions } from "@/lib/jobs/api";
import { applicationOffersQuery, createOffer, isLive, type Offer, refreshOffers } from "@/lib/offers/api";
import { offerErrorKey, offerErrorWait } from "@/lib/offers/errors";

import { OfferActions, type ReadTerms } from "./offer-actions";
import { OfferDeliveries } from "./offer-delivery";
import { LetterText, OfferDeadline, OfferStatusBadge, useFormatAmount, useFormatDay } from "./offer-display";

/** The application drawer's Offer section (spec S5 item 1). */
export function OfferSection({ unit, job, applicationId }: { unit: string; job: string; applicationId: string }) {
  const me = useMe();
  return hasUnitPermission(me, unit, "offers.read") ? (
    <Offers key={applicationId} unit={unit} job={job} applicationId={applicationId} />
  ) : null;
}

function Offers({ unit, job, applicationId }: { unit: string; job: string; applicationId: string }) {
  const { t } = useTranslation();
  const me = useMe();
  const offers = useQuery(applicationOffersQuery(unit, applicationId));
  const items = offers.data?.items ?? [];
  const live = items.find((offer) => isLive(offer.status));
  const current = live ?? items[0];
  // An offer with an open editor or dialog stays until that is closed, also when another offer has
  // taken its place, so that no typed text is lost.
  const [held, setHeld] = useState<string>();
  const shown = items.find((offer) => offer.id === held) ?? current;
  // The offer and revision the user has read: the first one shown, or the one acknowledged since. It is
  // kept here because the summary of another offer is mounted anew.
  const [read, setRead] = useState<ReadTerms>();
  if (shown && !read) setRead({ offer: shown.id, revision: shown.revision });
  const client = useQueryClient();
  // Here and not in the form: the read after a stored create whose answer was lost shows the new offer
  // and unmounts the form, and the failure must stay on screen.
  const create = useMutation({
    mutationFn: (opening: string) => createOffer(unit, applicationId, opening),
    networkMode: "always",
    // The user's own new offer is not one that took the place of what they read.
    onSuccess: (offer) => setRead({ offer: offer.id, revision: offer.revision }),
    onSettled: () => refreshOffers(client),
  });
  // Once the offer read after the failure moves on, the failure is history. A saved draft keeps its
  // revision and status, so the time of the last write is compared too.
  const offerState = live && `${live.id} ${live.revision} ${live.status} ${live.updated_at}`;
  const failedState = useRef<string>(undefined);
  const { isError: createFailed, reset } = create;
  useEffect(() => {
    if (!createFailed) failedState.current = undefined;
    else if (!failedState.current) failedState.current = offerState;
    else if (offerState !== failedState.current) reset();
  }, [createFailed, offerState, reset]);
  return (
    <section aria-labelledby="offer-section-heading" data-testid="offer-section" className="space-y-3">
      <h3 id="offer-section-heading" className="font-display text-base font-semibold">
        {t("offers.section.title")}
      </h3>
      {offers.isPending ? <QueryLoading testId="offer-loading" label={t("offers.loading")} /> : null}
      {offers.isError ? (
        <QueryError
          error={offers.error}
          testId="offer-load-error"
          message={t("offers.errors.load")}
          retryLabel={t("offers.retry")}
          onRetry={() => void offers.refetch()}
        />
      ) : null}
      {/* A network or server failure keeps the summary: unmounting it would drop a share link that is shown
          only once. A refusal empties the query, which removes it with its actions and any open link. */}
      {offers.data ? (
        <>
          {shown ? (
            <OfferSummary
              key={shown.id}
              unit={unit}
              job={job}
              offer={shown}
              replaced={shown.id !== current?.id}
              hold={setHeld}
              read={read}
              acknowledge={() => setRead({ offer: shown.id, revision: shown.revision })}
            />
          ) : (
            <p className="text-muted-foreground text-sm" data-testid="offer-empty">
              {t("offers.section.empty")}
            </p>
          )}
          {!live && hasUnitPermission(me, unit, "offers.manage") ? (
            <CreateOffer unit={unit} job={job} pending={create.isPending} create={create.mutate} />
          ) : null}
          {create.isError ? (
            <p role="alert" data-testid="offer-create-error" className="text-destructive text-sm font-medium">
              {t(offerErrorKey(create.error, { rejectedStage: true }), offerErrorWait(create.error))}
            </p>
          ) : null}
        </>
      ) : null}
    </section>
  );
}

function CreateOffer({
  unit,
  job,
  pending,
  create,
}: {
  unit: string;
  job: string;
  pending: boolean;
  create: (opening: string) => void;
}) {
  const { t, i18n } = useTranslation();
  const detail = useQuery(jobQueryOptions(unit, job));
  const open = detail.data?.openings.filter((opening) => opening.status === "open") ?? [];
  const [choice, setChoice] = useState<string>();
  const opening = choice ?? open[0]?.id;
  if (detail.data && open.length === 0) {
    return (
      <p className="text-muted-foreground text-sm" data-testid="offer-no-opening">
        {t("offers.section.noOpening")}
      </p>
    );
  }
  const openingName = (id: string) => {
    const index = (detail.data?.openings.findIndex((item) => item.id === id) ?? 0) + 1;
    const date = detail.data?.openings.find((item) => item.id === id)?.target_start_date;
    return date
      ? t("offers.opening.dated", {
          number: index,
          date: new Intl.DateTimeFormat(i18n.language, { timeZone: "UTC" }).format(new Date(`${date}T00:00:00Z`)),
        })
      : t("offers.opening.numbered", { number: index });
  };
  return (
    <div className="flex flex-col gap-2">
      <Label htmlFor="offer-create-opening">{t("offers.fields.job_opening_id")}</Label>
      <div className="flex flex-wrap gap-2">
        <Select value={opening ?? ""} onValueChange={setChoice}>
          <SelectTrigger id="offer-create-opening" data-testid="offer-create-opening" className="min-w-40">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {open.map((item, index) => (
              <SelectItem key={item.id} value={item.id} data-testid={`offer-create-opening-${index}`}>
                {openingName(item.id)}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Button data-testid="offer-create" disabled={!opening || pending} onClick={() => opening && create(opening)}>
          {t("offers.actions.create")}
        </Button>
      </div>
    </div>
  );
}

function Term({ id, label, value, mono }: { id: string; label: string; value: ReactNode; mono?: boolean }) {
  const { t } = useTranslation();
  return (
    <div className="flex flex-wrap justify-between gap-x-3 p-3 text-sm">
      <dt className="text-muted-foreground">{label}</dt>
      <dd data-testid={`offer-term-${id}`} className={mono ? "tabular-nums" : undefined}>
        {value ?? <span className="text-muted-foreground font-sans">{t("offers.notSet")}</span>}
      </dd>
    </div>
  );
}

function OfferSummary({
  unit,
  job,
  offer,
  replaced,
  hold,
  read,
  acknowledge,
}: {
  unit: string;
  job: string;
  offer: Offer;
  replaced: boolean;
  hold: (offer: string | undefined) => void;
  read: ReadTerms | undefined;
  acknowledge: () => void;
}) {
  const { t } = useTranslation();
  const labels = useJobLabels();
  const money = useFormatAmount();
  const day = useFormatDay();
  const detail = useQuery(jobQueryOptions(unit, job));
  const country = detail.data?.location.country_code;
  const profile = useQuery({ ...jobProfileQueryOptions(country ?? ""), enabled: Boolean(country) });
  const base = money(offer.base_salary_cents, offer.currency);
  const pay =
    base && offer.salary_period ? t(`jobs.salaryPerPeriod.${offer.salary_period as "year"}`, { amount: base }) : base;
  const letter = offer.rendered_letter ?? offer.letter_body;
  return (
    <div className="space-y-3" data-testid="offer-summary" data-offer={offer.id}>
      <div className="flex flex-wrap items-center gap-2">
        <OfferStatusBadge status={offer.status} testId="offer-status" />
        <span className="text-muted-foreground font-mono text-xs">
          {t("offers.revision", { revision: offer.revision })}
        </span>
      </div>
      <OfferDeadline offer={offer} />
      {offer.answer ? <AnswerRecord answer={offer.answer} /> : null}
      <dl className="bg-card divide-y shadow-card rounded-xl border">
        <Term
          id="contract-type"
          label={t("offers.fields.contract_type")}
          value={labels.contractType(profile.data?.pack ?? "", offer.contract_type.id, offer.contract_type.label)}
        />
        <Term
          id="start-date"
          label={t("offers.fields.start_date")}
          value={offer.start_date ? day(offer.start_date) : null}
          mono
        />
        <Term id="base-salary" label={t("offers.fields.base_salary_cents")} value={pay} mono />
        <Term
          id="sign-on-bonus"
          label={t("offers.fields.sign_on_bonus_cents")}
          value={money(offer.sign_on_bonus_cents, offer.currency)}
          mono
        />
        <Term
          id="variable-pay"
          label={t("offers.fields.variable_pay_target_cents")}
          value={money(offer.variable_pay_target_cents, offer.currency)}
          mono
        />
        <Term
          id="answer-window"
          label={t("offers.fields.expires_in_days")}
          value={t("offers.days", { count: offer.expires_in_days })}
        />
        {offer.additional_terms ? (
          <div className="p-3 text-sm">
            <dt className="text-muted-foreground">{t("offers.fields.additional_terms")}</dt>
            <dd {...USER_CONTENT} className="break-words whitespace-pre-line">
              {offer.additional_terms}
            </dd>
          </div>
        ) : null}
      </dl>
      {offer.pay_findings.length > 0 ? (
        <ul className="space-y-1" data-testid="offer-findings">
          {offer.pay_findings.map((finding) => (
            <li key={finding.code} className="flex items-start gap-2 text-sm" data-testid="offer-finding">
              {finding.severity === "warn" ? (
                <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="text-destructive mt-0.5" />
              ) : (
                <Info size={16} strokeWidth={1.75} aria-hidden="true" className="text-muted-foreground mt-0.5" />
              )}
              <span className="flex-1">
                {t(`offers.findings.${finding.code.replace("offer.pay.", "") as "outside_job_range"}`)}
              </span>
            </li>
          ))}
        </ul>
      ) : null}
      {letter ? (
        <details className="space-y-2">
          <summary className="cursor-pointer text-sm font-medium" data-testid="offer-letter-toggle">
            {t("offers.fields.letter_body")}
          </summary>
          <LetterText text={letter} testId="offer-letter" />
        </details>
      ) : null}
      <OfferDeliveries offer={offer} />
      <Approvers offer={offer} />
      <OfferActions
        unit={unit}
        job={job}
        offer={offer}
        replaced={replaced}
        hold={hold}
        read={read}
        acknowledge={acknowledge}
      />
    </div>
  );
}

/** What the candidate answered: the signature of an accept, or the reason and note of a decline. */
function AnswerRecord({ answer }: { answer: NonNullable<Offer["answer"]> }) {
  const { t, i18n } = useTranslation();
  const formatDate = useFormatDateTime();
  const declined = answer.status === "declined";
  const reason = `offerPage.reasons.${answer.decline_reason}`;
  return (
    <dl className="bg-card divide-y shadow-card rounded-xl border" data-testid="offer-answer-record">
      {answer.signature_name ? (
        <Term
          id="signed-by"
          label={t("offers.answer.signedBy")}
          value={<bdi {...USER_CONTENT}>{answer.signature_name}</bdi>}
        />
      ) : null}
      <Term
        id="answered-at"
        label={t(declined ? "offers.answer.declinedAt" : "offers.answer.signedAt")}
        value={formatDate(answer.answered_at)}
        mono
      />
      {answer.decline_reason ? (
        <Term
          id="decline-reason"
          label={t("offers.answer.reason")}
          value={isTranslationKey(i18n, reason) ? t(reason) : answer.decline_reason}
        />
      ) : null}
      {answer.decline_note ? (
        <div className="p-3 text-sm">
          <dt className="text-muted-foreground">{t("offers.answer.note")}</dt>
          <dd {...USER_CONTENT} className="break-words whitespace-pre-line" data-testid="offer-answer-note">
            {answer.decline_note}
          </dd>
        </div>
      ) : null}
    </dl>
  );
}

function Approvers({ offer }: { offer: Offer }) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  const list = (items: Offer["approvers"], testId: string) => (
    <ul className="bg-card divide-y shadow-card rounded-xl border" data-testid={testId}>
      {items.map((approver) => (
        <li
          key={`${approver.revision}-${approver.user_id}`}
          className="flex flex-col gap-1 p-3 text-sm"
          data-testid="offer-approver"
          data-decision={approver.decision ?? "none"}
        >
          <span className="flex flex-wrap justify-between gap-2">
            <bdi {...USER_CONTENT}>{approver.display_name}</bdi>
            <span className="text-muted-foreground">
              {t(`offers.decisions.${(approver.decision ?? "none") as "none"}`)}
              {approver.self_approved ? ` · ${t("offers.selfApproved")}` : null}
            </span>
          </span>
          {approver.comment ? (
            <p {...USER_CONTENT} className="break-words">
              {approver.comment}
            </p>
          ) : null}
          {approver.decided_at ? (
            <time dateTime={approver.decided_at} className="text-muted-foreground font-mono text-xs">
              {formatDate(approver.decided_at)}
            </time>
          ) : null}
        </li>
      ))}
    </ul>
  );
  return (
    <div className="space-y-2">
      <h4 className="text-sm font-medium">{t("offers.fields.approver_user_ids")}</h4>
      {offer.approvers.length > 0 ? (
        list(offer.approvers, "offer-approvers")
      ) : (
        <p className="text-muted-foreground text-sm">{t("offers.notSet")}</p>
      )}
      {offer.approvals_history.length > 0 ? (
        <details className="space-y-2">
          <summary className="cursor-pointer text-sm font-medium" data-testid="offer-history-toggle">
            {t("offers.history")}
          </summary>
          {list(offer.approvals_history, "offer-history")}
        </details>
      ) : null}
    </div>
  );
}
