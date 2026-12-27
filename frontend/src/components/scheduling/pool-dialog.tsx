import { type FormEvent, useEffect, useId, useRef, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { ArrowDown, ArrowUp, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { FieldShell } from "@/components/forms/field-shell";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { isWriteOutcomeUnknown } from "@/lib/api-client";
import {
  ALLOCATIONS,
  createPool,
  type InterviewerPool,
  MAX_MEMBERS,
  moveMember,
  poolCandidatesQuery,
  poolChanges,
  poolDraft,
  poolErrors,
  poolsKey,
  updatePool,
} from "@/lib/scheduling/pools";
import { fieldErrorKey } from "@/lib/server-errors";

/** Creates a pool, or edits `pool`. Mounted only while open, so it starts from the pool as it is. */
export function PoolDialog({
  unit,
  pool,
  onClose,
}: {
  unit: string;
  pool: InterviewerPool | null;
  onClose: () => void;
}) {
  const { t, i18n } = useTranslation();
  const client = useQueryClient();
  const addId = useId();
  const candidates = useQuery(poolCandidatesQuery(unit));
  const [draft, setStored] = useState(() => poolDraft(pool));
  // After a save with an unknown outcome, the server may hold that draft and not the pool we opened.
  const [unconfirmed, setUnconfirmed] = useState(false);
  const save = useMutation({
    mutationFn: async (sent: typeof draft) => {
      if (!pool) {
        return createPool(unit, { name: sent.name, allocation: sent.allocation, member_user_ids: sent.members });
      }
      return updatePool(unit, pool.id, poolChanges(pool, sent, unconfirmed));
    },
    networkMode: "always",
    onError: (error) => {
      if (isWriteOutcomeUnknown(error)) setUnconfirmed(true);
    },
    onSettled: () => client.invalidateQueries({ queryKey: poolsKey(unit) }),
  });
  // A refusal describes what was sent, so it goes once the draft changes.
  const setDraft = (next: typeof draft) => {
    setStored(next);
    if (save.isError) save.reset();
  };
  const errors = poolErrors(save.error, save.variables?.members ?? []);
  const known = errors.name !== undefined || errors.members !== undefined || Object.keys(errors.member).length > 0;
  const message = (code: string | undefined) => (code === undefined ? undefined : t(fieldErrorKey(i18n, code)));

  // A member can have left the unit since: the pool still says their name.
  const names = new Map<string, string>(pool?.members.map(({ user }) => [user.id, user.display_name]));
  for (const member of candidates.data ?? []) {
    const name = member.display_name ?? member.email;
    if (name) names.set(member.user_id, name);
  }
  const nameOf = (id: string) => names.get(id) ?? t("settings.interviewerPools.unnamed");
  const addable = (candidates.data ?? []).filter((member) => !draft.members.includes(member.user_id));

  // Moving a row can take the focus from its button, so give it back.
  const focus = useRef<string | null>(null);
  const list = useRef<HTMLOListElement>(null);
  useEffect(() => {
    if (focus.current) list.current?.querySelector<HTMLElement>(`[data-testid="${focus.current}"]`)?.focus();
    focus.current = null;
  });
  const move = (index: number, by: -1 | 1, testId: string) => {
    focus.current = testId;
    setDraft({ ...draft, members: moveMember(draft.members, index, by) });
  };

  const submit = (event: FormEvent) => {
    event.preventDefault();
    // Passed here, so a late answer to a cancelled dialog closes nothing.
    save.mutate(draft, { onSuccess: onClose });
  };

  return (
    <Dialog open onOpenChange={(open) => (open ? undefined : onClose())}>
      <DialogContent
        className="top-1/2 max-h-[calc(100dvh-2rem)] -translate-y-1/2 gap-4 overflow-y-auto p-6"
        data-testid="pool-dialog"
      >
        <div className="space-y-2">
          <DialogTitle>{t(`settings.interviewerPools.${pool ? "editTitle" : "createTitle"}`)}</DialogTitle>
          <DialogDescription>{t("settings.interviewerPools.formDescription")}</DialogDescription>
        </div>
        <form noValidate onSubmit={submit} className="space-y-4">
          <FieldShell testId="pool-name" label={t("settings.interviewerPools.name")} error={message(errors.name)}>
            {(field) => (
              <Input
                {...field}
                autoComplete="off"
                value={draft.name}
                data-testid="pool-name"
                onChange={(event) => setDraft({ ...draft, name: event.target.value })}
              />
            )}
          </FieldShell>
          <fieldset className="space-y-2">
            <legend className="text-sm font-medium">{t("settings.interviewerPools.allocation")}</legend>
            {ALLOCATIONS.map((allocation) => (
              <label key={allocation} className="flex items-start gap-3 rounded-md border p-3">
                <input
                  type="radio"
                  name="allocation"
                  className="accent-primary mt-1"
                  checked={draft.allocation === allocation}
                  data-testid={`pool-allocation-${allocation}`}
                  onChange={() => setDraft({ ...draft, allocation })}
                />
                <span>
                  <span className="block text-sm font-medium">
                    {t(`settings.interviewerPools.allocations.${allocation}.label`)}
                  </span>
                  <span className="text-muted-foreground block text-sm">
                    {t(`settings.interviewerPools.allocations.${allocation}.explanation`)}
                  </span>
                </span>
              </label>
            ))}
          </fieldset>
          <div className="space-y-2">
            <Label htmlFor={addId}>{t("settings.interviewerPools.members")}</Label>
            {draft.members.length > 0 ? (
              <ol ref={list} className="divide-y rounded-md border">
                {draft.members.map((id, index) => (
                  <li key={id} className="px-3 py-1" data-testid="pool-form-member" data-user={id}>
                    <div className="flex items-center gap-1">
                      <PersonAvatar id={id} name={names.get(id)} size="sm" className="mr-1" />
                      <bdi {...USER_CONTENT} className="min-w-0 flex-1 truncate text-sm">
                        {nameOf(id)}
                      </bdi>
                      {([-1, 1] as const).map((by) => {
                        const up = by === -1;
                        const Icon = up ? ArrowUp : ArrowDown;
                        const testId = `pool-move-${up ? "up" : "down"}-${id}`;
                        return (
                          <Button
                            key={by}
                            type="button"
                            variant="ghost"
                            size="icon-xs"
                            className="aria-disabled:opacity-50"
                            aria-disabled={index === (up ? 0 : draft.members.length - 1)}
                            aria-label={t(`settings.interviewerPools.${up ? "moveUp" : "moveDown"}`, {
                              name: nameOf(id),
                            })}
                            data-testid={testId}
                            onClick={() => move(index, by, testId)}
                          >
                            <Icon size={16} strokeWidth={1.75} aria-hidden="true" />
                          </Button>
                        );
                      })}
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon-xs"
                        aria-label={t("settings.interviewerPools.remove", { name: nameOf(id) })}
                        data-testid={`pool-remove-${id}`}
                        onClick={() => setDraft({ ...draft, members: draft.members.filter((other) => other !== id) })}
                      >
                        <X size={16} strokeWidth={1.75} aria-hidden="true" />
                      </Button>
                    </div>
                    {errors.member[id] !== undefined ? (
                      <p role="alert" className="text-destructive text-xs font-medium" data-testid="pool-member-error">
                        {message(errors.member[id])}
                      </p>
                    ) : null}
                  </li>
                ))}
              </ol>
            ) : null}
            <Select
              value=""
              disabled={addable.length === 0 || draft.members.length >= MAX_MEMBERS}
              onValueChange={(id) => setDraft({ ...draft, members: [...draft.members, id] })}
            >
              <SelectTrigger id={addId} className="w-full" data-testid="pool-add-member">
                <SelectValue placeholder={t("settings.interviewerPools.addMember")} />
              </SelectTrigger>
              <SelectContent>
                {addable.map((member) => (
                  <SelectItem key={member.user_id} value={member.user_id} data-testid={`pool-option-${member.user_id}`}>
                    <bdi {...USER_CONTENT}>{nameOf(member.user_id)}</bdi>
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            {candidates.isError ? (
              <p role="alert" className="text-destructive text-sm" data-testid="pool-candidates-error">
                {t("settings.interviewerPools.candidatesError")}{" "}
                <Button type="button" variant="outline" size="xs" onClick={() => void candidates.refetch()}>
                  {t("settings.interviewerPools.retry")}
                </Button>
              </p>
            ) : null}
            {errors.members !== undefined ? (
              <p role="alert" className="text-destructive text-xs font-medium" data-testid="field-pool-members-error">
                {message(errors.members)}
              </p>
            ) : null}
          </div>
          {save.isError && !known ? (
            <p role="alert" className="text-destructive text-sm" data-testid="pool-save-error">
              {t(`settings.interviewerPools.${isWriteOutcomeUnknown(save.error) ? "unconfirmed" : "saveError"}`)}
            </p>
          ) : null}
          <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
            <Button type="button" variant="outline" onClick={onClose}>
              {t("settings.interviewerPools.cancel")}
            </Button>
            <Button
              type="submit"
              disabled={
                save.isPending || (pool !== null && Object.keys(poolChanges(pool, draft, unconfirmed)).length === 0)
              }
              data-testid="pool-save"
            >
              {t(`settings.interviewerPools.${pool ? "save" : "create"}`)}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
