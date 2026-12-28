import { useId, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { USER_CONTENT, useFormatDate } from "@/components/privacy/portal-format";
import { QueryError } from "@/components/shell/query-status";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { candidateDocumentsQueryOptions } from "@/lib/fast-apply";
import { onlineWrites } from "@/lib/not-sent";
import { selectResumeDocumentMutation, selectResumeErrorKey } from "@/lib/resume-matching";

/** Which accepted resume an application is read and scored from (spec §5.1a). */
export function ResumeChoice({
  unit,
  candidateId,
  applicationId,
  value,
  onSelected,
}: {
  unit: string;
  candidateId: string;
  applicationId: string;
  value: string | null;
  onSelected: () => Promise<unknown>;
}) {
  const { t } = useTranslation();
  const formatDate = useFormatDate();
  const client = useQueryClient();
  const id = useId();
  const documents = useQuery(candidateDocumentsQueryOptions(unit, candidateId));
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  const select = useMutation({
    ...selectResumeDocumentMutation(unit, applicationId, write),
    onSuccess: onSelected,
    // The document stopped being eligible after the list was read.
    onError: (error) => {
      if (isApiError(error) && error.status === 422) {
        return client.invalidateQueries({ queryKey: candidateDocumentsQueryOptions(unit, candidateId).queryKey });
      }
    },
  });
  if (documents.isError) {
    return (
      <QueryError
        error={documents.error}
        testId="resume-choice-load-error"
        message={t("jobs.fastApply.documents.loadFailed")}
        retryLabel={t("candidates.resume.retry")}
        onRetry={() => void documents.refetch()}
      />
    );
  }
  const accepted = documents.data?.items.filter(({ review_status }) => review_status === "accepted") ?? [];
  if (accepted.length === 0) return null;

  return (
    <div className="flex flex-col gap-1.5">
      <Label htmlFor={id}>{t("candidates.resume.choice")}</Label>
      <Select value={value ?? ""} onValueChange={(document) => select.mutate(document)} disabled={select.isPending}>
        <SelectTrigger id={id} className="w-full" data-testid="resume-choice">
          <SelectValue placeholder={t("candidates.resume.choosePlaceholder")} />
        </SelectTrigger>
        <SelectContent position="popper" className="max-h-72">
          {accepted.map((document) => (
            <SelectItem key={document.id} value={document.id} data-testid={`resume-choice-${document.id}`}>
              <bdi {...USER_CONTENT}>{document.file_name ?? t("jobs.fastApply.documents.resume")}</bdi>
              <span className="text-muted-foreground font-mono text-xs">{formatDate(document.created_at)}</span>
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      {select.isError ? (
        <p role="alert" className="text-destructive text-sm" data-testid="resume-choice-error">
          {t(selectResumeErrorKey(select.error))}
        </p>
      ) : null}
    </div>
  );
}
