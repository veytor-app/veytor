import { useRef, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { CircleAlert, Info } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { apiClient, isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { assertOnline, isNotSent } from "@/lib/not-sent";
import { bindToIdentity } from "@/lib/session";
import {
  accessChange,
  changeUserAccess,
  lockedMemberships,
  type MeBusinessUnit,
  type Membership,
  type OrgRole,
  type TeamUser,
  USER_ACCESS_CHANGED_TYPE,
  USERS_QUERY_KEY,
} from "@/lib/team";

import { AccessFields } from "./access-fields";
import { teamErrorKey } from "./team-errors";

/**
 * Changes a user's organization role and business unit memberships (spec §7.5, §11 S7 AC 1).
 * Only what changed is sent: the role with `PATCH /v1/users/{id}`, then, for a member, the whole
 * membership set with `PUT /v1/users/{id}/memberships`. Memberships in archived units cannot be sent
 * again, so the form says when a change would remove them.
 *
 * Every save carries the access version of the record the form shows: the one it was opened with,
 * never one a background read brought in later. When the server refuses it as out of date, or the
 * answer to a save is lost, the form reads the user again and shows what is stored. Nothing is sent
 * again until the person saves.
 */
export function EditAccessDialog({
  user,
  onClose,
  roles,
  units,
}: {
  user: TeamUser | null;
  onClose: () => void;
  roles: readonly OrgRole[];
  units: readonly MeBusinessUnit[];
}) {
  return (
    <Dialog open={user !== null} onOpenChange={(open) => (open ? undefined : onClose())}>
      {user ? <EditAccessForm key={user.id} user={user} onDone={onClose} roles={roles} units={units} /> : null}
    </Dialog>
  );
}

function EditAccessForm({
  user,
  onDone,
  roles,
  units,
}: {
  user: TeamUser;
  onDone: () => void;
  roles: readonly OrgRole[];
  units: readonly MeBusinessUnit[];
}) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  // The record the form edits.
  const [base, setBase] = useState(user);
  const [role, setRole] = useState<OrgRole>(user.org_role);
  const [memberships, setMemberships] = useState<Membership[]>(user.memberships);
  // A user's current role is always shown, even one the signed-in user could not give.
  const roleOptions = roles.includes(base.org_role) ? roles : [base.org_role, ...roles];
  const hasLockedMemberships = lockedMemberships(base, units).length > 0;

  // What the last save left to say, and whether the form still waits for the stored access.
  const [outOfDate, setOutOfDate] = useState<"changed" | "unconfirmed" | null>(null);
  const [unread, setUnread] = useState(false);
  // The new read no longer has this person: there is nothing to show or to save.
  const [gone, setGone] = useState(false);

  async function readStoredAccess() {
    // A late answer must not fill the cache of whoever signed in meanwhile.
    const sameIdentity = bindToIdentity();
    try {
      const { users } = await apiClient.GET("/v1/users");
      sameIdentity(() => {
        queryClient.setQueryData(USERS_QUERY_KEY, users);
        const stored = users.find((candidate) => candidate.id === base.id);
        if (!stored) {
          setGone(true);
          setUnread(false);
          return;
        }
        setBase(stored);
        setRole(stored.org_role);
        setMemberships(stored.memberships);
        setUnread(false);
      });
    } catch {
      sameIdentity(() => setUnread(true));
    }
  }
  const reload = useMutation({ mutationFn: readStoredAccess });

  // The user as a role change that went through answered it.
  const roleStored = useRef<TeamUser | null>(null);
  const mutation = useMutation({
    mutationFn: async () => {
      roleStored.current = null;
      // No earlier lost answer is remembered: the form has read the stored access since, or Save is off.
      assertOnline();
      return changeUserAccess(queryClient, base.id, accessChange(base, role, memberships, units), {
        accessVersion: base.access_version,
        onRoleStored: (stored) => {
          roleStored.current = stored;
        },
      });
    },
    onMutate: () => setOutOfDate(null),
    onSuccess: onDone,
    onError: async (error) => {
      // The memberships can still be refused after the role was stored: the next save starts there.
      if (roleStored.current) setBase(roleStored.current);
      const changed = isApiError(error) && error.type === USER_ACCESS_CHANGED_TYPE;
      if (changed || isWriteOutcomeUnknown(error)) {
        setOutOfDate(changed ? "changed" : "unconfirmed");
        await readStoredAccess();
      }
    },
  });
  const error = (() => {
    if (outOfDate) {
      const stored = gone ? "gone" : !unread && !mutation.isPending ? "shown" : null;
      const message = t(`settings.team.editAccess.${outOfDate}`);
      return stored ? `${message} ${t(`settings.team.editAccess.${stored}`)}` : message;
    }
    if (!mutation.isError) return null;
    if (isNotSent(mutation.error)) return t("errors.notSent");
    return t(teamErrorKey(i18n, mutation.error, "settings.team.errors.lastOwner"));
  })();

  return (
    <DialogContent className="top-[8%] max-h-[84vh] overflow-y-auto" data-testid="edit-access-dialog">
      <form
        noValidate
        onSubmit={(event) => {
          event.preventDefault();
          mutation.mutate();
        }}
        data-testid="edit-access-form"
        className="flex flex-col gap-4 p-6"
      >
        <div className="flex flex-col gap-1">
          <DialogTitle>{t("settings.team.editAccess.title", { name: user.display_name })}</DialogTitle>
          <DialogDescription>{t("settings.team.editAccess.description")}</DialogDescription>
        </div>
        <AccessFields
          roles={roleOptions}
          role={role}
          onRoleChange={setRole}
          units={units}
          memberships={memberships}
          onMembershipsChange={setMemberships}
        />
        {hasLockedMemberships ? (
          <p data-testid="edit-access-archived-note" className="text-muted-foreground flex items-start gap-2 text-sm">
            <Info size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
            {t("settings.team.editAccess.archivedNote")}
          </p>
        ) : null}
        {error ? (
          <p
            role="alert"
            data-testid="edit-access-error"
            className="text-destructive flex items-start gap-2 text-sm font-medium"
          >
            <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
            {error}
          </p>
        ) : null}
        {unread ? (
          <div className="flex flex-col items-start gap-2 text-sm" data-testid="edit-access-unread">
            <p className="text-muted-foreground">{t("settings.team.editAccess.unread")}</p>
            <Button
              type="button"
              variant="outline"
              size="sm"
              disabled={reload.isPending}
              onClick={() => reload.mutate()}
              data-testid="edit-access-reload"
            >
              {t("settings.team.retry")}
            </Button>
          </div>
        ) : null}
        <div className="flex justify-end gap-2 pt-2">
          <Button type="button" variant="outline" onClick={onDone} data-testid="edit-access-cancel">
            {t("settings.team.editAccess.cancel")}
          </Button>
          <Button type="submit" disabled={mutation.isPending || unread || gone} data-testid="edit-access-submit">
            {mutation.isPending ? t("settings.team.editAccess.saving") : t("settings.team.editAccess.save")}
          </Button>
        </div>
      </form>
    </DialogContent>
  );
}
