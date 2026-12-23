import { useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { CircleAlert, Info } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import {
  accessChange,
  changeUserAccess,
  lockedMemberships,
  type MeBusinessUnit,
  type Membership,
  type OrgRole,
  type TeamUser,
} from "@/lib/team";

import { AccessFields } from "./access-fields";
import { teamErrorKey } from "./team-errors";

/**
 * Changes a user's organization role and business unit memberships (spec §7.5, §11 S7 AC 1).
 * Only what changed is sent: the role with `PATCH /v1/users/{id}`, then, for a member, the whole
 * membership set with `PUT /v1/users/{id}/memberships`. Memberships in archived units cannot be sent
 * again, so the form says when a change would remove them.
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
  const [role, setRole] = useState<OrgRole>(user.org_role);
  const [memberships, setMemberships] = useState<Membership[]>(user.memberships);
  // A user's current role is always shown, even one the signed-in user could not give.
  const roleOptions = roles.includes(user.org_role) ? roles : [user.org_role, ...roles];
  const hasLockedMemberships = lockedMemberships(user, units).length > 0;

  const mutation = useMutation({
    mutationFn: () => changeUserAccess(queryClient, user.id, accessChange(user, role, memberships, units)),
    onSuccess: onDone,
  });
  const error = mutation.isError ? t(teamErrorKey(i18n, mutation.error, "settings.team.errors.lastOwner")) : null;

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
        <div className="flex justify-end gap-2 pt-2">
          <Button type="button" variant="outline" onClick={onDone} data-testid="edit-access-cancel">
            {t("settings.team.editAccess.cancel")}
          </Button>
          <Button type="submit" disabled={mutation.isPending} data-testid="edit-access-submit">
            {mutation.isPending ? t("settings.team.editAccess.saving") : t("settings.team.editAccess.save")}
          </Button>
        </div>
      </form>
    </DialogContent>
  );
}
