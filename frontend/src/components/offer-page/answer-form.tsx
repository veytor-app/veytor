import { type FormEvent, useRef, useState } from "react";

import { onlineManager, useMutation } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { ApiError, INVALID_RESPONSE_TYPE, isApiError } from "@/lib/api-client";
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

/** Why the last answer did not end in a recorded state on the page. */
export type AnswerProblem = "unconfirmed" | "offline" | "rateLimited";

/**
 * Accept and decline. A lost answer is sent again as it was: the API answers an identical accept
 * again, and a `409` makes the page read and show what was recorded.
 *
 * After any other failure the page reads the offer. A recorded answer is shown. An offer that
 * reads as open proves nothing, because a lost request can still commit later, so the page never
 * says that an answer it sent did not arrive.
 */
export function AnswerForm({
  offer,
  api,
  reload,
  show,
  onChanged,
  problem,
  onProblem,
}: {
  offer: OfferState;
  api: OfferPageApi;
  reload: () => Promise<OfferPageView | null>;
  show: (view: OfferPageView) => void;
  onChanged: () => void;
  problem: AnswerProblem | null;
  onProblem: (problem: AnswerProblem | null) => void;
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
  // What to say if the request fails because the browser was offline when it was sent.
  const offline = useRef<AnswerProblem | null>(null);
  // An answer may be recorded from the moment its response is lost. No later refusal, offline
  // send or switch between accept and decline takes that back, so the message stays.
  const unconfirmed = useRef(problem === "unconfirmed");

  const mutation = useMutation({
    mutationFn: async (answer: Answer) => {
      const next = await (answer.kind === "accept"
        ? api.accept({
            signature_name: answer.name,
            letter_sha256: offer.letter.sha256,
            disclosure_version: offer.disclosure.version,
            disclosure_sha256: offer.disclosure.sha256,
            agree_to_electronic_signature: true,
          })
        : api.decline({ reason: answer.reason, note: answer.note || null }));
      if (!next) throw new ApiError({ type: INVALID_RESPONSE_TYPE, title: "Empty response", status: 200 });
      return next;
    },
    // Offline, fail at once: a paused answer would send the signature by itself on reconnect.
    networkMode: "always",
    retry: (count, error) => {
      if (!offline.current && isLostAnswer(error)) unconfirmed.current = true;
      return onlineManager.isOnline() && count < 2 && isLostAnswer(error);
    },
    retryDelay: (attempt) => 500 * (attempt + 1),
    onSettled: () => {
      sending.current = false;
    },
    onSuccess: (next) => show({ kind: "offer", offer: next }),
    onError: async (error) => {
      const status = isApiError(error) ? error.status : undefined;
      if (isRefusedLink(error)) {
        show({ kind: "invalid" });
      } else if (status === 429 && !unconfirmed.current) {
        onProblem("rateLimited");
      } else if (isApiError(error) && status === 422 && error.errors?.some((f) => f.pointer === "/signature_name")) {
        setNameRefused(true);
        // The refused name says nothing about an earlier answer that may be recorded.
        if (unconfirmed.current) onProblem("unconfirmed");
      } else if (status === 0 && offline.current) {
        onProblem(offline.current);
      } else {
        const next = await reload();
        const changed =
          status === 422 &&
          next?.kind === "offer" &&
          (next.offer.letter.sha256 !== offer.letter.sha256 ||
            next.offer.disclosure.sha256 !== offer.disclosure.sha256);
        if (changed) onChanged();
        else {
          unconfirmed.current = true;
          onProblem("unconfirmed");
        }
      }
    },
  });

  const nameMissing = nameRefused || (submitted && name.trim().length < 2);
  const agreementMissing = submitted && !agreed;
  const reasonMissing = submitted && !reason;

  function send(answer: Answer) {
    sending.current = true;
    // An earlier answer that may be recorded stays the thing to say.
    offline.current = onlineManager.isOnline() ? null : unconfirmed.current ? "unconfirmed" : "offline";
    onProblem(null);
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
              <SelectTrigger
                id="offer-decline-reason"
                className="w-full"
                aria-invalid={reasonMissing}
                aria-describedby={reasonMissing ? "offer-reason-error" : undefined}
                data-testid="offer-decline-reason"
              >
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
            {reasonMissing && (
              <p
                id="offer-reason-error"
                role="alert"
                data-testid="offer-reason-error"
                className="text-destructive text-sm"
              >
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
              aria-invalid={agreementMissing}
              aria-describedby={agreementMissing ? "offer-agree-error" : undefined}
              onCheckedChange={(value) => setAgreed(value === true)}
              data-testid="offer-agree"
            />
            <Label htmlFor="offer-agree">{t("offerPage.sign.agree")}</Label>
          </div>
          {agreementMissing && (
            <p id="offer-agree-error" role="alert" data-testid="offer-agree-error" className="text-destructive text-sm">
              {t("offerPage.sign.agreeError")}
            </p>
          )}
        </>
      )}
      {problem && (
        <p role="alert" data-testid="offer-answer-error" className="text-destructive text-sm">
          {t(`offerPage.errors.${problem}`)}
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
            if (!unconfirmed.current) onProblem(null);
          }}
          data-testid="offer-decline-toggle"
        >
          {t(declining ? "offerPage.decline.back" : "offerPage.sign.declineInstead")}
        </Button>
      </div>
    </form>
  );
}
