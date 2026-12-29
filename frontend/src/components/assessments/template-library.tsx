import { useState } from "react";

import { useQuery } from "@tanstack/react-query";
import { getRouteApi } from "@tanstack/react-router";

import { FileSignature } from "lucide-react";
import { useTranslation } from "react-i18next";

import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { apiClient } from "@/lib/api-client";

import { TemplateEditor } from "./template-editor";
import { endpoint, kinds, type Template } from "./templates";

const route = getRouteApi("/_app/settings/assessments");
export function TemplateLibrary() {
  const { unit } = useActiveBusinessUnit();
  const me = useMe();
  return unit ? (
    <Library key={unit.id} unit={unit.id} manage={hasUnitPermission(me, unit.id, "assessments.manage")} />
  ) : null;
}

function Library({ unit, manage }: { unit: string; manage: boolean }) {
  const { t } = useTranslation();
  const { kind, archived } = route.useSearch();
  const navigate = route.useNavigate();
  const [editing, setEditing] = useState<Template | "new" | null>(null);
  const templates = useQuery({
    queryKey: ["assessment-templates", unit, kind, archived],
    queryFn: async ({ signal }) => {
      const items: Template[] = [];
      let cursor: string | undefined;
      do {
        const page = await apiClient.GET(endpoint, {
          params: { path: { business_unit_id: unit }, query: { kind, include_archived: archived, cursor, limit: 100 } },
          signal,
        });
        items.push(...page.items);
        cursor = page.next_cursor ?? undefined;
      } while (cursor);
      return items;
    },
  });
  if (templates.isError)
    return (
      <QueryError
        error={templates.error}
        testId="templates-error"
        message={t("assessments.loadFailed")}
        retryLabel={t("assessments.retry")}
        onRetry={() => templates.refetch()}
      />
    );
  const create = manage && (
    <Button data-testid="template-new" onClick={() => setEditing("new")}>
      {t("assessments.create")}
    </Button>
  );
  return (
    <div data-testid="page-assessments">
      <PageHeader
        title={t("nav.settingsAssessments")}
        description={t("assessments.description")}
        actions={templates.data?.length === 0 ? null : create}
      />
      <div className="mb-4 flex flex-wrap items-center gap-3">
        <Select
          value={kind ?? "all"}
          onValueChange={(value) =>
            navigate({
              search: { archived, kind: kinds.find((item) => item === value) },
            })
          }
        >
          <SelectTrigger data-testid="templates-kind" aria-label={t("assessments.kind")}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="all" data-testid="templates-kind-all">
              {t("assessments.all")}
            </SelectItem>
            {kinds.map((item) => (
              <SelectItem key={item} value={item} data-testid={`templates-kind-${item}`}>
                {t(`assessments.kinds.${item}`)}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <div className="flex items-center gap-2">
          <Checkbox
            id="templates-archived"
            data-testid="templates-archived"
            checked={archived ?? false}
            onCheckedChange={(checked) => navigate({ search: { kind, archived: checked === true } })}
          />
          <Label htmlFor="templates-archived">{t("assessments.showArchived")}</Label>
        </div>
      </div>
      {!templates.data ? (
        <QueryLoading testId="templates-loading" label={t("nav.settingsAssessments")} />
      ) : templates.data.length === 0 ? (
        <EmptyState
          icon={FileSignature}
          title={t("assessments.empty")}
          description={t("assessments.description")}
          action={create}
        />
      ) : (
        <div className="bg-card shadow-card rounded-xl border">
          <Table>
            <TableHeader>
              <TableRow>
                {(["title", "kind", "minutes", "questions"] as const).map((key) => (
                  <TableHead key={key}>{t(`assessments.${key}`)}</TableHead>
                ))}
              </TableRow>
            </TableHeader>
            <TableBody>
              {templates.data.map((item) => (
                <TableRow key={item.id} data-testid={`template-row-${item.id}`}>
                  <TableCell>
                    <Button
                      variant="link"
                      size="xs"
                      data-testid={`template-open-${item.id}`}
                      onClick={() => setEditing(item)}
                    >
                      {item.title}
                    </Button>
                    {item.archived_at && <Badge variant="outline">{t("assessments.archived")}</Badge>}
                  </TableCell>
                  <TableCell>{t(`assessments.kinds.${item.kind}`)}</TableCell>
                  <TableCell className="tabular-nums">
                    {item.time_limit_minutes ?? t("assessments.unlimited")}
                  </TableCell>
                  <TableCell className="tabular-nums">{item.questions.length}</TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        </div>
      )}
      {editing && (
        <TemplateEditor
          unit={unit}
          initial={editing === "new" ? undefined : editing}
          canManage={manage}
          onClose={() => setEditing(null)}
        />
      )}
    </div>
  );
}
