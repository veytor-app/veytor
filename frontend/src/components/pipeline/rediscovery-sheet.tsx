import { useEffect, useEffectEvent, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Justification } from "@/components/talent-pool/justification";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { refreshActive } from "@/lib/background-reads";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import type { Stage } from "@/lib/pipeline/api";
import {
  type AddPlan,
  addPlanQuery,
  addSuggestion,
  dismissSuggestion,
  endsAdd,
  isDecidedOrGone,
  rediscoveryKey,
  type Suggestion,
} from "@/lib/pipeline/rediscovery";
import { bindToIdentity } from "@/lib/session";
import { contactLine } from "@/lib/talent-pool";

import { stageName } from "./labels";
import { RediscoveredBadge } from "./rediscovered-badge";
import { rediscoveryProblem } from "./rediscovery-problem";

type Props = {
  unit: string;
  job: string;
  stages: Stage[];
  suggestion: Suggestion | undefined;
  canManage: boolean;
  close: () => void;
  added: () => void;
  /** The suggestion was added or dismissed here. */
  decided: () => void;
  showApplication: (id: string) => void;
  restoreFocus: () => void;
};

export function RediscoverySheet({ suggestion, close, restoreFocus, ...props }: Props) {
  const { t } = useTranslation();
  // The drawer slides out with the suggestion it showed, not empty.
  const [shown, setShown] = useState(suggestion);
  if (suggestion && suggestion !== shown) setShown(suggestion);
  return (
    <Sheet
      open={Boolean(suggestion)}
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <SheetContent
        closeLabel={t("pipeline.close")}
        closeTestId="rediscovery-sheet-close"
        className="w-full overflow-y-auto sm:max-w-lg"
        data-testid="rediscovery-sheet"
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          restoreFocus();
        }}
      >
        <SheetHeader>
          <SheetTitle className="text-muted-foreground font-sans text-sm font-semibold tracking-normal">
            {t("pipeline.rediscovery.suggestion")}
          </SheetTitle>
          <SheetDescription className="sr-only">{t("pipeline.rediscovery.sheetDescription")}</SheetDescription>
        </SheetHeader>
        {shown && <Details key={shown.id} suggestion={shown} closing={!suggestion} close={close} {...props} />}
      </SheetContent>
    </Sheet>
  );
}

function Details({
  unit,
  job,
  stages,
  suggestion,
  canManage,
  close,
  added,
  decided,
  showApplication,
  closing,
}: Omit<Props, "suggestion" | "restoreFocus"> & { suggestion: Suggestion; closing: boolean }) {
  const { t, i18n } = useTranslation();
  const client = useQueryClient();
  const [confirming, setConfirming] = useState(false);
  const { candidate, justification, rank, id } = suggestion;
  const name = candidate.anonymized ? t("pipeline.anonymizedCandidate") : candidate.full_name;
  const line = contactLine(candidate);
  const reload = () => void refreshActive(client, rediscoveryKey(unit, job)).catch(() => undefined);

  // Offline, neither write is sent; an attempt with an unknown outcome stays the thing to say.
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));

  const dismiss = useMutation({
    mutationFn: () => write(() => dismissSuggestion(unit, id)),
    onMutate: () => bindToIdentity(),
    onSuccess: (_data, _variables, identity) =>
      identity(() => {
        reload();
        decided();
        close();
      }),
    onError: (error, _variables, identity) => {
      if (!isNotSent(error)) identity?.(reload);
    },
  });
  // Nothing is left to do with a suggestion that is gone or already decided: the message says which.
  const over = isDecidedOrGone(dismiss.error);

  const distance = justification.distance;
  return (
    <div inert={closing} className="flex flex-col gap-4 px-4 pb-6">
      <div className="flex min-w-0 items-center gap-3">
        <PersonAvatar id={candidate.id} name={candidate.full_name} />
        <div className="min-w-0">
          <p className="font-display truncate text-xl font-semibold" data-testid="rediscovery-sheet-name">
            <bdi {...USER_CONTENT}>{name}</bdi>
          </p>
          {line.kind === "value" ? (
            <p className="text-muted-foreground text-sm break-all" {...USER_CONTENT}>
              {line.value}
            </p>
          ) : line.kind === "none" && !candidate.anonymized ? (
            <p className="text-muted-foreground text-sm italic">{t("talentPool.noEmail")}</p>
          ) : null}
        </div>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <RediscoveredBadge testId="rediscovery-sheet-badge" />
        <span className="text-muted-foreground text-sm">{t("pipeline.rediscovery.rank", { rank })}</span>
      </div>
      <p className="text-muted-foreground text-sm" data-testid="rediscovery-consent">
        {t("pipeline.rediscovery.consent")}
      </p>
      <p className="text-sm" data-testid="rediscovery-experience">
        {t("talentPool.years", { count: justification.experience_years })}
        {distance &&
          ` · ${new Intl.NumberFormat(i18n.language, { maximumFractionDigits: 1 }).format(distance.value)} ${distance.unit}`}
      </p>
      <div className="bg-card shadow-card rounded-xl border p-4 text-sm">
        <Justification justification={justification} testId="rediscovery-why" />
      </div>
      <Button asChild variant="link" className="self-start px-0">
        <Link to="/candidates/$candidateId" params={{ candidateId: candidate.id }} data-testid="rediscovery-candidate">
          {t("pipeline.rediscovery.openCandidate")}
        </Link>
      </Button>
      {dismiss.isError && (
        <p role="alert" data-testid="rediscovery-dismiss-error" className="text-destructive text-sm">
          {rediscoveryProblem(t, dismiss.error)}
        </p>
      )}
      {canManage && !over && (
        <div className="flex flex-wrap gap-2">
          <Button data-testid="rediscovery-add" disabled={dismiss.isPending} onClick={() => setConfirming(true)}>
            {t("pipeline.rediscovery.add")}
          </Button>
          <Button
            variant="outline"
            data-testid="rediscovery-dismiss"
            disabled={dismiss.isPending}
            onClick={() => dismiss.mutate()}
          >
            {t("pipeline.rediscovery.dismiss")}
          </Button>
        </div>
      )}
      {confirming && (
        <AddDialog
          unit={unit}
          stages={stages}
          suggestion={id}
          name={name}
          write={write}
          cancel={(over) => {
            setConfirming(false);
            if (!over) return;
            decided();
            close();
          }}
          failed={reload}
          added={() => {
            setConfirming(false);
            reload();
            added();
            decided();
            close();
          }}
          showApplication={(application) => {
            setConfirming(false);
            close();
            showApplication(application);
          }}
        />
      )}
    </div>
  );
}

/** Confirms an add with the stage and the automations it runs, as the server planned them (spec §7.5). */
function AddDialog({
  unit,
  stages,
  suggestion,
  name,
  write,
  cancel,
  failed,
  added,
  showApplication,
}: {
  unit: string;
  stages: Stage[];
  suggestion: string;
  name: string;
  write: ReturnType<typeof onlineWrites>;
  /** `over`: the suggestion is gone or already decided, so the drawer closes too. */
  cancel: (over: boolean) => void;
  failed: () => void;
  added: () => void;
  showApplication: (id: string) => void;
}) {
  const { t } = useTranslation();
  const read = useQuery(addPlanQuery(unit, suggestion));
  const [changed, setChanged] = useState<AddPlan>();
  const plan = changed ?? read.data;
  const add = useMutation({
    mutationFn: (token: string) => write(() => addSuggestion(unit, suggestion, token)),
    onMutate: () => bindToIdentity(),
    onSuccess: (_data, _token, identity) => identity(added),
    onError: (error, _token, identity) =>
      identity?.(() => {
        if (isNotSent(error)) return;
        if (isApiError(error) && error.addPlan) setChanged(error.addPlan);
        else failed();
      }),
  });
  const error = add.error ?? read.error;
  const ended = !plan && endsAdd(read.error);
  // As after a refused add, the column reads again: its card is stale.
  const refresh = useEffectEvent(failed);
  useEffect(() => {
    if (ended) refresh();
  }, [ended]);
  const planChanged = isApiError(add.error) && Boolean(add.error.addPlan);
  // Only a changed plan is confirmed again here: every other refusal ends this dialog.
  // An add that never left keeps its confirm button.
  const notSent = isNotSent(add.error);
  const refused = ended || (add.isError && !planChanged && !notSent);
  const existing = isApiError(error) ? error.pipelineConflict?.application_id : undefined;
  const stage = plan && stageName(t, stages.find(({ id }) => id === plan.stage.id) ?? { name: plan.stage.name });
  return (
    <AlertDialog
      open
      onOpenChange={(open) => {
        if (!open && !add.isPending) cancel(isDecidedOrGone(add.error) || (!plan && isDecidedOrGone(read.error)));
      }}
    >
      <AlertDialogContent data-testid="rediscovery-add-dialog">
        <AlertDialogHeader>
          <AlertDialogTitle>{t("pipeline.rediscovery.confirmTitle", { name })}</AlertDialogTitle>
          <AlertDialogDescription data-testid="rediscovery-add-stage">
            {stage ? t("pipeline.rediscovery.confirmStage", { stage }) : read.isPending && t("pipeline.loading")}
          </AlertDialogDescription>
        </AlertDialogHeader>
        {read.isPending && <QueryLoading testId="rediscovery-plan-loading" label={t("pipeline.loading")} />}
        {read.isError && !plan && !ended && (
          <QueryError
            error={read.error}
            testId="rediscovery-plan-error"
            message={rediscoveryProblem(t, read.error, "read")}
            retryLabel={t("pipeline.retry")}
            onRetry={() => void read.refetch()}
          />
        )}
        {planChanged && (
          <p role="alert" className="text-sm font-medium" data-testid="rediscovery-plan-changed">
            {t("pipeline.rediscovery.planChanged")}
          </p>
        )}
        {plan &&
          (plan.automations.length === 0 ? (
            <p className="text-sm" data-testid="rediscovery-no-automations">
              {t("pipeline.rediscovery.noAutomations")}
            </p>
          ) : (
            <ul className="bg-card divide-y rounded-xl border text-sm" data-testid="rediscovery-automations">
              {plan.automations.map((automation) => (
                <li
                  key={automation.id}
                  className="flex flex-wrap justify-between gap-2 p-3"
                  data-testid={`rediscovery-automation-${automation.kind}`}
                  data-outcome={automation.outcome}
                >
                  <span>{t(`pipeline.runs.type.${automation.kind}`)}</span>
                  <span className="text-muted-foreground">
                    {t(`pipeline.rediscovery.outcome.${automation.outcome}`)}
                  </span>
                </li>
              ))}
            </ul>
          ))}
        {(refused || notSent) && error && (
          <p role="alert" className="text-destructive text-sm" data-testid="rediscovery-add-error">
            {rediscoveryProblem(t, error)}
          </p>
        )}
        <AlertDialogFooter>
          <AlertDialogCancel disabled={add.isPending} data-testid="rediscovery-add-cancel">
            {t(refused ? "pipeline.close" : "pipeline.cancel")}
          </AlertDialogCancel>
          {existing ? (
            <Button data-testid="rediscovery-open-application" onClick={() => showApplication(existing)}>
              {t("pipeline.rediscovery.openApplication")}
            </Button>
          ) : (
            !refused && (
              <AlertDialogAction
                data-testid="rediscovery-add-confirm"
                disabled={!plan || add.isPending}
                onClick={(event) => {
                  // The dialog stays until the server answers: a changed plan is confirmed again.
                  event.preventDefault();
                  if (plan) add.mutate(plan.plan_token);
                }}
              >
                {t("pipeline.rediscovery.confirm")}
              </AlertDialogAction>
            )
          )}
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
