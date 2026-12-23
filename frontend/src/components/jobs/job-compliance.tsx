import type { ParseKeys, TFunction } from "i18next";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { type ComplianceFinding, type Job, jobFieldPath } from "@/lib/jobs/api";

import { EditorSection } from "./form-controls";
import { normalizeLineEndings, USER_CONTENT } from "./user-content";

type EditorKey = Extract<ParseKeys, `jobs.editor.${string}`>;

const fields: Record<string, { label: EditorKey; editor: string; detail: string }> = {
  department: {
    label: "jobs.editor.fields.department",
    editor: "field-job-department",
    detail: "job-details-department",
  },
  title: { label: "jobs.editor.fields.title", editor: "field-job-title", detail: "job-heading" },
  description: {
    label: "jobs.editor.fields.description",
    editor: "field-job-description",
    detail: "job-details-description-text",
  },
  contract_type: {
    label: "jobs.editor.fields.contractType",
    editor: "field-job-contract-type",
    detail: "job-details-contract-type",
  },
  location_city: {
    label: "jobs.editor.fields.city",
    editor: "field-job-city",
    detail: "job-details-location-value-city",
  },
  location_subdivision_code: {
    label: "jobs.editor.fields.subdivision",
    editor: "field-job-subdivision",
    detail: "job-details-location-value-subdivision",
  },
  salary_min: { label: "jobs.editor.sections.salary", editor: "field-job-salary-min", detail: "job-details-salary" },
  "criteria.root": {
    label: "jobs.editor.sections.criteria",
    editor: "job-section-criteria",
    detail: "job-details-criteria",
  },
  "openings.root": {
    label: "jobs.editor.sections.openings",
    editor: "job-section-openings",
    detail: "job-details-openings",
  },
};

export function jobFieldSource(job: Job, pointer: string, editable: boolean) {
  const path = jobFieldPath(pointer);
  if (!path) return undefined;
  const criterion = /^criteria\.(\d+)\.(name|description)$/.exec(path);
  if (criterion) {
    const [, index, field] = criterion;
    const value = job.requirements_json.criteria[Number(index)];
    const id = `${editable ? "field-job" : "job-details"}-criterion-${index}`;
    return {
      id: !editable && field === "description" && !value?.description ? id : `${id}-${field}`,
      label:
        field === "description"
          ? ("jobs.editor.criteria.description" as const)
          : ("jobs.editor.criteria.name" as const),
      number: String(Number(index) + 1),
      savedText: field === "description" ? value?.description : value?.name,
    };
  }
  const knockout = /^knockout_questions\.(\d+)\.question$/.exec(path);
  if (knockout) {
    const index = Number(knockout[1]);
    return {
      id: `${editable ? "field-job" : "job-details"}-knockout-${index}-question`,
      label: "jobs.editor.knockout.question" as const,
      number: String(index + 1),
      savedText: job.knockout_questions[index]?.question,
    };
  }
  const field = fields[path];
  if (!field) return undefined;
  let detail = field.detail;
  if (path === "description" && !job.description.trim()) detail = "job-details-description";
  if (
    (path === "location_city" && !job.location.city) ||
    (path === "location_subdivision_code" && !job.location.subdivision_code)
  )
    detail = "job-details-location";
  return {
    id: editable ? field.editor : detail,
    label: field.label,
    savedText:
      path === "description" ? job.description : path === "department" ? (job.department ?? undefined) : undefined,
  };
}

export function revealJobField(
  trigger: HTMLElement,
  targetId: string,
  finding?: ComplianceFinding,
  savedText?: string,
) {
  const page = trigger.closest('[data-testid="page-job"]');
  const target = page?.querySelector<HTMLElement>(`[data-testid="${targetId}"]`);
  if (!target) return;
  target.scrollIntoView({ block: "center" });
  const input = target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement;
  if (!input && !target.matches("button, [tabindex]")) target.tabIndex = -1;
  target.focus({ preventScroll: true });

  if (finding?.start === undefined || finding.end === undefined || !finding.excerpt) return;
  let { start, end, excerpt } = finding;
  const value = input ? target.value : target.textContent;
  // The API and DOM use UTF-16 offsets. Compare against the saved text before converting offsets
  // for a textarea or a read-only field that displays normalized newlines.
  if (savedText !== undefined && (target instanceof HTMLTextAreaElement || savedText !== value)) {
    if (normalizeLineEndings(savedText) !== value) return;
    start = normalizeLineEndings(savedText.slice(0, start)).length;
    end = normalizeLineEndings(savedText.slice(0, end)).length;
    excerpt = normalizeLineEndings(excerpt);
  }
  if (value.slice(start, end) !== excerpt) return;
  if (input) {
    target.setSelectionRange(start, end);
  } else if (target.firstChild instanceof Text && target.firstChild.length >= end) {
    const range = document.createRange();
    range.setStart(target.firstChild, start);
    range.setEnd(target.firstChild, end);
    window.getSelection()?.removeAllRanges();
    window.getSelection()?.addRange(range);
  }
}

export function complianceFindingLabel(t: TFunction, finding: ComplianceFinding): string {
  return t(`jobs.workflow.rules.${finding.rule_id}`, {
    defaultValue: t(`jobs.workflow.categories.${finding.category}`),
  });
}

export function JobCompliance({ job, editable }: { job: Job; editable: boolean }) {
  const { t } = useTranslation();
  return (
    <EditorSection testId="job-compliance" title={t("jobs.workflow.compliance")}>
      {job.compliance.findings.length === 0 ? (
        <p className="text-muted-foreground text-sm">{t("jobs.workflow.noFindings")}</p>
      ) : (
        <div className="grid gap-4">
          {(["block", "warn"] as const).map((severity) => {
            const findings = job.compliance.findings.filter((finding) => finding.severity === severity);
            return findings.length > 0 ? (
              <div key={severity} className="grid gap-2">
                <h3 className="text-sm font-semibold">{t(`jobs.workflow.findingGroups.${severity}`)}</h3>
                <ul className="divide-y rounded-md border" data-testid={`job-findings-${severity}`}>
                  {findings.map((finding, index) => {
                    const target = jobFieldSource(job, finding.pointer, editable);
                    return (
                      <li
                        key={`${finding.pointer}:${finding.rule_id}:${finding.start ?? ""}`}
                        className="flex flex-wrap items-start justify-between gap-x-4 gap-y-1 px-3 py-2"
                        data-testid={`job-finding-${severity}-${index}`}
                      >
                        <div className="min-w-0 text-sm">
                          <p className="font-medium">{complianceFindingLabel(t, finding)}</p>
                          <p className="text-muted-foreground break-words" lang="en-US" {...USER_CONTENT}>
                            {finding.legal_reference}
                          </p>
                        </div>
                        {target ? (
                          <Button
                            type="button"
                            variant="link"
                            size="sm"
                            className="h-auto max-w-full text-left break-words whitespace-normal"
                            onClick={(event) =>
                              revealJobField(event.currentTarget, target.id, finding, target.savedText)
                            }
                            data-testid={`job-finding-${severity}-${index}-source`}
                          >
                            {finding.excerpt ? (
                              <span lang={job.language} {...USER_CONTENT}>
                                {finding.excerpt}
                              </span>
                            ) : (
                              t("jobs.workflow.viewField")
                            )}
                          </Button>
                        ) : null}
                      </li>
                    );
                  })}
                </ul>
              </div>
            ) : null;
          })}
        </div>
      )}
    </EditorSection>
  );
}
