import { useRef, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { zodResolver } from "@hookform/resolvers/zod";
import { CircleAlert } from "lucide-react";
import { useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";
import { z } from "zod";

import { FieldShell } from "@/components/forms/field-shell";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { isApiError } from "@/lib/api-client";
import { CONFLICT_TYPE } from "@/lib/business-units";
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import { isTranslationKey } from "@/lib/i18n";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import { resolveLocale } from "@/lib/preferences";
import { fieldErrorKey, serverFieldErrors } from "@/lib/server-errors";
import {
  INVITATIONS_QUERY_KEY,
  type Invitation,
  invite,
  type MeBusinessUnit,
  type Membership,
  membershipsFor,
  type OrgRole,
  USERS_QUERY_KEY,
} from "@/lib/team";

import { AccessFields } from "./access-fields";
import { teamErrorKey } from "./team-errors";

const inviteSchema = z.object({
  email: z
    .string()
    .trim()
    .min(1, { error: "settings.team.validation.emailRequired" })
    .pipe(z.email({ error: "settings.team.validation.emailInvalid" })),
});

type InviteValues = z.infer<typeof inviteSchema>;

/**
 * Invites a person (spec §7.5, §11 S7 AC 1): their email, their organization role, and, for a
 * member, their business unit roles. The API emails a link that works for 7 days.
 */
export function InviteDialog({
  open,
  onOpenChange,
  roles,
  units,
  onInvited,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  roles: readonly OrgRole[];
  units: readonly MeBusinessUnit[];
  onInvited: (invitation: Invitation) => void;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      {open ? (
        <InviteForm
          roles={roles}
          units={units}
          onDone={(invitation) => {
            onOpenChange(false);
            if (invitation) {
              onInvited(invitation);
            }
          }}
        />
      ) : null}
    </Dialog>
  );
}

function InviteForm({
  roles,
  units,
  onDone,
}: {
  roles: readonly OrgRole[];
  units: readonly MeBusinessUnit[];
  onDone: (invitation: Invitation | null) => void;
}) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const [role, setRole] = useState<OrgRole>("member");
  const [memberships, setMemberships] = useState<Membership[]>([]);
  const form = useForm<InviteValues>({ resolver: zodResolver(inviteSchema), defaultValues: { email: "" } });
  const { errors } = form.formState;

  const [write] = useState(() => onlineWrites(isCandidateWriteOutcomeUnknown));
  // The address of an attempt whose answer was lost: the server may have stored it.
  const unconfirmedEmail = useRef<string | null>(null);
  const retried = (email: string) => unconfirmedEmail.current === email.toLowerCase();
  const mutation = useMutation({
    mutationFn: (values: InviteValues) =>
      write(() =>
        invite(queryClient, {
          email: values.email,
          org_role: role,
          memberships: membershipsFor(role, memberships, units),
          locale: resolveLocale(i18n.resolvedLanguage ?? null),
        }),
      ),
    onSuccess: (invitation) => onDone(invitation),
    onError: (error, values) => {
      if (isCandidateWriteOutcomeUnknown(error)) {
        unconfirmedEmail.current = values.email.toLowerCase();
        void queryClient.invalidateQueries({ queryKey: INVITATIONS_QUERY_KEY });
        void queryClient.invalidateQueries({ queryKey: USERS_QUERY_KEY });
        return;
      }
      if (!isApiError(error) || (error.type === CONFLICT_TYPE && retried(values.email))) {
        return;
      }
      const [emailError] = serverFieldErrors(error, ["email"]);
      if (emailError) {
        form.setError("email", { type: "server", message: fieldErrorKey(i18n, emailError.code) });
        form.setFocus("email");
      } else if (error.type === CONFLICT_TYPE) {
        form.setError("email", { type: "server", message: "settings.team.errors.emailTaken" });
        form.setFocus("email");
      }
    },
  });

  const emailError = errors.email?.message;
  const emailText =
    emailError && isTranslationKey(i18n, emailError)
      ? t(emailError)
      : emailError
        ? t("errors.fields.invalid")
        : undefined;
  const generalError = (() => {
    if (!mutation.isError || errors.email) return null;
    const { error, variables } = mutation;
    if (isNotSent(error)) return t("errors.notSent");
    if (isCandidateWriteOutcomeUnknown(error)) return t("settings.team.errors.inviteUnconfirmed");
    if (isApiError(error) && error.type === CONFLICT_TYPE && retried(variables.email)) {
      return t("settings.team.errors.inviteUnconfirmedRetry");
    }
    return t(teamErrorKey(i18n, error, "settings.team.errors.emailTaken"));
  })();
  const onSubmit = form.handleSubmit((values) => mutation.mutate(values));

  return (
    <DialogContent className="top-[8%] max-h-[84vh] overflow-y-auto" data-testid="invite-dialog">
      <form noValidate onSubmit={onSubmit} data-testid="invite-form" className="flex flex-col gap-4 p-6">
        <div className="flex flex-col gap-1">
          <DialogTitle>{t("settings.team.invite.title")}</DialogTitle>
          <DialogDescription>{t("settings.team.invite.description")}</DialogDescription>
        </div>
        <FieldShell testId="invite-email" label={t("settings.team.fields.email")} error={emailText}>
          {(control) => (
            <Input
              {...control}
              type="email"
              inputMode="email"
              autoComplete="off"
              spellCheck={false}
              data-testid="field-invite-email"
              {...form.register("email")}
            />
          )}
        </FieldShell>
        <AccessFields
          roles={roles}
          role={role}
          onRoleChange={setRole}
          units={units}
          memberships={memberships}
          onMembershipsChange={setMemberships}
        />
        {generalError ? (
          <p
            role="alert"
            data-testid="invite-error"
            className="text-destructive flex items-start gap-2 text-sm font-medium"
          >
            <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
            {generalError}
          </p>
        ) : null}
        <div className="flex justify-end gap-2 pt-2">
          <Button type="button" variant="outline" onClick={() => onDone(null)} data-testid="invite-cancel">
            {t("settings.team.invite.cancel")}
          </Button>
          <Button type="submit" disabled={mutation.isPending} data-testid="invite-submit">
            {mutation.isPending ? t("settings.team.invite.sending") : t("settings.team.invite.submit")}
          </Button>
        </div>
      </form>
    </DialogContent>
  );
}
