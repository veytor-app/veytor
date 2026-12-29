import { type FormEvent, useEffect, useRef, useState } from "react";

import { useMutation } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { isApiError } from "@/lib/api-client";
import { type ApplicationConfirmation, type ApplicationReceipt, requestApplicationCode } from "@/lib/fast-apply";
import { portalCodes } from "@/lib/portal-code";

import { ConfirmationOutcome, confirmationFailure } from "./confirmation-outcome";

/** What the person sees after `202`: the same words whatever happened to the submission (P11). */
export function ApplyReceipt({
  organizationSlug,
  organizationName,
  receipt,
  copy = "jobs.fastApply.receipt",
}: {
  organizationSlug: string;
  organizationName: string;
  receipt: ApplicationReceipt;
  /** A talent pool submission is not an application, and the words say so. */
  copy?: "jobs.fastApply.receipt" | "jobs.poolForm.receipt";
}) {
  const { t } = useTranslation();
  const token = receipt.confirmation_token;
  // The form and its Send button are gone: focus goes to what says the application was sent.
  const title = useRef<HTMLHeadingElement>(null);
  useEffect(() => title.current?.focus(), []);
  const [confirmed, setConfirmed] = useState<ApplicationConfirmation | null>(null);
  return (
    <div className="mx-auto grid max-w-xl gap-6" data-testid="apply-receipt">
      {confirmed ? (
        <ConfirmationOutcome confirmation={confirmed} organizationName={organizationName} />
      ) : (
        <div className="grid gap-3" role="status">
          <h1
            ref={title}
            tabIndex={-1}
            className="font-display text-2xl font-semibold tracking-tight"
            data-testid="apply-receipt-title"
          >
            {token ? t("jobs.fastApply.receipt.phoneTitle") : t(`${copy}.emailTitle`)}
          </h1>
          <p data-testid="apply-receipt-text">{token ? t("jobs.fastApply.receipt.phone") : t(`${copy}.email`)}</p>
          {token ? null : (
            <p className="text-muted-foreground text-sm" data-testid="apply-receipt-fallback">
              {t(`${copy}.emailFallback`)}
            </p>
          )}
        </div>
      )}
      <dl className="grid gap-1 border-y py-4">
        <dt className="text-muted-foreground text-sm">{t("jobs.fastApply.receipt.reference")}</dt>
        <dd className="text-2xl tabular-nums break-all" data-testid="apply-reference" {...USER_CONTENT}>
          {receipt.reference}
        </dd>
      </dl>
      {token && receipt.challenge_token && !confirmed ? (
        <CodeEntry
          organizationSlug={organizationSlug}
          confirmationToken={token}
          challengeToken={receipt.challenge_token}
          onConfirmed={setConfirmed}
        />
      ) : null}
    </div>
  );
}

function CodeEntry({
  organizationSlug,
  confirmationToken,
  challengeToken,
  onConfirmed,
}: {
  organizationSlug: string;
  confirmationToken: string;
  challengeToken: string;
  onConfirmed: (value: ApplicationConfirmation) => void;
}) {
  const { t } = useTranslation();
  const [challenge, setChallenge] = useState(challengeToken);
  const [code, setCode] = useState("");
  const [malformed, setMalformed] = useState(false);
  const verify = useMutation({
    gcTime: 0,
    mutationFn: async (value: string) => {
      const result: object = await portalCodes().verify(challenge, value);
      // A `submission_confirm` code answers with the confirmation, never a portal session.
      if (!("consent" in result)) throw new Error("unexpected verification response");
      return result as ApplicationConfirmation;
    },
    onSuccess: onConfirmed,
  });
  const resend = useMutation({
    gcTime: 0,
    mutationFn: () => requestApplicationCode(organizationSlug, confirmationToken),
    onSuccess: ({ challenge_token }) => {
      setChallenge(challenge_token);
      setCode("");
      verify.reset();
    },
  });

  function submit(event: FormEvent) {
    event.preventDefault();
    const value = code.trim();
    setMalformed(!/^\d{6}$/.test(value));
    if (/^\d{6}$/.test(value) && !verify.isPending) verify.mutate(value);
  }

  const failure = malformed ? "code" : verify.isError ? confirmationFailure(verify.error) : null;
  return (
    <form className="grid gap-3" noValidate onSubmit={submit}>
      <Label htmlFor="apply-code">{t("jobs.fastApply.code.label")}</Label>
      <Input
        id="apply-code"
        data-testid="apply-code"
        className="font-mono text-lg tracking-widest"
        inputMode="numeric"
        autoComplete="one-time-code"
        maxLength={6}
        value={code}
        aria-invalid={failure ? true : undefined}
        onChange={(event) => setCode(event.currentTarget.value)}
      />
      {failure ? (
        <p role="alert" className="text-destructive text-sm" data-testid="apply-code-error">
          {t(`jobs.fastApply.code.errors.${failure}`)}
        </p>
      ) : null}
      <Button type="submit" disabled={verify.isPending} data-testid="apply-code-confirm">
        {t("jobs.fastApply.code.confirm")}
      </Button>
      <Button
        type="button"
        variant="outline"
        disabled={resend.isPending}
        data-testid="apply-code-resend"
        onClick={() => resend.mutate()}
      >
        {t("jobs.fastApply.code.resend")}
      </Button>
      <p role="status" className="text-muted-foreground text-sm" data-testid="apply-code-status">
        {resend.isSuccess ? t("jobs.fastApply.code.resent") : null}
        {resend.isError
          ? t(
              isApiError(resend.error) && resend.error.status === 429
                ? "jobs.fastApply.code.errors.rateLimited"
                : "jobs.fastApply.code.errors.unavailable",
            )
          : null}
      </p>
    </form>
  );
}
