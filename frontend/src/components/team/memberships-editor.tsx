import { useTranslation } from "react-i18next";

import { ExternalClientBadge } from "@/components/business-units/external-client-badge";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { useMe } from "@/lib/access";
import {
  assignableUnitRoles,
  isInertMembership,
  type MeBusinessUnit,
  type Membership,
  type UnitRole,
} from "@/lib/team";

/** A unit's name and country code: the organization's data, not app copy. */
const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

/** The select value for "no access in this unit"; Radix selects cannot hold an empty value. */
const NO_ACCESS = "none";

/**
 * One business unit role per unit for a `member` (spec §5.4): every unit the signed-in user can
 * read and that is not archived, each with "No access" or a role. `client_reviewer` is offered
 * only in an external-client unit with `white_label_rpo` (`assignableUnitRoles`). A role the
 * license no longer allows stays visible, marked inactive.
 */
export function MembershipsEditor({
  units,
  value,
  onChange,
  describedBy,
}: {
  units: readonly MeBusinessUnit[];
  value: readonly Membership[];
  onChange: (memberships: Membership[]) => void;
  describedBy?: string;
}) {
  const { t } = useTranslation();
  const me = useMe();

  if (units.length === 0) {
    return (
      <p data-testid="memberships-none" className="text-muted-foreground text-sm">
        {t("settings.team.memberships.noUnits")}
      </p>
    );
  }

  const roleIn = (unitId: string) => value.find((membership) => membership.business_unit_id === unitId)?.role;
  const setRole = (unitId: string, role: UnitRole | null) => {
    const others = value.filter((membership) => membership.business_unit_id !== unitId);
    onChange(role ? [...others, { business_unit_id: unitId, role }] : others);
  };

  return (
    <ul
      data-testid="memberships-editor"
      aria-describedby={describedBy}
      className="divide-border divide-y rounded-md border"
    >
      {units.map((unit) => {
        const current = roleIn(unit.id);
        const roles = assignableUnitRoles(me, unit);
        return (
          <li
            key={unit.id}
            data-testid={`membership-${unit.id}`}
            className="flex flex-wrap items-center justify-between gap-x-3 gap-y-2 px-3 py-2"
          >
            <span className="flex min-w-0 flex-1 basis-56 items-center gap-2 text-sm">
              <span className="truncate font-medium" data-testid="membership-unit-name" {...USER_CONTENT}>
                {unit.name}
              </span>
              <span className="text-muted-foreground font-mono text-xs tabular-nums" {...USER_CONTENT}>
                {unit.country_code}
              </span>
              {unit.is_external_client ? <ExternalClientBadge /> : null}
            </span>
            <Select
              value={current ?? NO_ACCESS}
              onValueChange={(selected) => setRole(unit.id, selected === NO_ACCESS ? null : (selected as UnitRole))}
            >
              <SelectTrigger
                size="sm"
                className="ml-auto min-w-44 shrink-0"
                aria-label={t("settings.team.memberships.roleIn", { name: unit.name })}
                data-testid={`membership-role-${unit.id}`}
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent position="popper" data-testid={`membership-options-${unit.id}`}>
                <SelectItem value={NO_ACCESS} data-testid={`membership-option-${unit.id}-none`}>
                  {t("settings.team.memberships.noAccess")}
                </SelectItem>
                {current && isInertMembership(me, { role: current }) ? (
                  <SelectItem value={current} disabled data-testid={`membership-option-${unit.id}-${current}`}>
                    {t("settings.team.access.inactiveRole", { role: t(`settings.roles.roleNames.${current}`) })}
                  </SelectItem>
                ) : null}
                {roles.map((role) => (
                  <SelectItem key={role} value={role} data-testid={`membership-option-${unit.id}-${role}`}>
                    {t(`settings.roles.roleNames.${role}`)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </li>
        );
      })}
    </ul>
  );
}
