import { useId } from "react";

import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import type { MeBusinessUnit, Membership, OrgRole } from "@/lib/team";

import { MembershipsEditor } from "./memberships-editor";

/**
 * The organization role and, for a `member`, one role per business unit: what an invitation gives
 * and what "Change access" edits (spec §6.1, §7.5). Owners and admins act in every unit, so they
 * take no memberships.
 */
export function AccessFields({
  roles,
  role,
  onRoleChange,
  units,
  memberships,
  onMembershipsChange,
  roleError,
}: {
  /** The roles the signed-in user may give. */
  roles: readonly OrgRole[];
  role: OrgRole;
  onRoleChange: (role: OrgRole) => void;
  units: readonly MeBusinessUnit[];
  memberships: readonly Membership[];
  onMembershipsChange: (memberships: Membership[]) => void;
  roleError?: string | undefined;
}) {
  const { t } = useTranslation();
  const hintId = useId();

  return (
    <>
      <FieldShell
        testId="org-role"
        label={t("settings.team.fields.orgRole")}
        hint={t(`settings.team.roleHints.${role}`)}
        error={roleError}
      >
        {(control) => (
          <Select value={role} onValueChange={(value) => onRoleChange(value as OrgRole)}>
            <SelectTrigger {...control} className="w-full" data-testid="field-org-role">
              <SelectValue />
            </SelectTrigger>
            <SelectContent position="popper" data-testid="org-role-options">
              {roles.map((option) => (
                <SelectItem key={option} value={option} data-testid={`org-role-option-${option}`}>
                  {t(`settings.roles.roleNames.${option}`)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        )}
      </FieldShell>
      {role === "member" ? (
        <div className="flex flex-col gap-2" data-testid="memberships-field">
          <p className="text-sm leading-none font-medium">{t("settings.team.fields.memberships")}</p>
          <p id={hintId} className="text-muted-foreground text-xs">
            {t("settings.team.memberships.hint")}
          </p>
          <MembershipsEditor units={units} value={memberships} onChange={onMembershipsChange} describedBy={hintId} />
        </div>
      ) : null}
    </>
  );
}
