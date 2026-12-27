import { useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { Ban, MailPlus, MoreHorizontal, RotateCw, ShieldCheck, Trash2, UserCheck } from "lucide-react";
import { useTranslation } from "react-i18next";

import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { useMe } from "@/lib/access";
import { assertOnline } from "@/lib/not-sent";
import { resolveLocale } from "@/lib/preferences";
import {
  assignableOrgRoles,
  canManageRole,
  type Invitation,
  invitationsQueryOptions,
  isInertMembership,
  type MeBusinessUnit,
  type Membership,
  membershipUnits,
  type OrgRole,
  resendInvitation,
  revokeInvitation,
  setUserActive,
  type TeamUser,
  teamAbilities,
  usersQueryOptions,
} from "@/lib/team";
import { cn } from "@/lib/utils";

import { ConfirmDialog, type ConfirmRequest } from "./confirm-dialog";
import { EditAccessDialog } from "./edit-access-dialog";
import { InviteDialog } from "./invite-dialog";
import { teamErrorKey } from "./team-errors";

/**
 * Values from the organization's data (names, emails, unit names) and dates formatted by `Intl`:
 * not app copy from a locale bundle, so the browser does not translate them and the E2E string
 * audit skips them.
 */
const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

const DATE_CLASSES = "font-mono text-xs tabular-nums";

function useFormatDate(): (iso: string) => string {
  const { i18n } = useTranslation();
  const format = new Intl.DateTimeFormat(i18n.language, { dateStyle: "medium" });
  return (iso) => format.format(new Date(iso));
}

/** The organization role, named in the locale. */
function RoleBadge({ role, testId }: { role: OrgRole; testId: string }) {
  const { t } = useTranslation();
  return (
    <Badge variant="outline" className="font-normal" data-testid={testId} data-role={role}>
      {t(`settings.roles.roleNames.${role}`)}
    </Badge>
  );
}

/** Where someone can act: every unit (owners and admins), or their memberships. */
function AccessSummary({
  role,
  memberships,
  unitsById,
  testId,
}: {
  role: OrgRole;
  memberships: readonly Membership[];
  unitsById: ReadonlyMap<string, MeBusinessUnit>;
  testId: string;
}) {
  const { t } = useTranslation();
  const me = useMe();
  if (role !== "member") {
    return (
      <span data-testid={testId} className="text-muted-foreground text-sm">
        {t("settings.team.access.allUnits")}
      </span>
    );
  }
  if (memberships.length === 0) {
    return (
      <span data-testid={testId} className="text-muted-foreground text-sm">
        {t("settings.team.access.noUnits")}
      </span>
    );
  }
  return (
    // The names wrap instead of being cut: the row must say which unit a mark is about.
    <ul data-testid={testId} className="flex flex-col gap-1 text-sm whitespace-normal">
      {memberships.map((membership) => (
        <li
          key={membership.business_unit_id}
          data-testid={`access-${membership.business_unit_id}`}
          data-role={membership.role}
          className="flex min-w-0 flex-wrap items-baseline gap-x-2"
        >
          {unitsById.has(membership.business_unit_id) ? (
            <span className="min-w-0 break-words" data-testid="access-unit-name" {...USER_CONTENT}>
              {unitsById.get(membership.business_unit_id)?.name}
            </span>
          ) : (
            // A unit the signed-in user's `Me` does not list, such as one archived since.
            <span className="text-muted-foreground">{t("settings.team.access.unavailableUnit")}</span>
          )}
          <span className="text-muted-foreground text-xs">{t(`settings.roles.roleNames.${membership.role}`)}</span>
          {isInertMembership(me, membership) ? (
            <Badge variant="secondary" className="font-normal" data-testid="membership-inactive">
              {t("settings.team.access.inactive")}
            </Badge>
          ) : null}
        </li>
      ))}
    </ul>
  );
}

function UserRow({
  user,
  isSelf,
  manageable,
  unitsById,
  onEdit,
  onSetActive,
}: {
  user: TeamUser;
  isSelf: boolean;
  manageable: boolean;
  unitsById: ReadonlyMap<string, MeBusinessUnit>;
  onEdit: (user: TeamUser) => void;
  onSetActive: (user: TeamUser, active: boolean) => void;
}) {
  const { t } = useTranslation();
  const active = user.status === "active";

  return (
    <TableRow
      data-testid={`user-row-${user.id}`}
      data-status={user.status}
      className={cn(!active && "text-muted-foreground")}
    >
      <TableCell className="max-w-60">
        <div className="flex min-w-0 flex-col gap-0.5">
          <span className="flex min-w-0 items-center gap-2">
            <span className="truncate font-medium" data-testid="user-row-name" {...USER_CONTENT}>
              {user.display_name}
            </span>
            {isSelf ? (
              <Badge variant="secondary" className="font-normal" data-testid="user-row-self">
                {t("settings.team.users.you")}
              </Badge>
            ) : null}
          </span>
          <span className="text-muted-foreground truncate text-xs" data-testid="user-row-email" {...USER_CONTENT}>
            {user.email}
          </span>
        </div>
      </TableCell>
      <TableCell>
        <RoleBadge role={user.org_role} testId="user-row-role" />
      </TableCell>
      <TableCell className="max-w-56">
        <AccessSummary
          role={user.org_role}
          memberships={user.memberships}
          unitsById={unitsById}
          testId="user-row-access"
        />
      </TableCell>
      <TableCell>
        <Badge variant={active ? "outline" : "secondary"} className="font-normal" data-testid="user-row-status">
          {active ? t("settings.team.status.active") : t("settings.team.status.deactivated")}
        </Badge>
      </TableCell>
      <TableCell className="text-right">
        {manageable ? (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                variant="ghost"
                size="icon"
                className="size-8"
                aria-label={t("settings.team.users.actionsFor", { name: user.display_name })}
                data-testid="user-actions"
              >
                <MoreHorizontal size={16} strokeWidth={1.75} aria-hidden="true" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" data-testid="user-actions-menu">
              <DropdownMenuItem onSelect={() => onEdit(user)} data-testid="user-action-edit">
                <ShieldCheck size={16} strokeWidth={1.75} aria-hidden="true" />
                {t("settings.team.users.editAccess")}
              </DropdownMenuItem>
              {isSelf ? null : active ? (
                <DropdownMenuItem
                  variant="destructive"
                  onSelect={() => onSetActive(user, false)}
                  data-testid="user-action-deactivate"
                >
                  <Ban size={16} strokeWidth={1.75} aria-hidden="true" />
                  {t("settings.team.users.deactivate")}
                </DropdownMenuItem>
              ) : (
                <DropdownMenuItem onSelect={() => onSetActive(user, true)} data-testid="user-action-reactivate">
                  <UserCheck size={16} strokeWidth={1.75} aria-hidden="true" />
                  {t("settings.team.users.reactivate")}
                </DropdownMenuItem>
              )}
            </DropdownMenuContent>
          </DropdownMenu>
        ) : null}
      </TableCell>
    </TableRow>
  );
}

function InvitationRow({
  invitation,
  manageable,
  unitsById,
  onResend,
  onRevoke,
  resending,
}: {
  invitation: Invitation;
  manageable: boolean;
  unitsById: ReadonlyMap<string, MeBusinessUnit>;
  onResend: (invitation: Invitation) => void;
  onRevoke: (invitation: Invitation) => void;
  resending: boolean;
}) {
  const { t } = useTranslation();
  const formatDate = useFormatDate();

  return (
    <TableRow data-testid={`invitation-row-${invitation.id}`} data-expired={invitation.expired}>
      <TableCell className="max-w-56">
        <div className="flex min-w-0 flex-col gap-0.5">
          <span className="truncate font-medium" data-testid="invitation-row-email" {...USER_CONTENT}>
            {invitation.email}
          </span>
          <span className="text-muted-foreground text-xs">
            {t("settings.team.invitations.sentOn")}{" "}
            <span className={DATE_CLASSES} data-testid="invitation-row-sent" {...USER_CONTENT}>
              {formatDate(invitation.sent_at)}
            </span>
          </span>
        </div>
      </TableCell>
      <TableCell>
        <RoleBadge role={invitation.org_role} testId="invitation-row-role" />
      </TableCell>
      <TableCell className="max-w-56">
        <AccessSummary
          role={invitation.org_role}
          memberships={invitation.memberships}
          unitsById={unitsById}
          testId="invitation-row-access"
        />
      </TableCell>
      <TableCell>
        {invitation.expired ? (
          <Badge variant="secondary" className="font-normal" data-testid="invitation-row-status">
            {t("settings.team.invitations.expired")}
          </Badge>
        ) : (
          <span className="flex flex-col gap-0.5" data-testid="invitation-row-status">
            <span className="text-sm">{t("settings.team.invitations.pending")}</span>
            <span className="text-muted-foreground text-xs">
              {t("settings.team.invitations.expiresOn")}{" "}
              <span className={DATE_CLASSES} {...USER_CONTENT}>
                {formatDate(invitation.expires_at)}
              </span>
            </span>
          </span>
        )}
      </TableCell>
      <TableCell className="text-right">
        {manageable ? (
          <div className="flex justify-end gap-1">
            <Button
              variant="ghost"
              size="icon"
              className="size-8"
              disabled={resending}
              onClick={() => onResend(invitation)}
              aria-label={t("settings.team.invitations.resendTo", { email: invitation.email })}
              data-testid="invitation-resend"
            >
              <RotateCw size={16} strokeWidth={1.75} aria-hidden="true" />
            </Button>
            <Button
              variant="ghost"
              size="icon"
              className="size-8"
              onClick={() => onRevoke(invitation)}
              aria-label={t("settings.team.invitations.revokeFor", { email: invitation.email })}
              data-testid="invitation-revoke"
            >
              <Trash2 size={16} strokeWidth={1.75} aria-hidden="true" />
            </Button>
          </div>
        ) : null}
      </TableCell>
    </TableRow>
  );
}

/** A message about the last action, announced to screen readers. */
type Notice = { tone: "info" | "error"; text: string };

/**
 * `/settings/team` (spec §7.5, §11 S7 AC 1): the users of the organization and, for those who
 * manage users, the pending invitations, with invite, resend, revoke, change of role and business
 * unit memberships, and deactivate or reactivate. Actions on owners are offered only to owners.
 * Needs `users.read`; everything that changes something needs `users.manage`.
 */
export function TeamPage() {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const me = useMe();
  const abilities = teamAbilities(me);
  const roles = assignableOrgRoles(abilities);
  const units = membershipUnits(me);
  const unitsById = new Map((me?.business_units ?? []).map((unit) => [unit.id, unit]));
  const users = useQuery(usersQueryOptions());
  const invitations = useQuery({ ...invitationsQueryOptions(), enabled: abilities.manageUsers });
  const [inviting, setInviting] = useState(false);
  const [editing, setEditing] = useState<TeamUser | null>(null);
  const [confirm, setConfirm] = useState<ConfirmRequest | null>(null);
  const [notice, setNotice] = useState<Notice | null>(null);

  const resend = useMutation({
    // A write of its own each time: an unknown outcome of one invitation says nothing about another.
    mutationFn: async (invitation: Invitation) => {
      assertOnline();
      return resendInvitation(queryClient, invitation.id, resolveLocale(i18n.resolvedLanguage ?? null));
    },
    onSuccess: (invitation) =>
      setNotice({ tone: "info", text: t("settings.team.notices.resent", { email: invitation.email }) }),
    onError: (error) =>
      setNotice({ tone: "error", text: t(teamErrorKey(i18n, error, "settings.team.errors.emailTaken")) }),
  });

  const askSetActive = (user: TeamUser, active: boolean) =>
    setConfirm({
      key: `${active ? "reactivate" : "deactivate"}-${user.id}`,
      title: active
        ? t("settings.team.reactivateDialog.title", { name: user.display_name })
        : t("settings.team.deactivateDialog.title", { name: user.display_name }),
      description: active
        ? t("settings.team.reactivateDialog.description")
        : t("settings.team.deactivateDialog.description"),
      confirm: active ? t("settings.team.reactivateDialog.confirm") : t("settings.team.deactivateDialog.confirm"),
      conflict: "settings.team.errors.deactivateConflict",
      destructive: !active,
      run: () => setUserActive(queryClient, user.id, active),
    });

  const askRevoke = (invitation: Invitation) =>
    setConfirm({
      key: `revoke-${invitation.id}`,
      title: t("settings.team.revokeDialog.title", { email: invitation.email }),
      description: t("settings.team.revokeDialog.description"),
      confirm: t("settings.team.revokeDialog.confirm"),
      conflict: "settings.team.errors.emailTaken",
      destructive: true,
      run: () => revokeInvitation(queryClient, invitation.id),
    });

  return (
    <div data-testid="page-settings-team" className="flex flex-col gap-8">
      <div className="flex flex-col">
        <PageHeader
          title={t("nav.settingsTeam")}
          description={t("settings.team.description")}
          actions={
            abilities.manageUsers ? (
              <Button
                size="sm"
                onClick={() => {
                  setNotice(null);
                  setInviting(true);
                }}
                data-testid="team-invite"
              >
                <MailPlus size={16} strokeWidth={1.75} aria-hidden="true" />
                {t("settings.team.invite.open")}
              </Button>
            ) : null
          }
        />
        <div role="status" aria-live="polite">
          {notice ? (
            <p
              data-testid="team-notice"
              data-tone={notice.tone}
              className={cn(
                "bg-card mb-4 rounded-md border p-3 text-sm",
                notice.tone === "error" ? "text-destructive border-destructive/40" : "text-card-foreground",
              )}
            >
              {notice.text}
            </p>
          ) : null}
        </div>
        {users.isPending ? <QueryLoading testId="team-users-loading" label={t("settings.team.users.loading")} /> : null}
        {users.isError ? (
          <QueryError
            error={users.error}
            testId="team-users-error"
            message={t("settings.team.users.loadFailed")}
            retryLabel={t("settings.team.retry")}
            onRetry={() => void users.refetch()}
          />
        ) : null}
        {users.data ? (
          <section aria-labelledby="team-users-title" className="flex flex-col gap-3">
            <h2 id="team-users-title" className="font-display text-foreground text-base font-semibold">
              {t("settings.team.users.title")}
            </h2>
            <div className="bg-card rounded-md border">
              <Table data-testid="team-users-table">
                <TableHeader>
                  <TableRow>
                    <TableHead scope="col">{t("settings.team.columns.person")}</TableHead>
                    <TableHead scope="col">{t("settings.team.columns.role")}</TableHead>
                    <TableHead scope="col">{t("settings.team.columns.access")}</TableHead>
                    <TableHead scope="col">{t("settings.team.columns.status")}</TableHead>
                    <TableHead scope="col" className="text-right">
                      {t("settings.team.columns.actions")}
                    </TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {users.data.map((user) => (
                    <UserRow
                      key={user.id}
                      user={user}
                      isSelf={user.id === me?.user?.id}
                      manageable={canManageRole(abilities, user.org_role)}
                      unitsById={unitsById}
                      onEdit={(selected) => {
                        setNotice(null);
                        setEditing(selected);
                      }}
                      onSetActive={askSetActive}
                    />
                  ))}
                </TableBody>
              </Table>
            </div>
          </section>
        ) : null}
      </div>

      {abilities.manageUsers ? (
        <section aria-labelledby="team-invitations-title" className="flex flex-col gap-3">
          <div className="flex flex-col gap-1">
            <h2 id="team-invitations-title" className="font-display text-foreground text-base font-semibold">
              {t("settings.team.invitations.title")}
            </h2>
            <p className="text-muted-foreground text-sm">{t("settings.team.invitations.description")}</p>
          </div>
          {invitations.isPending ? (
            <QueryLoading testId="team-invitations-loading" label={t("settings.team.invitations.loading")} />
          ) : null}
          {invitations.isError ? (
            <QueryError
              error={invitations.error}
              testId="team-invitations-error"
              message={t("settings.team.invitations.loadFailed")}
              retryLabel={t("settings.team.retry")}
              onRetry={() => void invitations.refetch()}
            />
          ) : null}
          {invitations.data && invitations.data.length === 0 ? (
            <p
              data-testid="team-invitations-empty"
              className="text-muted-foreground bg-card rounded-md border p-4 text-sm"
            >
              {t("settings.team.invitations.empty")}
            </p>
          ) : null}
          {invitations.data && invitations.data.length > 0 ? (
            <div className="bg-card rounded-md border">
              <Table data-testid="team-invitations-table">
                <TableHeader>
                  <TableRow>
                    <TableHead scope="col">{t("settings.team.columns.email")}</TableHead>
                    <TableHead scope="col">{t("settings.team.columns.role")}</TableHead>
                    <TableHead scope="col">{t("settings.team.columns.access")}</TableHead>
                    <TableHead scope="col">{t("settings.team.columns.status")}</TableHead>
                    <TableHead scope="col" className="text-right">
                      {t("settings.team.columns.actions")}
                    </TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {invitations.data.map((invitation) => (
                    <InvitationRow
                      key={invitation.id}
                      invitation={invitation}
                      manageable={canManageRole(abilities, invitation.org_role)}
                      unitsById={unitsById}
                      onResend={(selected) => {
                        setNotice(null);
                        resend.mutate(selected);
                      }}
                      onRevoke={askRevoke}
                      resending={resend.isPending && resend.variables?.id === invitation.id}
                    />
                  ))}
                </TableBody>
              </Table>
            </div>
          ) : null}
        </section>
      ) : null}

      <InviteDialog
        open={inviting}
        onOpenChange={setInviting}
        roles={roles}
        units={units}
        onInvited={(invitation) =>
          setNotice({ tone: "info", text: t("settings.team.notices.invited", { email: invitation.email }) })
        }
      />
      <EditAccessDialog user={editing} onClose={() => setEditing(null)} roles={roles} units={units} />
      <ConfirmDialog request={confirm} onClose={() => setConfirm(null)} />
    </div>
  );
}
