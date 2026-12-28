import { useEffect } from "react";

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { Flag } from "lucide-react";
import { useTranslation } from "react-i18next";

import { useCountryName } from "@/components/business-units/use-country-name";
import { DocumentDownload, DocumentName } from "@/components/candidates/candidate-documents";
import { MONO_CLASSES, USER_CONTENT, useFormatDateTime } from "@/components/privacy/portal-format";
import { Badge } from "@/components/ui/badge";
import { hasUnitPermission, useMe } from "@/lib/access";
import { readInBackground } from "@/lib/background-reads";
import { type ApplicationIntake, candidateDocumentsQueryOptions } from "@/lib/fast-apply";

type Submission = ApplicationIntake["submissions"][number];

function KnockoutFlag({ testId }: { testId: string }) {
  const { t } = useTranslation();
  return (
    <Badge variant="outline" className="border-warning" data-testid={testId}>
      <Flag size={16} strokeWidth={1.75} aria-hidden="true" />
      {t("jobs.fastApply.intake.knockoutFlag")}
    </Badge>
  );
}

/** What the applicant sent through the public form (spec §7.6). It informs; it never moves or hides a card. */
export function ApplicationIntakeSection({
  intake,
  unit,
  candidate,
}: {
  intake: ApplicationIntake;
  unit: string;
  candidate: string;
}) {
  const { t } = useTranslation();
  return (
    <section className="grid gap-3" data-testid="application-intake">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="font-display text-base font-semibold">{t("jobs.fastApply.intake.title")}</h3>
        {intake.knockout_flagged && <KnockoutFlag testId="intake-knockout-flag" />}
      </div>
      <dl className="grid gap-2 text-sm">
        <Row label={t("jobs.fastApply.intake.source")} testId="intake-source">
          {t(`jobs.fastApply.intake.sources.${intake.source}`)}
          {intake.source_detail && (
            <>
              {" · "}
              <bdi {...USER_CONTENT}>{intake.source_detail}</bdi>
            </>
          )}
        </Row>
        {intake.referral && (
          <Row label={t("jobs.fastApply.intake.referrer")} testId="intake-referrer">
            <bdi {...USER_CONTENT}>{intake.referral.referrer.display_name}</bdi>
          </Row>
        )}
      </dl>
      {intake.submissions.map((submission) => (
        <SubmissionCard key={submission.id} submission={submission} unit={unit} candidate={candidate} />
      ))}
    </section>
  );
}

function Row({ label, testId, children }: { label: string; testId?: string; children: React.ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-0.5" data-testid={testId}>
      <dt className="text-muted-foreground text-xs">{label}</dt>
      <dd className="break-words">{children}</dd>
    </div>
  );
}

function SubmissionCard({ submission, unit, candidate }: { submission: Submission; unit: string; candidate: string }) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  const countryName = useCountryName();
  const me = useMe();
  const contact = submission.submitted_contact;
  return (
    <article
      className="bg-card grid gap-3 shadow-card rounded-xl border p-3 text-sm"
      data-testid={`intake-${submission.id}`}
    >
      <header className="flex flex-wrap items-center justify-between gap-2">
        <h4 className="font-medium">{t(`jobs.fastApply.intake.kinds.${submission.kind}`)}</h4>
        {submission.knockout.flagged && <KnockoutFlag testId={`intake-flag-${submission.id}`} />}
      </header>
      <p className="text-muted-foreground">
        {t(`jobs.fastApply.intake.confirmedVia.${submission.confirmed_via}`)}{" "}
        <time className={MONO_CLASSES} dateTime={submission.confirmed_at}>
          {formatDate(submission.confirmed_at)}
        </time>
      </p>
      <dl className="grid gap-2">
        <Row label={t("jobs.fastApply.intake.fields.full_name")}>
          <bdi {...USER_CONTENT}>{contact.full_name}</bdi>
        </Row>
        {/* A masked or absent value arrives as null and is left out. */}
        {(["email", "phone", "linkedin_url"] as const).map((field) =>
          contact[field] ? (
            <Row key={field} testId={`intake-contact-${field}`} label={t(`jobs.fastApply.intake.fields.${field}`)}>
              <bdi {...USER_CONTENT}>{contact[field]}</bdi>
            </Row>
          ) : null,
        )}
        {contact.country_code && (
          <Row label={t("jobs.fastApply.intake.fields.country")}>{countryName(contact.country_code)}</Row>
        )}
        {submission.knockout.answers.map((answer) => (
          <Row
            key={answer.question_id}
            testId={`intake-answer-${answer.question_id}`}
            label={t("jobs.fastApply.intake.question")}
          >
            <bdi {...USER_CONTENT}>{answer.question}</bdi>
            <span className="flex flex-wrap items-center gap-2 font-medium">
              {t(`jobs.fastApply.answers.${answer.answer}`)}
              {answer.disqualifying && <KnockoutFlag testId={`intake-disqualifying-${answer.question_id}`} />}
            </span>
          </Row>
        ))}
        {submission.identity_mismatch.length > 0 && (
          <Row label={t("jobs.fastApply.intake.mismatch")} testId="intake-mismatch">
            {submission.identity_mismatch.map((field) => t(`jobs.fastApply.intake.fields.${field}`)).join(", ")}
          </Row>
        )}
        {submission.duplicate_hints.length > 0 && (
          <Row label={t("jobs.fastApply.intake.duplicates")} testId="intake-duplicates">
            <ul className="grid gap-1">
              {submission.duplicate_hints.map((hint) => (
                <li key={hint.candidate_id}>
                  <Link
                    to="/candidates/$candidateId"
                    params={{ candidateId: hint.candidate_id }}
                    className="font-medium underline underline-offset-4"
                    data-testid={`intake-duplicate-${hint.candidate_id}`}
                  >
                    {t("jobs.fastApply.intake.otherCandidate")}{" "}
                    <span className={MONO_CLASSES} {...USER_CONTENT}>
                      {hint.candidate_id.slice(-8)}
                    </span>
                  </Link>
                  <span className="text-muted-foreground">
                    {" "}
                    {t("jobs.fastApply.intake.shares", {
                      keys: hint.keys.map((key) => t(`jobs.fastApply.intake.fields.${key}`)).join(", "),
                    })}
                  </span>
                </li>
              ))}
            </ul>
          </Row>
        )}
        <Row label={t("jobs.fastApply.intake.notice")}>
          <span className={MONO_CLASSES} {...USER_CONTENT}>
            {`${submission.privacy_notice.pack} v${submission.privacy_notice.version} · ${submission.privacy_notice.locale}`}
          </span>
        </Row>
      </dl>
      {hasUnitPermission(me, unit, "candidates.read") && (
        <Resume unit={unit} candidate={candidate} id={submission.document_id} />
      )}
    </article>
  );
}

/** The submission's file. A document can have no name, so only `can_download` decides the button. */
function Resume({ unit, candidate, id }: { unit: string; candidate: string; id: string }) {
  // This mounts again with every reload of the application, and a read on mount carries no
  // background marker. The resume section stays mounted and keeps this query live.
  const documents = useQuery({ ...candidateDocumentsQueryOptions(unit, candidate), refetchOnMount: false });
  const document = documents.data?.items.find((item) => item.id === id);
  // Without that section's observer the cached list can be older than the submission.
  const client = useQueryClient();
  const missing = documents.isSuccess && !document;
  useEffect(() => {
    if (missing) readInBackground(client, candidateDocumentsQueryOptions(unit, candidate));
  }, [client, unit, candidate, missing]);
  if (!document) return null;
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 border-t pt-3">
      <DocumentName name={document.file_name} />
      {document.can_download && <DocumentDownload unit={unit} candidate={candidate} document={id} />}
    </div>
  );
}
