import type { ReactNode } from "react";

import { useTranslation } from "react-i18next";

import { NoticeText } from "@/components/privacy/notice-text";
import type { CurrentScreening } from "@/lib/screening-page";

/** A name or address the organization entered: not app copy, so it is not translated. */
const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

const NOTICE_KINDS = ["privacy", "ai_scoring", "interview_recording"] as const;
const AI_CONSENTS = ["ai_scoring", "interview_recording"] as const;

function choiceKey({ ai_review, ai_review_refusal, open }: CurrentScreening) {
  if (ai_review === "granted") return "screeningPage.choice.granted";
  if (ai_review_refusal === "number_unverified") return "screeningPage.choice.unverified";
  if (ai_review === "declined") return "screeningPage.choice.declined";
  return open ? "screeningPage.choice.pending" : "screeningPage.choice.none";
}

function Section({ testId, title, children }: { testId: string; title: string; children: ReactNode }) {
  return (
    <section data-testid={testId} aria-labelledby={`${testId}-title`} className="flex flex-col gap-2 border-t pt-4">
      <h2 id={`${testId}-title`} className="font-display text-base font-semibold tracking-tight">
        {title}
      </h2>
      {children}
    </section>
  );
}

/** What the candidate reads. It has no form, and no control that changes anything. */
export function ScreeningDocument({ screening }: { screening: CurrentScreening }) {
  const { t } = useTranslation();
  const organization = screening.organization_name;
  return (
    <article data-testid="screening-document" className="w-full max-w-2xl self-start">
      <div className="bg-card text-card-foreground flex flex-col gap-5 rounded-md border p-4 text-sm sm:p-6">
        <header className="flex flex-col gap-1.5 break-words">
          <h1 className="font-display text-xl font-semibold tracking-tight">
            {t("screeningPage.heading", { organization })}
          </h1>
          <p data-testid="screening-job-title" className="font-medium" {...USER_CONTENT}>
            {screening.job_title}
          </p>
          <p data-testid="screening-state" className="text-muted-foreground">
            {t(screening.open ? "screeningPage.open" : "screeningPage.ended")}
          </p>
        </header>
        <Section testId="screening-choice" title={t("screeningPage.choice.title")}>
          <p>{t(choiceKey(screening))}</p>
          {AI_CONSENTS.filter((purpose) => screening.ai_consents_ended.includes(purpose)).map((purpose) => (
            <p key={purpose} data-testid={`screening-consent-ended-${purpose}`}>
              {t(`screeningPage.choice.ended.${purpose}`)}
            </p>
          ))}
          {/* For every choice, until answers are transcribed and scored (ATS-008 S3). */}
          <p data-testid="screening-people-review">{t("screeningPage.choice.peopleReview")}</p>
        </Section>
        <Section testId="screening-stop" title={t("screeningPage.stop.title")}>
          <p>{t("screeningPage.stop.body")}</p>
        </Section>
        <Section testId="screening-withdraw" title={t("screeningPage.withdraw.title")}>
          <p>{t("screeningPage.withdraw.portal")}</p>
          <a
            href={screening.privacy_portal_url}
            rel="noreferrer"
            data-testid="screening-portal-link"
            className="focus-visible:ring-ring/50 self-start rounded-sm underline underline-offset-4 outline-hidden focus-visible:ring-[3px]"
          >
            {t("screeningPage.withdraw.link")}
          </a>
          <p className="break-words">{t("screeningPage.withdraw.noEmail", { organization })}</p>
          {screening.privacy_contact_email && (
            <p data-testid="screening-privacy-contact" className="break-words">
              {t("screeningPage.withdraw.contact")}{" "}
              <a
                href={`mailto:${screening.privacy_contact_email}`}
                data-testid="screening-privacy-contact-link"
                className="focus-visible:ring-ring/50 rounded-sm underline underline-offset-4 outline-hidden focus-visible:ring-[3px]"
                {...USER_CONTENT}
              >
                {screening.privacy_contact_email}
              </a>
            </p>
          )}
        </Section>
        <Section testId="screening-notices" title={t("screeningPage.notices.title")}>
          {NOTICE_KINDS.map((kind) => {
            const notice = screening.notices.find((item) => item.kind === kind);
            if (!notice) return null;
            return (
              <NoticeText
                key={kind}
                text={notice.text}
                lang={screening.locale}
                testId={`screening-notice-${kind}`}
                label={t(`screeningPage.notices.${kind}`)}
                headingOffset={2}
                className="break-words"
              />
            );
          })}
        </Section>
      </div>
    </article>
  );
}
