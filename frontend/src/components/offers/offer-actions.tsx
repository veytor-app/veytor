import { useState } from "react";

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
import { offerErrorKey, problemName } from "@/lib/offers/errors";
import { fieldErrorKey } from "@/lib/server-errors";

import { OfferEditor } from "./offer-editor";

type Confirm = "recall" | "reopen" | "withdraw" | "reject";

/** The actions an offer's status allows this user (spec S5 item 3); the API enforces each. */
export function OfferActions({ unit, job, offer }: { unit: string; job: string; offer: Offer }) {
  const { t, i18n } = useTranslation();
  const me = useMe();
  const client = useQueryClient();
  const [confirm, setConfirm] = useState<Confirm>();
  const [comment, setComment] = useState("");
  const [editing, setEditing] = useState(false);
  const action = useMutation({
    mutationFn: (request: OfferAction) => runOfferAction(unit, offer, request),
    // A refusal means this page may be stale, so both outcomes read the offer again.
    onSettled: () => refreshOffers(client),
    onSuccess: () => setConfirm(undefined),
    onError: (error) => {
      if (problemName(error) !== "validation-failed") setConfirm(undefined);
    },
  });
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
  const button = (name: Confirm, visible: boolean) =>
    visible ? (
      <Button
        variant="outline"
        disabled={action.isPending}
        data-testid={`offer-${name}`}
        onClick={() => {
          action.reset();
          setComment("");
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
      {action.isError && confirm === undefined ? (
        <div role="alert" data-testid="offer-action-error" className="text-destructive space-y-1 text-sm font-medium">
          <p>
            {t(
              offerErrorKey(action.error, {
                rejectedStage: action.variables?.action === "submit" && offer.status === "draft",
              }),
              { status: t(`offers.statuses.${offer.status}`) },
            )}
          </p>
          {notReady?.errors ? (
            <ul className="list-disc pl-5">
              {notReady.errors.map((item) => (
                <li key={`${item.pointer}-${item.code}`} data-testid="offer-not-ready-item">
                  {t(fieldErrorKey(i18n, item.code))}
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
            disabled={action.isPending}
            data-testid="offer-approve"
            onClick={() => action.mutate({ action: "approve", recipientTag: offer.recipient.tag ?? "" })}
          >
            {t("offers.actions.approve")}
          </Button>
        ) : null}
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
              <AlertDialogDescription>{t(`offers.confirm.${confirm}.description`)}</AlertDialogDescription>
            </AlertDialogHeader>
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
                    {t(offerErrorKey(action.error))}
                  </p>
                ) : null}
              </div>
            ) : null}
            <AlertDialogFooter>
              <AlertDialogCancel data-testid="offer-confirm-cancel">{t("offers.actions.cancel")}</AlertDialogCancel>
              <Button
                variant={confirm === "withdraw" || confirm === "reject" ? "destructive" : "default"}
                disabled={action.isPending || (confirm === "reject" && comment.trim() === "")}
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
    </div>
  );
}

type Problem = { pointer: string; code?: string };
