import { useEffect, useRef, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { Textarea } from "@/components/ui/textarea";
import { hasUnitPermission, useMe } from "@/lib/access";
import { type Offer, type OfferAction, refreshOffers, runOfferAction } from "@/lib/offers/api";
import { offerErrorKey, offerErrorWait, problemName } from "@/lib/offers/errors";
import { missingTerms, type Term } from "@/lib/offers/letter";
import { fieldErrorKey } from "@/lib/server-errors";

import { ReplacedNotice } from "./offer-display";
import { OfferEditor } from "./offer-editor";
import { ShareLinkDialog } from "./share-link-dialog";

type Confirm = "recall" | "reopen" | "withdraw" | "reject" | "send" | "resend" | "share";

const TERM_LABELS = {
  base_salary: "offers.fields.base_salary_cents",
  start_date: "offers.fields.start_date",
  sign_on_bonus: "offers.fields.sign_on_bonus_cents",
  variable_pay_target: "offers.fields.variable_pay_target_cents",
  additional_terms: "offers.fields.additional_terms",
} as const satisfies Record<Term, string>;

/** The terms a user has read, which are the only ones Approve may send. */
export type ReadTerms = { offer: string; revision: number };

/** The actions an offer's status allows this user (spec S5 item 3); the API enforces each. */
export function OfferActions({
  unit,
  job,
  offer,
  replaced,
  hold,
  read,
  acknowledge,
}: {
  unit: string;
  job: string;
  offer: Offer;
  /** Another offer is the current one now: what is open stays, and can change nothing. */
  replaced: boolean;
  hold: (offer: string | undefined) => void;
  read: ReadTerms | undefined;
  acknowledge: () => void;
}) {
  const { t, i18n } = useTranslation();
  const me = useMe();
  const client = useQueryClient();
  const [confirm, setConfirm] = useState<Confirm>();
  const [comment, setComment] = useState("");
  // The revision the confirm dialog was opened on: the one its user has read.
  const [openedOn, setOpenedOn] = useState(offer.revision);
  const revised = confirm !== undefined && offer.revision !== openedOn;
  const otherOffer = read !== undefined && read.offer !== offer.id;
  const unread = otherOffer || (read !== undefined && read.revision !== offer.revision);
  const [editing, setEditing] = useState(false);
  const [link, setLink] = useState<string>();
  const shareButton = useRef<HTMLButtonElement>(null);
  const action = useMutation({
    mutationFn: (request: OfferAction) =>
      runOfferAction(unit, confirm ? { ...offer, revision: openedOn } : offer, request),
    // Fail offline: a paused action would run on reconnect, after its confirmation was closed.
    networkMode: "always",
    // A refusal means this page may be stale, so both outcomes read the offer again.
    onSettled: () => refreshOffers(client),
    onSuccess: (result) => {
      setConfirm(undefined);
      if ("url" in result) setLink(result.url);
    },
    // A share answers with a link that signs the offer: keep it no longer than the dialog.
    gcTime: 0,
    onError: (error) => {
      if (problemName(error) !== "validation-failed") setConfirm(undefined);
    },
  });
  const open = confirm !== undefined || editing || link !== undefined;
  useEffect(() => {
    if (!open) return;
    hold(offer.id);
    return () => hold(undefined);
  }, [open, offer.id, hold]);
  const canManage = hasUnitPermission(me, unit, "offers.manage");
  const mine = offer.approvers.find((approver) => approver.user_id === me?.user?.id);
  const submitter = offer.submitted_by;
  const submittedByMe = submitter
    ? ("created_by" in submitter ? submitter.created_by : submitter.id) === me?.user?.id
    : false;
  const deciding =
    offer.status === "pending_approver" &&
    hasUnitPermission(me, unit, "offers.approve") &&
    mine !== undefined &&
    mine.decision !== "approved";
  const canApprove = deciding && (!submittedByMe || me?.user?.org_role === "owner");
  const changed = offer.recipient.changed_since_submission;
  const notReady = problemName(action.error) === "offer-not-ready" ? (action.error as { errors?: Problem[] }) : null;
  // One line per problem; a missing letter term is named, from the offer the server refused.
  const terms = missingTerms(offer);
  const notReadyLines = new Map(
    (notReady?.errors ?? []).flatMap((item): [string, string][] =>
      item.code === "offer.term_missing_from_letter" && terms.length > 0
        ? terms.map((term) => [
            term,
            t("offers.errors.termMissing", { term: t(TERM_LABELS[term]), placeholder: `{${term}}` }),
          ])
        : [[`${item.pointer}-${item.code}`, t(fieldErrorKey(i18n, item.code))]],
    ),
  );
  const button = (name: Confirm, visible: boolean) =>
    visible ? (
      <Button
        ref={name === "share" ? shareButton : undefined}
        variant={name === "send" ? "default" : "outline"}
        disabled={action.isPending}
        data-testid={`offer-${name}`}
        onClick={() => {
          action.reset();
          setComment("");
          setOpenedOn(offer.revision);
          setConfirm(name);
        }}
      >
        {t(`offers.actions.${name}`)}
      </Button>
    ) : null;

  return (
    <div className="space-y-3">
      {deciding ? (
        <div className="bg-card rounded-md border p-3 text-sm" data-testid="offer-recipient">
          <p className="text-muted-foreground">{t("offers.recipient.title")}</p>
          {offer.recipient.has_email ? (
            <p {...USER_CONTENT} className="font-mono break-all">
              {offer.recipient.email}
            </p>
          ) : (
            <p>{t("offers.recipient.share")}</p>
          )}
        </div>
      ) : null}
      {deciding && changed ? (
        <p role="alert" data-testid="offer-recipient-changed" className="text-destructive text-sm font-medium">
          {t("offers.recipient.changed")}
        </p>
      ) : null}
      {canApprove && !changed && offer.recipient.tag && unread ? (
        <div className="bg-card space-y-2 rounded-md border p-3 text-sm">
          <p role="alert" data-testid="offer-approve-revised" className="text-destructive font-medium">
            {otherOffer
              ? t("offers.approveRevised.otherOfferMessage")
              : t("offers.approveRevised.message", { revision: offer.revision })}
          </p>
          <Button variant="outline" data-testid="offer-approve-acknowledge" onClick={acknowledge}>
            {otherOffer
              ? t("offers.approveRevised.otherOfferAcknowledge")
              : t("offers.approveRevised.acknowledge", { revision: offer.revision })}
          </Button>
        </div>
      ) : null}
      {action.isError && confirm === undefined ? (
        <div role="alert" data-testid="offer-action-error" className="text-destructive space-y-1 text-sm font-medium">
          <p>
            {t(
              offerErrorKey(action.error, {
                rejectedStage:
                  (action.variables?.action === "submit" && offer.status === "draft") ||
                  (action.variables?.action === "send" && offer.status === "approved"),
                unanswered: ["send", "resend", "share"].includes(action.variables?.action ?? ""),
              }),
              { status: t(`offers.statuses.${offer.status}`), ...offerErrorWait(action.error) },
            )}
          </p>
          {notReadyLines.size > 0 ? (
            <ul className="list-disc pl-5">
              {Array.from(notReadyLines, ([key, line]) => (
                <li key={key} data-testid="offer-not-ready-item">
                  {line}
                </li>
              ))}
            </ul>
          ) : null}
        </div>
      ) : null}
      <div className="flex flex-wrap gap-2">
        {canManage && offer.status === "draft" ? (
          <>
            <Button
              disabled={action.isPending}
              data-testid="offer-submit"
              onClick={() => action.mutate({ action: "submit" })}
            >
              {t("offers.actions.submit")}
            </Button>
            <Button
              variant="outline"
              disabled={action.isPending}
              data-testid="offer-edit"
              onClick={() => setEditing(true)}
            >
              {t("offers.actions.edit")}
            </Button>
          </>
        ) : null}
        {canApprove && !changed && offer.recipient.tag ? (
          <Button
            disabled={unread || action.isPending}
            data-testid="offer-approve"
            onClick={() => action.mutate({ action: "approve", recipientTag: offer.recipient.tag ?? "" })}
          >
            {t("offers.actions.approve")}
          </Button>
        ) : null}
        {button("send", canManage && offer.status === "approved")}
        {button("resend", canManage && offer.status === "sent_to_candidate")}
        {button("share", canManage && offer.status === "sent_to_candidate")}
        {button("reject", deciding)}
        {button("recall", canManage && offer.status === "pending_approver")}
        {button("reopen", canManage && offer.status === "approved")}
        {button(
          "withdraw",
          canManage && ["draft", "pending_approver", "approved", "sent_to_candidate"].includes(offer.status),
        )}
      </div>
      {editing ? (
        <OfferEditor
          unit={unit}
          job={job}
          offer={offer}
          initialErrors={notReady?.errors ?? []}
          replaced={replaced}
          close={() => {
            action.reset();
            setEditing(false);
          }}
        />
      ) : null}
      <AlertDialog open={confirm !== undefined} onOpenChange={(open) => (open ? undefined : setConfirm(undefined))}>
        {confirm ? (
          <AlertDialogContent data-testid="offer-confirm">
            <AlertDialogHeader>
              <AlertDialogTitle>{t(`offers.confirm.${confirm}.title`)}</AlertDialogTitle>
              <AlertDialogDescription>
                {/* Without an email nothing is delivered, and a resend still ends the link staff handed over. */}
                {(confirm === "send" || confirm === "resend") && !offer.recipient.has_email
                  ? t(`offers.confirm.${confirm}.descriptionNoEmail`)
                  : t(`offers.confirm.${confirm}.description`)}
              </AlertDialogDescription>
            </AlertDialogHeader>
            {(confirm === "send" || confirm === "resend") && changed ? (
              <div role="alert" data-testid="offer-confirm-contact-changed" className="rounded-md border p-3 text-sm">
                <p className="text-destructive font-medium">{t("offers.confirm.contactChanged")}</p>
                {offer.recipient.has_email ? (
                  <p {...USER_CONTENT} className="font-mono break-all">
                    {offer.recipient.email}
                  </p>
                ) : null}
              </div>
            ) : null}
            {confirm === "reject" ? (
              <div className="flex flex-col gap-2">
                <Label htmlFor="offer-reject-comment">{t("offers.confirm.reject.comment")}</Label>
                <Textarea
                  id="offer-reject-comment"
                  data-testid="offer-reject-comment"
                  value={comment}
                  maxLength={1000}
                  onChange={(event) => setComment(event.target.value)}
                />
                {action.isError ? (
                  <p role="alert" data-testid="offer-reject-error" className="text-destructive text-sm font-medium">
                    {t(offerErrorKey(action.error), offerErrorWait(action.error))}
                  </p>
                ) : null}
              </div>
            ) : null}
            {replaced ? <ReplacedNotice /> : null}
            {revised && !replaced ? (
              <p role="alert" data-testid="offer-revised" className="text-destructive text-sm font-medium">
                {t("offers.revised")}
              </p>
            ) : null}
            <AlertDialogFooter>
              <AlertDialogCancel data-testid="offer-confirm-cancel">{t("offers.actions.cancel")}</AlertDialogCancel>
              <Button
                variant={confirm === "withdraw" || confirm === "reject" ? "destructive" : "default"}
                disabled={replaced || revised || action.isPending || (confirm === "reject" && comment.trim() === "")}
                data-testid="offer-confirm-submit"
                onClick={() =>
                  action.mutate(confirm === "reject" ? { action: "reject", comment } : { action: confirm })
                }
              >
                {t(`offers.actions.${confirm}`)}
              </Button>
            </AlertDialogFooter>
          </AlertDialogContent>
        ) : null}
      </AlertDialog>
      <ShareLinkDialog
        link={link}
        replaced={replaced}
        returnFocus={shareButton}
        close={() => {
          action.reset();
          setLink(undefined);
        }}
      />
    </div>
  );
}

type Problem = { pointer: string; code?: string };
