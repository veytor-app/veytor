import { useId, useState } from "react";

import { useMutation, useQuery } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { isApiError } from "@/lib/api-client";
import { timeZones } from "@/lib/booking-page";

import { type Check, contactText, type Enrollment, enrollmentRequest, type Schema } from "./enrollment";

export type OutreachAccess = {
  // Changes with the signed-in principal, organization, unit or effective scope.
  identity: string;
  read: boolean;
  manage: boolean;
  piiRead: boolean;
};

type Props = {
  access: OutreachAccess;
  open: boolean;
  onClose: () => void;
  prospect: { id: string; name: string; candidateLocale: Schema["CandidateLocale"]; profileTimezone: string | null };
  sequence: Pick<Schema["OutreachSequence"], "id" | "name" | "updated_at" | "steps">;
  check: (prospectId: string, sequenceId: string, signal: AbortSignal) => Promise<Check>;
  enroll: (prospectId: string, request: Schema["EnrollRequest"]) => Promise<Enrollment>;
  onEnrolled: (enrollment: Enrollment) => void;
};

export function EnrollmentDialog(props: Props) {
  const { access, prospect, sequence, open } = props;
  const { i18n } = useTranslation();
  if (!open || !access.read || !access.manage || !access.piiRead) return null;
  const scope = JSON.stringify([
    access.identity,
    prospect.id,
    prospect.candidateLocale,
    prospect.profileTimezone,
    sequence.id,
    sequence.updated_at,
    i18n.language,
  ]);
  return <ScopedDialog key={scope} {...props} scope={scope} />;
}

function ScopedDialog({ scope, prospect, sequence, check, enroll, onClose, onEnrolled }: Props & { scope: string }) {
  const { t } = useTranslation();
  const result = useQuery({
    queryKey: ["outreach-check", scope],
    queryFn: ({ signal }) => check(prospect.id, sequence.id, signal),
    gcTime: 0,
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    refetchOnMount: "always",
  });
  const write = useMutation({
    mutationFn: (request: Schema["EnrollRequest"]) => enroll(prospect.id, request),
    retry: false,
  });
  const disabled = isApiError(write.error) && write.error.type.endsWith(":outreach-sending-disabled");
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !write.isPending) onClose();
      }}
    >
      <DialogContent className="min-w-0 gap-4 p-5" data-testid="enrollment-dialog">
        <DialogTitle>{t("enrollment.title")}</DialogTitle>
        <DialogDescription className="flex items-center gap-3 break-words">
          <PersonAvatar id={prospect.id} name={prospect.name} />
          <span className="min-w-0">
            <strong className="text-foreground block">{prospect.name}</strong>
            {sequence.name}
          </span>
        </DialogDescription>
        {result.isFetching || result.isPending ? (
          <QueryLoading testId="enrollment-loading" label={t("enrollment.loading")} />
        ) : result.isError ? (
          <QueryError
            error={result.error}
            testId="enrollment-error"
            message={t("enrollment.checkError")}
            retryLabel={t("enrollment.retry")}
            onRetry={() => void result.refetch()}
          />
        ) : (
          <EnrollmentForm
            key={result.dataUpdatedAt}
            prospect={prospect}
            check={result.data}
            sequence={sequence}
            pending={write.isPending}
            blocked={write.isError || write.isSuccess}
            submit={(request) => write.mutate(request, { onSuccess: onEnrolled })}
          />
        )}
        {write.isError && (
          <div role="alert" data-testid="enrollment-submit-error" className="space-y-2">
            <p className="text-destructive">{t(disabled ? "enrollment.disabled" : "enrollment.failed")}</p>
            {!disabled && (
              <Button
                variant="outline"
                onClick={() => {
                  write.reset();
                  void result.refetch();
                }}
                data-testid="enrollment-recheck"
              >
                {t("enrollment.retry")}
              </Button>
            )}
          </div>
        )}
        <Button variant="outline" disabled={write.isPending} onClick={onClose} data-testid="enrollment-close">
          {t("enrollment.close")}
        </Button>
      </DialogContent>
    </Dialog>
  );
}

function EnrollmentForm({
  prospect,
  check,
  sequence,
  pending,
  blocked,
  submit,
}: {
  prospect: Props["prospect"];
  check: Check;
  sequence: Props["sequence"];
  pending: boolean;
  blocked: boolean;
  submit: (request: Schema["EnrollRequest"]) => void;
}) {
  const { t, i18n } = useTranslation();
  const id = useId();
  const { candidateLocale, profileTimezone } = prospect;
  const [override, setOverride] = useState(check.recipient_timezone);
  const zone = profileTimezone ?? override;
  const [attested, setAttested] = useState(false);
  const valid =
    profileTimezone === null ? timeZones(check.recipient_timezone).includes(zone) : zone === check.recipient_timezone;
  const needsPhone = sequence.steps.some((step) => step.channel === "whatsapp" || step.channel === "sms");
  const needsEmail = sequence.steps.some((step) => step.channel === "email");
  const matches = needsPhone === Boolean(check.phone) && needsEmail === Boolean(check.email);
  const request = valid && matches ? enrollmentRequest(check, sequence.id, zone, attested) : null;
  const changed = profileTimezone === null && zone !== check.recipient_timezone;
  const format = valid
    ? new Intl.DateTimeFormat(i18n.language, { timeZone: zone, dateStyle: "medium", timeStyle: "short" })
    : null;
  const addresses = [
    ["email", check.email],
    ["phone", check.phone],
  ] as const;
  return (
    <form
      className="grid min-w-0 gap-4"
      onSubmit={(event) => {
        event.preventDefault();
        if (request && !pending && !blocked) submit(request);
      }}
    >
      <dl className="grid gap-2">
        <div data-testid="enrollment-recipient" className="flex flex-wrap justify-between gap-2">
          <dt>{t("enrollment.recipient")}</dt>
          <dd>
            {check.recipient.available
              ? t("enrollment.available")
              : t(`enrollment.reason.${check.recipient.reason ?? "unavailable"}`)}
          </dd>
        </div>
        {addresses.map(
          ([kind, address]) =>
            address && (
              <div key={kind} data-testid={`enrollment-${kind}`} className="flex flex-wrap justify-between gap-2">
                <dt>{t(`enrollment.${kind}`)}</dt>
                <dd>
                  {address.available
                    ? t("enrollment.available")
                    : address.reason === "no_address"
                      ? t(kind === "email" ? "enrollment.noEmail" : "enrollment.noPhone")
                      : t(`enrollment.reason.${address.reason ?? "unavailable"}`)}
                </dd>
              </div>
            ),
        )}
      </dl>
      {check.missing_facts.length > 0 && (
        <div data-testid="enrollment-missing" className="bg-ember-subtle text-ember-foreground rounded-md p-3">
          <p>{t("enrollment.missing")}</p>
          <ul>
            {check.missing_facts.map(({ placeholder, step_id }, index) => (
              <li key={JSON.stringify([step_id, placeholder, index])} className="break-words">
                {sequence.steps.some((step) => step.id === step_id) && (
                  <>
                    {t("enrollment.step", { number: sequence.steps.findIndex((step) => step.id === step_id) + 1 })} ·{" "}
                  </>
                )}
                {placeholder}
              </li>
            ))}
          </ul>
        </div>
      )}
      <div className="grid gap-2">
        <Label htmlFor={id}>{t("enrollment.zone")}</Label>
        <Input
          id={id}
          list={`${id}-zones`}
          autoComplete="off"
          value={zone}
          disabled={profileTimezone !== null || pending || blocked}
          aria-invalid={!valid}
          data-testid="enrollment-zone"
          onChange={(event) => setOverride(event.target.value)}
        />
        <datalist id={`${id}-zones`}>
          {timeZones(check.recipient_timezone).map((value) => (
            <option key={value} value={value} />
          ))}
        </datalist>
        {profileTimezone !== null && <p className="text-muted-foreground">{t("enrollment.profileZone")}</p>}
        {!valid && (
          <p role="alert">{t(profileTimezone === null ? "enrollment.invalidZone" : "enrollment.checkError")}</p>
        )}
        {changed && (
          <p className="text-muted-foreground">{t("enrollment.override", { zone: check.recipient_timezone })}</p>
        )}
      </div>
      {check.first_send_at && format && (
        <p data-testid="enrollment-first-send" className="tabular-nums">
          {t(changed ? "enrollment.checkedSend" : "enrollment.firstSend", {
            time: format.format(new Date(check.first_send_at)),
          })}
        </p>
      )}
      {needsPhone && (
        <div className="flex items-start gap-3">
          <Checkbox
            id={`${id}-permission`}
            data-testid="enrollment-attestation"
            checked={attested}
            disabled={pending || blocked}
            onCheckedChange={(value) => setAttested(value === true)}
          />
          <Label className="leading-normal" lang={candidateLocale} htmlFor={`${id}-permission`}>
            {contactText(check.recipient_country, candidateLocale)}
          </Label>
        </div>
      )}
      <Button
        type="submit"
        data-testid="enrollment-submit"
        className="disabled:bg-muted disabled:text-muted-foreground disabled:opacity-100"
        disabled={!request || pending || blocked}
      >
        {t(pending ? "enrollment.enrolling" : "enrollment.enroll")}
      </Button>
    </form>
  );
}
