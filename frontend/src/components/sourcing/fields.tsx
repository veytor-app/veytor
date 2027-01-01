import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { isApiError } from "@/lib/api-client";
import { writeFailureKey } from "@/lib/not-sent";
import { fieldErrorKey } from "@/lib/server-errors";

export function Choice<T extends string>({
  id,
  label,
  value,
  options,
  change,
  error,
  display,
}: {
  id: string;
  label: string;
  value: T;
  display?: (item: T) => string;
  options: readonly T[];
  change: (value: T) => void;
  error?: string | undefined;
}) {
  return (
    <FieldShell testId={`sourcing-${id}`} label={label} error={error}>
      {(control) => (
        <Select
          value={value}
          onValueChange={(next) => {
            const selected = options.find((item) => item === next);
            if (selected) change(selected);
          }}
        >
          <SelectTrigger {...control} className="w-full" data-testid={`sourcing-${id}`}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {options.map((item) => (
              <SelectItem key={item} value={item} data-testid={`sourcing-${id}-${item}`}>
                {display?.(item) ?? item}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      )}
    </FieldShell>
  );
}

export function useWriteErrors(error: unknown) {
  const { t, i18n } = useTranslation();
  const problem = isApiError(error) ? error : undefined;
  function field(path: string) {
    const issue = problem?.errors?.find((item) => item.pointer === path || item.pointer.startsWith(`${path}/`));
    if (!issue) return;
    if (issue.code === "candidate.identity_required") return t("sourcing.keys");
    if (issue.code?.startsWith("compliance."))
      return t(`jobs.workflow.rules.${issue.code.slice(11)}`, { defaultValue: t("sourcing.guardrail") });
    return t(fieldErrorKey(i18n, issue.code));
  }
  const conflict = problem?.type === "urn:talvoro:problem:candidate-key-held";
  const message =
    error != null &&
    t(
      conflict
        ? "sourcing.conflict"
        : problem?.type === "urn:talvoro:problem:job-state-conflict"
          ? "sourcing.closed"
          : problem?.status === 422
            ? "sourcing.invalid"
            : writeFailureKey(error, "sourcing.failed"),
    );
  return { field, conflict, message };
}
