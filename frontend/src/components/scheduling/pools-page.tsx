import { useId, useRef, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { Archive, CalendarSearch, Pencil, Plus, Users } from "lucide-react";
import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Label } from "@/components/ui/label";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { isWriteOutcomeUnknown } from "@/lib/api-client";
import { archivePool, type InterviewerPool, poolsKey, poolsQuery } from "@/lib/scheduling/pools";

import { PoolAvailabilitySheet } from "./pool-availability";
import { PoolDialog } from "./pool-dialog";

/** `/settings/interviewer-pools` (spec S5 item 2), for the active business unit. */
export function PoolsPage() {
  const { unit } = useActiveBusinessUnit();
  const me = useMe();
  // Keyed by unit: an open dialog never carries over to another unit.
  return unit ? (
    <UnitPools key={unit.id} unit={unit.id} canManage={hasUnitPermission(me, unit.id, "scheduling.manage")} />
  ) : null;
}

function UnitPools({ unit, canManage }: { unit: string; canManage: boolean }) {
  const { t } = useTranslation();
  const archivedId = useId();
  const [showArchived, setShowArchived] = useState(false);
  const [editing, setEditing] = useState<InterviewerPool | "new" | null>(null);
  const [archiving, setArchiving] = useState<InterviewerPool | null>(null);
  const [previewing, setPreviewing] = useState<InterviewerPool | null>(null);
  const previewButton = useRef<HTMLElement | null>(null);
  const pools = useQuery(poolsQuery(unit, showArchived));
  const create = canManage ? (
    <Button data-testid="pool-create" onClick={() => setEditing("new")}>
      <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
      {t("settings.interviewerPools.createTitle")}
    </Button>
  ) : null;

  return (
    <div data-testid="page-interviewer-pools">
      <PageHeader
        title={t("settings.interviewerPools.title")}
        description={t("settings.interviewerPools.description")}
        actions={pools.data?.length === 0 ? null : create}
      />
      <div className="mb-3 flex items-center gap-2">
        <Checkbox
          id={archivedId}
          checked={showArchived}
          data-testid="pools-show-archived"
          onCheckedChange={(checked) => setShowArchived(checked === true)}
        />
        <Label htmlFor={archivedId}>{t("settings.interviewerPools.showArchived")}</Label>
      </div>
      {pools.data ? (
        pools.data.length === 0 ? (
          <div data-testid="pools-empty">
            <EmptyState
              icon={Users}
              title={t("settings.interviewerPools.emptyTitle")}
              description={t("settings.interviewerPools.emptyDescription")}
              action={create}
            />
          </div>
        ) : (
          <ul className="space-y-3">
            {pools.data.map((pool) => (
              <PoolCard
                key={pool.id}
                pool={pool}
                canManage={canManage}
                edit={() => setEditing(pool)}
                archive={() => setArchiving(pool)}
                preview={(button) => {
                  previewButton.current = button;
                  setPreviewing(pool);
                }}
              />
            ))}
          </ul>
        )
      ) : pools.isError ? (
        <QueryError
          error={pools.error}
          testId="pools-error"
          message={t("settings.interviewerPools.loadError")}
          retryLabel={t("settings.interviewerPools.retry")}
          onRetry={() => void pools.refetch()}
        />
      ) : (
        <QueryLoading testId="pools-loading" label={t("settings.interviewerPools.loading")} />
      )}
      {previewing ? (
        <PoolAvailabilitySheet
          unit={unit}
          pool={previewing}
          returnFocus={previewButton}
          onClose={() => setPreviewing(null)}
        />
      ) : null}
      {editing && canManage ? (
        <PoolDialog unit={unit} pool={editing === "new" ? null : editing} onClose={() => setEditing(null)} />
      ) : null}
      {archiving && canManage ? (
        <ArchiveDialog unit={unit} pool={archiving} onClose={() => setArchiving(null)} />
      ) : null}
    </div>
  );
}

function PoolCard({
  pool,
  canManage,
  edit,
  archive,
  preview,
}: {
  pool: InterviewerPool;
  canManage: boolean;
  edit: () => void;
  archive: () => void;
  preview: (button: HTMLElement) => void;
}) {
  const { t } = useTranslation();
  const archived = pool.archived_at !== null;
  return (
    <li className="bg-card rounded-md border p-4" data-testid="pool-card" data-pool={pool.id}>
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="font-display min-w-0 font-semibold break-words">
          <bdi {...USER_CONTENT}>{pool.name}</bdi>
        </h2>
        <Badge variant="outline">{t(`settings.interviewerPools.allocations.${pool.allocation}.label`)}</Badge>
        {archived ? <Badge variant="secondary">{t("settings.interviewerPools.archived")}</Badge> : null}
        {archived ? null : (
          <div className="ml-auto flex flex-wrap gap-2">
            <Button
              variant="outline"
              size="sm"
              data-testid="pool-preview"
              onClick={(event) => preview(event.currentTarget)}
            >
              <CalendarSearch size={16} strokeWidth={1.75} aria-hidden="true" />
              {t("settings.interviewerPools.preview.open")}
            </Button>
            {canManage ? (
              <>
                <Button variant="outline" size="sm" data-testid="pool-edit" onClick={edit}>
                  <Pencil size={16} strokeWidth={1.75} aria-hidden="true" />
                  {t("settings.interviewerPools.edit")}
                </Button>
                <Button variant="outline" size="sm" data-testid="pool-archive" onClick={archive}>
                  <Archive size={16} strokeWidth={1.75} aria-hidden="true" />
                  {t("settings.interviewerPools.archive")}
                </Button>
              </>
            ) : null}
          </div>
        )}
      </div>
      <ol className="mt-3 divide-y border-t">
        {[...pool.members]
          .sort((a, b) => a.position - b.position)
          .map((member) => (
            <li
              key={member.user.id}
              className="flex flex-wrap items-center justify-between gap-2 py-2"
              data-testid="pool-member"
              data-user={member.user.id}
            >
              <div className="flex min-w-0 items-center gap-2">
                <PersonAvatar id={member.user.id} name={member.user.display_name} size="sm" />
                <bdi {...USER_CONTENT} className="min-w-0 text-sm break-words">
                  {member.user.display_name}
                </bdi>
              </div>
              <Badge
                variant={member.eligibility === "eligible" ? "outline" : "secondary"}
                data-testid="pool-eligibility"
                data-eligibility={member.eligibility}
              >
                {t(`settings.interviewerPools.eligibility.${member.eligibility}`)}
              </Badge>
            </li>
          ))}
      </ol>
    </li>
  );
}

function ArchiveDialog({ unit, pool, onClose }: { unit: string; pool: InterviewerPool; onClose: () => void }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const archive = useMutation({
    mutationFn: () => archivePool(unit, pool.id),
    networkMode: "always",
    onSettled: () => client.invalidateQueries({ queryKey: poolsKey(unit) }),
  });
  return (
    <AlertDialog open onOpenChange={(open) => (open ? undefined : onClose())}>
      <AlertDialogContent data-testid="pool-archive-dialog">
        <AlertDialogHeader>
          <AlertDialogTitle>{t("settings.interviewerPools.archiveTitle")}</AlertDialogTitle>
          <AlertDialogDescription>{t("settings.interviewerPools.archiveDescription")}</AlertDialogDescription>
        </AlertDialogHeader>
        {archive.isError ? (
          <p role="alert" className="text-destructive text-sm" data-testid="pool-archive-error">
            {t(`settings.interviewerPools.${isWriteOutcomeUnknown(archive.error) ? "unconfirmed" : "saveError"}`)}
          </p>
        ) : null}
        <AlertDialogFooter>
          <AlertDialogCancel>{t("settings.interviewerPools.cancel")}</AlertDialogCancel>
          <Button
            disabled={archive.isPending}
            data-testid="pool-archive-confirm"
            onClick={() => archive.mutate(undefined, { onSuccess: onClose })}
          >
            {t("settings.interviewerPools.archive")}
          </Button>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
