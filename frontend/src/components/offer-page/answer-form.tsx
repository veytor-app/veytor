import { type FormEvent, useRef, useState } from "react";

import { useMutation } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { isApiError } from "@/lib/api-client";
import {
  DECLINE_REASONS,
  type DeclineReason,
  isLostAnswer,
  isRefusedLink,
  type OfferPageApi,
  type OfferPageView,
  type OfferState,
} from "@/lib/offer-page";

import { Disclosure } from "./parts";

type Answer = { kind: "accept"; name: string } | { kind: "decline"; reason: DeclineReason; note: string };

/**
 * Accept and decline. A lost answer is sent again as it was: the API answers an identical accept
 * again, and a `409` makes the page read and show what was recorded.
 */
export function AnswerForm({
  offer,
  api,
  reload,
  show,
  onChanged,
}: {
  offer: OfferState;
  api: OfferPageApi;
  reload: () => Promise<void>;
  show: (view: OfferPageView) => void;
  onChanged: () => void;
}) {
  const { t } = useTranslation();
  const [declining, setDeclining] = useState(false);
  const [name, setName] = useState("");
  const [agreed, setAgreed] = useState(false);
  const [reason, setReason] = useState<DeclineReason>();
  const [note, setNote] = useState("");
  const [nameRefused, setNameRefused] = useState(false);
  const [submitted, setSubmitted] = useState(false);
  // `isPending` is reported a tick late, so a double click needs a guard of its own.
  const sending = useRef(false);

  const mutation = useMutation({
    mutationFn: (answer: Answer) =>
      answer.kind === "accept"
        ? api.accept({
            signature_name: answer.name,
            letter_sha256: offer.letter.sha256,
            disclosure_version: offer.disclosure.version,
            disclosure_sha256: offer.disclosure.sha256,
            agree_to_electronic_signature: true,
          })
        : api.decline({ reason: answer.reason, note: answer.note || null }),
    retry: (count, error) => count < 2 && isLostAnswer(error),
    retryDelay: (attempt) => 500 * (attempt + 1),
    onSettled: () => {
      sending.current = false;
    },
    onSuccess: (next) => {
      if (next) show({ kind: "offer", offer: next });
    },
    onError: async (error) => {
      if (isRefusedLink(error)) {
        show({ kind: "invalid" });
      } else if (isApiError(error) && error.status === 409) {
        await reload();
      } else if (isApiError(error) && error.status === 422) {
        if (error.errors?.some((field) => field.pointer === "/signature_name")) {
          setNameRefused(true);
        } else {
          onChanged();
          await reload();
        }
      }
    },
  });

  const { error } = mutation;
  const failure =
    isApiError(error) && error.status === 429
      ? t("offerPage.errors.rateLimited")
      : isLostAnswer(error)
        ? t("offerPage.errors.send")
        : null;
  const nameMissing = nameRefused || (submitted && name.trim().length < 2);
  const agreementMissing = submitted && !agreed;

  function send(answer: Answer) {
    sending.current = true;
    mutation.mutate(answer);
  }

  function submit(event: FormEvent) {
    event.preventDefault();
    if (sending.current) return;
    setNameRefused(false);
    setSubmitted(true);
    if (!declining && name.trim().length >= 2 && agreed) send({ kind: "accept", name: name.trim() });
    if (declining && reason) send({ kind: "decline", reason, note: note.trim() });
  }

  return (
    <form noValidate onSubmit={submit} data-testid="offer-answer" className="space-y-4 print:hidden">
      <h2 className="font-heading text-lg font-semibold">
        {t(declining ? "offerPage.decline.title" : "offerPage.sign.title")}
      </h2>
      {declining ? (
        <>
          <div className="space-y-2">
            <Label htmlFor="offer-decline-reason">{t("offerPage.decline.reason")}</Label>
            <Select value={reason ?? ""} onValueChange={(value) => setReason(value as DeclineReason)}>
              <SelectTrigger id="offer-decline-reason" className="w-full" data-testid="offer-decline-reason">
                <SelectValue placeholder={t("offerPage.decline.choose")} />
              </SelectTrigger>
              <SelectContent>
                {DECLINE_REASONS.map((value) => (
                  <SelectItem key={value} value={value} data-testid={`offer-reason-${value}`}>
                    {t(`offerPage.reasons.${value}`)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            {submitted && !reason && (
              <p role="alert" data-testid="offer-reason-error" className="text-destructive text-sm">
                {t("offerPage.decline.reasonError")}
              </p>
            )}
          </div>
          <div className="space-y-2">
            <Label htmlFor="offer-decline-note">{t("offerPage.decline.note")}</Label>
            <Textarea
              id="offer-decline-note"
              maxLength={1000}
              value={note}
              onChange={(event) => setNote(event.target.value)}
              data-testid="offer-decline-note"
            />
          </div>
        </>
      ) : (
        <>
          <Disclosure text={offer.disclosure.text} />
          <div className="space-y-2">
            <Label htmlFor="offer-signature">{t("offerPage.sign.name")}</Label>
            <Input
              id="offer-signature"
              autoComplete="name"
              maxLength={200}
              value={name}
              aria-invalid={nameMissing}
              aria-describedby={nameMissing ? "offer-signature-error" : undefined}
              onChange={(event) => setName(event.target.value)}
              data-testid="offer-signature"
            />
            {nameMissing && (
              <p id="offer-signature-error" role="alert" className="text-destructive text-sm">
                {t("offerPage.sign.nameError")}
              </p>
            )}
          </div>
          <div className="flex items-center gap-2">
            <Checkbox
              id="offer-agree"
              checked={agreed}
              onCheckedChange={(value) => setAgreed(value === true)}
              data-testid="offer-agree"
            />
            <Label htmlFor="offer-agree">{t("offerPage.sign.agree")}</Label>
          </div>
          {agreementMissing && (
            <p role="alert" data-testid="offer-agree-error" className="text-destructive text-sm">
              {t("offerPage.sign.agreeError")}
            </p>
          )}
        </>
      )}
      {failure && (
        <p role="alert" data-testid="offer-answer-error" className="text-destructive text-sm">
          {failure}
        </p>
      )}
      <div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
        <Button
          type="submit"
          variant={declining ? "destructive" : "default"}
          disabled={mutation.isPending}
          data-testid={declining ? "offer-decline-confirm" : "offer-accept"}
        >
          {t(declining ? "offerPage.decline.confirm" : "offerPage.sign.accept")}
        </Button>
        <Button
          type="button"
          variant="ghost"
          disabled={mutation.isPending}
          onClick={() => {
            setDeclining(!declining);
            setSubmitted(false);
            mutation.reset();
          }}
          data-testid="offer-decline-toggle"
        >
          {t(declining ? "offerPage.decline.back" : "offerPage.sign.declineInstead")}
        </Button>
      </div>
    </form>
  );
}
