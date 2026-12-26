import type { ReactNode } from "react";

import { useTranslation } from "react-i18next";

import type { ApiError } from "@/lib/api-client";
import type { Job } from "@/lib/jobs/api";
import { fieldErrorKey } from "@/lib/server-errors";

import { complianceFindingLabel, jobFieldSource } from "./job-compliance";

type Target = NonNullable<ReturnType<typeof jobFieldSource>>;
type Finding = Job["compliance"]["findings"][number];

/** What a `422 job-not-ready` says is missing, one line for each field and code. */
export function JobNotReady({
  error,
  job,
  title,
  editable = false,
  renderTarget,
}: {
  error: ApiError;
  /** Without it, no field can be named. */
  job: Job | undefined;
  title: string;
  editable?: boolean;
  /** How to show the field an item is about; its name as text by default. */
  renderTarget?: (target: Target, finding: Finding | undefined) => ReactNode;
}) {
  const { t, i18n } = useTranslation();
  const issues = new Map((error.errors ?? []).map((issue) => [JSON.stringify([issue.pointer, issue.code]), issue]));
  return (
    <div role="alert" className="rounded-md border p-3 text-sm" data-testid="job-not-ready">
      <p className="font-semibold">{title}</p>
      <ul className="list-disc space-y-1 ps-5">
        {Array.from(issues, ([key, { code, pointer }]) => {
          const finding = job?.compliance.findings.find(
            (candidate) => candidate.code === code && candidate.pointer === pointer,
          );
          const target = job ? jobFieldSource(job, pointer, editable) : undefined;
          const message = finding
            ? complianceFindingLabel(t, finding)
            : code?.startsWith("compliance.")
              ? t("jobs.workflow.checkCompliance")
              : t(fieldErrorKey(i18n, code));
          return (
            <li key={key}>
              {message}
              {target ? (
                renderTarget ? (
                  renderTarget(target, finding)
                ) : (
                  <span className="text-muted-foreground ms-2">{t(target.label, { number: target.number })}</span>
                )
              ) : null}
            </li>
          );
        })}
      </ul>
    </div>
  );
}
