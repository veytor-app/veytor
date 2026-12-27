import { type ReactNode, useEffect, useRef, useState } from "react";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { Button } from "@/components/ui/button";
import { isTranslationKey } from "@/lib/i18n";
import { minorToDecimal } from "@/lib/jobs/money";
import { currencyExponent } from "@/lib/jobs/reference-data";
import type { OfferPageApi, OfferPageView, OfferState } from "@/lib/offer-page";

import { AnswerForm, type AnswerProblem } from "./answer-form";
import { Disclosure, PrivacyLink } from "./parts";

/** The offer as the candidate reads it: organization and job, terms, letter, then the answer. */
export function OfferDocument({
  offer,
  api,
  reload,
  show,
}: {
  offer: OfferState;
  api: OfferPageApi;
  reload: () => Promise<OfferPageView | null>;
  show: (view: OfferPageView) => void;
}) {
  const { t, i18n } = useTranslation();
  const [changed, setChanged] = useState(false);
  // Held here because a changed offer starts the form anew, and the message must stay.
  const [problem, setProblem] = useState<AnswerProblem | null>(null);
  const { terms, answer } = offer;
  // An answer that arrives while the page is open takes the focus, which also scrolls to it: the
  // form is at the bottom, the confirmation at the top. An offer opened already answered does not.
  const confirmation = useRef<HTMLHeadingElement>(null);
  const [openedAnswered] = useState(() => Boolean(answer));
  const answeredHere = Boolean(answer) && !openedAnswered;
  useEffect(() => {
    if (answeredHere) confirmation.current?.focus();
  }, [answeredHere]);
  const moment = (value: string) =>
    // `dateStyle` cannot be combined with `timeZoneName`, so each field is named.
    new Intl.DateTimeFormat(i18n.language, {
      year: "numeric",
      month: "long",
      day: "numeric",
      hour: "numeric",
      minute: "2-digit",
      timeZoneName: "short",
    }).format(new Date(value));
  const day = new Intl.DateTimeFormat(i18n.language, { dateStyle: "long", timeZone: "UTC" }).format(
    new Date(`${terms.start_date}T00:00:00Z`),
  );
  const amount = (value: number) => {
    const exponent = currencyExponent(terms.currency) ?? 2;
    return new Intl.NumberFormat(i18n.language, {
      style: "currency",
      currency: terms.currency,
      minimumFractionDigits: exponent,
      maximumFractionDigits: exponent,
    }).format(minorToDecimal(value, exponent) as `${number}`);
  };
  const periodKey = `offerPage.periods.${terms.salary_period}`;
  const period = isTranslationKey(i18n, periodKey) ? t(periodKey) : terms.salary_period;

  const value = (text: string) => <span {...USER_CONTENT}>{text}</span>;

  return (
    <article data-testid="offer-document" data-status={offer.status} className="w-full max-w-2xl space-y-8">
      {answer && (
        <section
          role="status"
          data-testid={`offer-${answer.status}`}
          className="bg-card space-y-3 shadow-card rounded-xl border p-5"
        >
          <h2 ref={confirmation} tabIndex={-1} className="font-heading text-lg font-semibold">
            {t(answer.status === "accepted" ? "offerPage.accepted.title" : "offerPage.declined.title")}
          </h2>
          <Ledger>
            {answer.signature_name && (
              <Row label={t("offerPage.accepted.signedBy")} testId="offer-signed-by">
                <bdi {...USER_CONTENT}>{answer.signature_name}</bdi>
              </Row>
            )}
            <Row
              label={t(answer.status === "accepted" ? "offerPage.accepted.signedAt" : "offerPage.declined.at")}
              testId="offer-answered-at"
              mono
            >
              {value(moment(answer.answered_at))}
            </Row>
          </Ledger>
          {answer.status === "accepted" && !offer.notified_by_email && (
            <p data-testid="offer-no-receipt" className="text-sm">
              {t("offerPage.accepted.noReceipt")}
            </p>
          )}
          {answer.status === "accepted" && (
            <Button variant="outline" className="print:hidden" onClick={() => window.print()} data-testid="offer-print">
              {t("offerPage.accepted.print")}
            </Button>
          )}
        </section>
      )}

      <header className="space-y-1">
        <p className="text-muted-foreground text-sm">
          <bdi {...USER_CONTENT} data-testid="offer-organization">
            {t("offerPage.heading", { organization: offer.organization_name })}
          </bdi>
        </p>
        <h1 {...USER_CONTENT} data-testid="offer-job-title" className="font-heading text-2xl font-bold break-words">
          {offer.job_title}
        </h1>
        <p {...USER_CONTENT} className="text-muted-foreground text-sm">
          {offer.business_unit_name}
        </p>
      </header>

      <section className="space-y-3">
        <h2 className="font-heading text-lg font-semibold">{t("offerPage.terms")}</h2>
        <Ledger testId="offer-terms">
          <Row label={t("offerPage.fields.contractType")} testId="offer-contract-type">
            <bdi {...USER_CONTENT}>{terms.contract_type_label}</bdi>
          </Row>
          <Row label={t("offerPage.fields.startDate")} testId="offer-start-date" mono>
            {value(day)}
          </Row>
          <Row label={t("offerPage.fields.baseSalary")} testId="offer-base-salary" mono>
            {value(amount(terms.base_salary_cents))} {period}
          </Row>
          {terms.sign_on_bonus_cents !== null && (
            <Row label={t("offerPage.fields.signOnBonus")} testId="offer-sign-on-bonus" mono>
              {value(amount(terms.sign_on_bonus_cents))}
            </Row>
          )}
          {terms.variable_pay_target_cents !== null && (
            <Row label={t("offerPage.fields.variablePay")} testId="offer-variable-pay" mono>
              {value(amount(terms.variable_pay_target_cents))}
            </Row>
          )}
          {terms.additional_terms && (
            <Row label={t("offerPage.fields.additionalTerms")} testId="offer-additional-terms">
              <span {...USER_CONTENT} className="whitespace-pre-line">
                {terms.additional_terms}
              </span>
            </Row>
          )}
          {!answer && (
            <Row label={t("offerPage.fields.expires")} testId="offer-expires-at" mono>
              {value(moment(offer.expires_at))}
            </Row>
          )}
        </Ledger>
      </section>

      <section className="space-y-3">
        <h2 className="font-heading text-lg font-semibold">{t("offerPage.letter")}</h2>
        <div
          {...USER_CONTENT}
          data-testid="offer-letter"
          className="bg-card shadow-card rounded-xl border p-5 text-sm leading-6 break-words whitespace-pre-line"
        >
          {offer.letter.text}
        </div>
      </section>

      {changed && !answer && (
        <p role="alert" data-testid="offer-changed" className="rounded-md border p-3 text-sm">
          {t("offerPage.changed")}
        </p>
      )}

      {answer ? (
        answer.status === "accepted" && <Disclosure text={offer.disclosure.text} />
      ) : (
        <AnswerForm
          // A changed letter or disclosure is agreed to again.
          key={`${offer.letter.sha256}:${offer.disclosure.sha256}`}
          offer={offer}
          api={api}
          reload={reload}
          show={show}
          onChanged={() => setChanged(true)}
          problem={problem}
          onProblem={setProblem}
        />
      )}
      <PrivacyLink href={offer.notice.privacy_portal_url} />
    </article>
  );
}

function Ledger({ testId, children }: { testId?: string; children: ReactNode }) {
  return (
    <dl data-testid={testId} className="divide-y border-y">
      {children}
    </dl>
  );
}

function Row({
  label,
  testId,
  mono,
  children,
}: {
  label: string;
  testId: string;
  mono?: boolean;
  children: ReactNode;
}) {
  return (
    <div className="grid gap-1 py-2 sm:grid-cols-[12rem_1fr] sm:gap-4">
      <dt className="text-muted-foreground text-sm">{label}</dt>
      <dd
        data-testid={testId}
        className={mono ? "font-mono text-sm sm:text-right" : "text-sm break-words sm:text-right"}
      >
        {children}
      </dd>
    </div>
  );
}
