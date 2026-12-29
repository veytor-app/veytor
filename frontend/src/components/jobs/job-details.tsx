import type { ReactNode } from "react";

import { useQuery } from "@tanstack/react-query";

import { Check } from "lucide-react";
import { useTranslation } from "react-i18next";

import { type Job, jobProfileQueryOptions } from "@/lib/jobs/api";

import { EditorSection, EmptyList } from "./form-controls";
import { useJobLabels } from "./job-labels";
import { JobLocation } from "./job-location";
import { OpeningActions, type WorkflowActions } from "./job-workflow";
import { normalizeLineEndings, USER_CONTENT } from "./user-content";

/** One value of the read-only view: a term and its value. */
function Detail({ testId, term, children }: { testId: string; term: string; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-1">
      <dt className="text-muted-foreground text-xs">{term}</dt>
      <dd className="text-card-foreground text-sm" data-testid={testId}>
        {children}
      </dd>
    </div>
  );
}

function NotSet() {
  const { t } = useTranslation();
  return <span className="text-muted-foreground">{t("jobs.details.notSet")}</span>;
}

/**
 * A job read-only (job requisitions spec §9 S5 AC 2): every value the editor has, for a job that is
 * not a `draft` or a user without `jobs.manage`.
 */
export function JobDetails({
  job,
  openingActions,
  showValidThrough = true,
}: {
  job: Job;
  openingActions?: WorkflowActions;
  showValidThrough?: boolean;
}) {
  const { t, i18n } = useTranslation();
  const labels = useJobLabels();
  const profile = useQuery(jobProfileQueryOptions(job.location.country_code));
  const contractType = job.contract_type
    ? profile.data?.contract_types.find((type) => type.id === job.contract_type)
    : undefined;
  const criteria = job.requirements_json.criteria;
  const salary = labels.salary(job.salary);

  return (
    <div data-testid="job-details" className="flex flex-col gap-6">
      <EditorSection testId="job-details-basics" title={t("jobs.editor.sections.basics")}>
        <dl className="grid gap-4 sm:grid-cols-3">
          <Detail testId="job-details-department" term={t("jobs.editor.fields.department")}>
            {job.department ?? <NotSet />}
          </Detail>
          <Detail testId="job-details-language" term={t("jobs.editor.fields.language")}>
            {labels.language(job.language)}
          </Detail>
          <Detail testId="job-details-contract-type" term={t("jobs.editor.fields.contractType")}>
            {job.contract_type && profile.data ? (
              labels.contractType(profile.data.pack, job.contract_type, contractType?.label)
            ) : job.contract_type ? (
              <span className="font-mono" {...USER_CONTENT}>
                {job.contract_type}
              </span>
            ) : (
              <NotSet />
            )}
          </Detail>
          <Detail testId="job-details-workplace-type" term={t("jobs.editor.fields.workplaceType")}>
            {labels.workplaceType(job.workplace_type)}
          </Detail>
          <Detail testId="job-details-location" term={t("jobs.editor.sections.location")}>
            <JobLocation location={job.location} testId="job-details-location-value" />
          </Detail>
          <Detail testId="job-details-salary" term={t("jobs.editor.sections.salary")}>
            {salary ?? <NotSet />}
          </Detail>
          {showValidThrough ? (
            <Detail testId="job-details-valid-through" term={t("jobs.editor.fields.validThrough")}>
              {job.valid_through ? (
                <time dateTime={job.valid_through} className="tabular-nums" {...USER_CONTENT}>
                  {new Intl.DateTimeFormat(i18n.language, { dateStyle: "medium" }).format(new Date(job.valid_through))}
                </time>
              ) : (
                <NotSet />
              )}
            </Detail>
          ) : null}
          <Detail testId="job-details-headcount" term={t("jobs.columns.headcount")}>
            <span className="tabular-nums" {...USER_CONTENT}>
              {job.headcount.total - job.headcount.cancelled}
            </span>
          </Detail>
        </dl>
      </EditorSection>

      <EditorSection testId="job-details-description" title={t("jobs.editor.sections.description")}>
        {job.description.trim() === "" ? (
          <NotSet />
        ) : (
          // Plain text, never HTML (spec §5.1): line breaks are kept as written.
          <p
            className="text-card-foreground text-sm whitespace-pre-line"
            data-testid="job-details-description-text"
            lang={job.language}
            {...USER_CONTENT}
          >
            {normalizeLineEndings(job.description)}
          </p>
        )}
      </EditorSection>

      <EditorSection testId="job-details-openings" title={t("jobs.editor.sections.openings")}>
        <ol className="flex flex-col gap-2">
          {job.openings.map((opening, index) => (
            <li
              key={opening.id}
              className="flex flex-wrap items-center gap-3 border-b py-2 text-sm last:border-b-0"
              data-testid={`job-details-opening-${index}`}
            >
              <div className="grid gap-1">
                <span className="font-medium">{t("jobs.workflow.openingNumber", { number: String(index + 1) })}</span>
                <div className="text-muted-foreground flex flex-wrap items-baseline gap-x-3 gap-y-1 text-xs">
                  <span data-testid={`job-opening-status-${index}`}>
                    {t(`jobs.workflow.openingStatuses.${opening.status}`)}
                  </span>
                  {opening.target_start_date ? (
                    <span>
                      {t("jobs.workflow.startDate")}{" "}
                      <time
                        dateTime={opening.target_start_date}
                        className="tabular-nums"
                        data-testid={`job-details-opening-${index}-date`}
                        {...USER_CONTENT}
                      >
                        {opening.target_start_date}
                      </time>
                    </span>
                  ) : null}
                </div>
              </div>
              {openingActions ? (
                <div className="flex flex-wrap gap-2 sm:ms-auto">
                  <OpeningActions job={job} opening={opening} index={index} actions={openingActions} />
                </div>
              ) : null}
            </li>
          ))}
        </ol>
      </EditorSection>

      <EditorSection testId="job-details-criteria" title={t("jobs.editor.sections.criteria")}>
        {criteria.length === 0 ? (
          <EmptyList testId="job-details-criteria-empty">{t("jobs.editor.criteria.empty")}</EmptyList>
        ) : (
          <ol className="flex flex-col gap-3">
            {criteria.map((criterion, index) => (
              <li key={criterion.id} className="flex flex-col gap-1" data-testid={`job-details-criterion-${index}`}>
                <div className="flex items-baseline justify-between gap-3">
                  <span
                    className="text-card-foreground text-sm font-medium"
                    data-testid={`job-details-criterion-${index}-name`}
                    lang={job.language}
                    {...USER_CONTENT}
                  >
                    {criterion.name}
                  </span>
                  <span
                    className="text-sm tabular-nums"
                    data-testid={`job-details-criterion-${index}-weight`}
                    {...USER_CONTENT}
                  >
                    {criterion.weight}
                  </span>
                </div>
                {criterion.must_have ? (
                  <span className="text-muted-foreground flex items-center gap-1 text-xs">
                    <Check size={16} strokeWidth={1.75} aria-hidden="true" />
                    {t("jobs.editor.criteria.mustHave")}
                  </span>
                ) : null}
                {criterion.description ? (
                  <p
                    className="text-muted-foreground text-sm"
                    data-testid={`job-details-criterion-${index}-description`}
                    lang={job.language}
                    {...USER_CONTENT}
                  >
                    {criterion.description}
                  </p>
                ) : null}
              </li>
            ))}
          </ol>
        )}
      </EditorSection>

      <EditorSection testId="job-details-knockout" title={t("jobs.editor.sections.knockout")}>
        {job.knockout_questions.length === 0 ? (
          <EmptyList testId="job-details-knockout-empty">{t("jobs.editor.knockout.empty")}</EmptyList>
        ) : (
          <ol className="flex flex-col gap-2">
            {job.knockout_questions.map((question, index) => (
              <li
                key={question.id}
                className="flex flex-col gap-1 text-sm"
                data-testid={`job-details-knockout-${index}`}
              >
                <span
                  className="text-card-foreground"
                  data-testid={`job-details-knockout-${index}-question`}
                  lang={job.language}
                  {...USER_CONTENT}
                >
                  {question.question}
                </span>
                <span className="text-muted-foreground text-xs">
                  {t("jobs.details.disqualifyingAnswer", {
                    answer: t(`jobs.disqualifyingAnswers.${question.disqualifying_answer}`),
                  })}
                </span>
              </li>
            ))}
          </ol>
        )}
      </EditorSection>

      <EditorSection testId="job-details-scorecard" title={t("jobs.editor.sections.scorecard")}>
        {job.scorecard_template.attributes.length === 0 ? (
          <EmptyList testId="job-details-attributes-empty">{t("jobs.editor.attributes.empty")}</EmptyList>
        ) : (
          <ol className="flex flex-col gap-2">
            {job.scorecard_template.attributes.map((attribute, index) => {
              const criterion = criteria.find(({ id }) => id === attribute.criterion_id);
              return (
                <li
                  key={attribute.id}
                  className="flex flex-col gap-1 text-sm"
                  data-testid={`job-details-attribute-${index}`}
                >
                  <span className="text-card-foreground font-medium" lang={job.language} {...USER_CONTENT}>
                    {attribute.name}
                  </span>
                  {criterion ? (
                    <span className="text-muted-foreground text-xs">
                      {t("jobs.details.ratesCriterion")}{" "}
                      <span data-testid={`job-details-attribute-${index}-criterion`} {...USER_CONTENT}>
                        {criterion.name}
                      </span>
                    </span>
                  ) : null}
                  {attribute.description ? (
                    <p className="text-muted-foreground" lang={job.language} {...USER_CONTENT}>
                      {attribute.description}
                    </p>
                  ) : null}
                </li>
              );
            })}
          </ol>
        )}
      </EditorSection>
    </div>
  );
}
