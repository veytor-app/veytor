import { useEffect, useRef, useState } from "react";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { isApiError } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import { assertOnline, isNotSent } from "@/lib/not-sent";
import { portalCodes } from "@/lib/portal-code";
import { recordPortalSession } from "@/lib/portal-session";

const api = portalCodes();

export function CodeHelp({
  controller,
  codeRequested = true,
  canSendCodes = true,
}: {
  controller?: components["schemas"]["PortalController"];
  /** False where no code has been asked for, so the heading must not speak of a missing one. */
  codeRequested?: boolean;
  /** Recovery-code advice: false without a channel to carry the code, or for someone already signed in. */
  canSendCodes?: boolean;
}) {
  const contact = controller?.privacy_contact_email?.trim();
  const { t } = useTranslation();
  return (
    <section className="space-y-2 border-t pt-4 text-sm" data-testid="portal-code-help">
      <h2 className="font-display font-semibold">
        {t(codeRequested ? "privacy.phone.help" : "privacy.phone.otherHelp")}
      </h2>
      <ul className="text-muted-foreground list-disc space-y-1 pl-5">
        <li>{t("privacy.phone.requestHelp")}</li>
        {canSendCodes && <li>{t("privacy.phone.recoveryHelp")}</li>}
      </ul>
      {contact && (
        <a
          data-testid="privacy-controller-contact"
          className="break-all underline underline-offset-4"
          href={`mailto:${contact}`}
        >
          {contact}
        </a>
      )}
    </section>
  );
}

export function PortalPhone({
  organizationSlug,
  recoveryHandle,
  onBack,
}: {
  organizationSlug: string;
  recoveryHandle?: string;
  onBack: () => void;
}) {
  const { t, i18n } = useTranslation();
  const [challenge, setChallenge] = useState("");
  const enteringCode = Boolean(recoveryHandle || challenge);
  const [units, setUnits] = useState<components["schemas"]["PortalUnitChoice"][]>([]);
  const [pending, setPending] = useState(false);
  /** `unconfirmed`: a code was sent and its answer lost, so it may be used up. */
  const [failed, setFailed] = useState<"refused" | "unconfirmed" | "notSent" | null>(null);
  /** An answer about this code was lost, so no later refusal can say whether it was wrong or used up. */
  const [lost, setLost] = useState(false);
  const refused = lost ? "unconfirmed" : "refused";
  const input = useRef<HTMLInputElement>(null);
  /** How often a new code was asked for: its button goes away, so the phone field takes the focus. */
  const [restarts, setRestarts] = useState(0);
  useEffect(() => {
    if (restarts) input.current?.focus();
  }, [restarts]);
  async function submit(value: string) {
    if (pending) return;
    setPending(true);
    setFailed(null);
    const sendsCode = enteringCode || units.length > 0;
    try {
      if (sendsCode) assertOnline();
      let me: components["schemas"]["PortalMe"];
      if (recoveryHandle) {
        me = await api.recover(recoveryHandle, value);
      } else if (units.length) {
        me = await api.select(value);
      } else if (challenge) {
        const result = await api.verify(challenge, value);
        if ("units" in result) {
          setUnits(result.units);
          setLost(false);
          setPending(false);
          return;
        }
        // The code of an application opens no session; the sign-in form never asks for one.
        if ("confirmed_at" in result) throw new Error("not a sign-in code");
        me = result;
      } else {
        const result = await api.request(organizationSlug, value.trim(), i18n.resolvedLanguage ?? i18n.language);
        setChallenge(result.challenge_token);
        setPending(false);
        return;
      }
      recordPortalSession({
        phoneSession: true,
        organizationSlug,
        organizationName: me.controller.organization_name,
        businessUnitName: me.controller.business_unit_name,
      });
      window.location.replace(`/privacy/${encodeURIComponent(organizationSlug)}`);
    } catch (error) {
      // These routes answer `service-unavailable` also after the code is spent, unlike other writes.
      const unknown =
        sendsCode &&
        (isCandidateWriteOutcomeUnknown(error) ||
          (isApiError(error) && error.type === "urn:talvoro:problem:service-unavailable"));
      if (isNotSent(error)) setFailed("notSent");
      else {
        if (unknown) setLost(true);
        setFailed(unknown ? "unconfirmed" : refused);
      }
      setPending(false);
    }
  }
  return (
    <>
      {units.length ? (
        <fieldset className="grid gap-2" disabled={pending}>
          <legend className="mb-2 text-sm">{t("privacy.phone.choose")}</legend>
          {units.map((unit, index) => (
            <Button
              key={unit.selection_token}
              variant="outline"
              className="h-auto wrap-anywhere whitespace-normal"
              data-testid={`portal-unit-${index}`}
              onClick={() => void submit(unit.selection_token)}
            >
              {unit.business_unit_name}
            </Button>
          ))}
        </fieldset>
      ) : (
        <form
          key={challenge || "phone"}
          className="grid gap-3"
          onSubmit={(event) => {
            event.preventDefault();
            const value = String(new FormData(event.currentTarget).get("value"));
            if (enteringCode && !/^\d{6}$/.test(value)) {
              setFailed(refused);
              return;
            }
            void submit(value);
          }}
          noValidate={enteringCode}
        >
          <Label htmlFor="portal-value">{enteringCode ? t("privacy.phone.code") : t("privacy.phone.number")}</Label>
          <Input
            ref={input}
            className="font-mono"
            id="portal-value"
            name="value"
            required
            disabled={pending}
            type={enteringCode ? "password" : "tel"}
            inputMode={enteringCode ? "numeric" : "tel"}
            autoComplete={enteringCode ? "one-time-code" : "tel"}
            data-testid={enteringCode ? "portal-code" : "portal-phone"}
          />
          <Button
            type="submit"
            disabled={pending}
            data-testid={enteringCode ? "portal-code-verify" : "portal-code-request"}
          >
            {enteringCode ? t("privacy.phone.verify") : t("privacy.phone.send")}
          </Button>
        </form>
      )}
      {failed && (
        <p role="alert" className="text-destructive text-sm" data-testid="portal-code-error">
          {t(
            failed === "notSent"
              ? "errors.notSent"
              : failed === "refused"
                ? "privacy.phone.error"
                : recoveryHandle
                  ? "privacy.phone.recoveryUnconfirmed"
                  : "privacy.phone.unconfirmed",
          )}
        </p>
      )}
      {lost && !recoveryHandle && (
        <Button
          variant="outline"
          disabled={pending}
          onClick={() => {
            setChallenge("");
            setUnits([]);
            setFailed(null);
            setLost(false);
            setRestarts((count) => count + 1);
          }}
          data-testid="portal-code-again"
        >
          {t("privacy.phone.again")}
        </Button>
      )}
      <Button variant="outline" disabled={pending} onClick={onBack} data-testid="portal-email-option">
        {t("privacy.request.submit")}
      </Button>
      <CodeHelp />
    </>
  );
}
