import { useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Sheet, SheetContent, SheetDescription, SheetTitle } from "@/components/ui/sheet";
import { isWriteOutcomeUnknown } from "@/lib/api-client";
import { CANDIDATE_LOCALES } from "@/lib/candidates";

import {
  type Draft,
  findSavedSequence,
  refreshLibrary,
  type Scope,
  type Sequence,
  saveSequence,
  sequenceChanges,
  transition,
  useSourcingWrite,
} from "./api";
import { Choice, useWriteErrors } from "./fields";
import { SequencePreview } from "./preview";
import { StepFields } from "./step-fields";
import { newStep, ordered } from "./templates";

type Action = "activate" | "archive" | "discard";
function draftFor(sequence: Sequence): Draft {
  return { name: sequence.name, locale: sequence.locale, steps: sequence.steps };
}
export function SequenceEditor({
  scope,
  initial,
  close,
  open,
  canPreview,
}: {
  scope: Scope;
  initial: Sequence | null;
  close: () => void;
  open: boolean;
  canPreview: boolean;
}) {
  const { t, i18n } = useTranslation();
  const client = useQueryClient();
  const [saved, setSaved] = useState(initial);
  const [draft, setDraft] = useState<Draft>(() =>
    initial
      ? draftFor(initial)
      : { name: "", locale: i18n.language === "pt-BR" ? "pt-BR" : "en-US", steps: [newStep("email", 0)] },
  );
  const [action, setAction] = useState<Action>();
  const [selected, select] = useState("");
  const dirty = !saved || Object.keys(sequenceChanges(saved, draft)).length > 0;
  const [changed, setChanged] = useState(false);
  const [reconciled, setReconciled] = useState(false);
  function apply(result: Sequence) {
    setChanged(false);
    setSaved(result);
    setDraft(draftFor(result));
  }
  function reconcile(rows: Sequence[]) {
    const match = findSavedSequence(rows, saved, draft);
    if (match) {
      apply(match);
      setReconciled(true);
    }
  }
  const check = useMutation({
    mutationFn: () => refreshLibrary(client, scope),
    onSuccess: (library) => {
      if (library) close();
    },
  });
  const write = useSourcingWrite(
    scope,
    (operation: "save" | "activate" | "archive") =>
      operation === "save" || !saved ? saveSequence(scope, saved, draft) : transition(scope, saved.id, operation),
    apply,
    reconcile,
  );
  const uncertain = isWriteOutcomeUnknown(write.error);
  const locked = write.isPending || (uncertain && !reconciled);
  function submit(operation: "save" | "activate" | "archive") {
    if (locked) return;
    check.reset();
    setReconciled(false);
    write.mutate(operation);
  }
  const { message, field } = useWriteErrors(write.error);
  const archived = saved?.status === "archived";
  const steps = draft.steps;
  const replace = (next: Draft["steps"]) => setDraft({ ...draft, steps: ordered(next) });
  function requestClose() {
    if (write.isPending || check.isPending) return;
    if (dirty && !uncertain) setAction("discard");
    else close();
  }
  return (
    <Sheet
      open
      onOpenChange={(visible) => {
        if (!visible) requestClose();
      }}
    >
      <SheetContent
        className="w-full overflow-y-auto p-5 sm:max-w-xl"
        closeLabel={t("sourcing.close")}
        closeTestId="sourcing-close"
        data-testid="sourcing-editor"
      >
        <SheetTitle>{t("sourcing.editor")}</SheetTitle>
        <SheetDescription>{t("sourcing.editorHint")}</SheetDescription>
        {saved && <p data-testid={`sourcing-${saved.status}`}>{t(`sourcing.${saved.status}`)}</p>}
        <form
          className="grid min-w-0 gap-4"
          onSubmit={(event) => {
            event.preventDefault();
            if (dirty) submit("save");
          }}
        >
          <fieldset disabled={archived || locked} className="grid min-w-0 gap-4">
            <FieldShell label={t("sourcing.name")} testId="sourcing-name" error={field("/name")}>
              {(control) => (
                <Input
                  {...control}
                  required
                  data-testid="sourcing-name"
                  value={draft.name}
                  onChange={(event) => setDraft({ ...draft, name: event.target.value })}
                />
              )}
            </FieldShell>
            <Choice
              id="sequence-locale"
              label={t("sourcing.locale")}
              value={draft.locale}
              options={CANDIDATE_LOCALES}
              display={(item) => t(`jobs.languages.${item}`)}
              change={(locale) => setDraft({ ...draft, locale })}
            />
            {steps.map((step, index) => (
              <StepFields
                key={step.id}
                step={step}
                index={index}
                total={steps.length}
                error={field}
                findings={dirty ? [] : (saved?.findings ?? [])}
                change={(next) => replace(steps.map((item, i) => (i === index ? next : item)))}
                remove={() => replace(steps.filter((_, i) => i !== index))}
                move={(delta) => {
                  const next = [...steps];
                  next.splice(index, 1);
                  next.splice(index + delta, 0, step);
                  replace(next);
                }}
              />
            ))}
            <Button
              variant="outline"
              type="button"
              disabled={steps.length >= 5}
              onClick={() => replace([...steps, newStep("email", 1)])}
              data-testid="sourcing-add"
            >
              {t("sourcing.addStep")}
            </Button>
          </fieldset>
          {message && (
            <p role="alert" className="text-destructive" data-testid="sourcing-write-error">
              {uncertain ? t(reconciled ? "sourcing.reconciled" : "sourcing.checkLibrary") : message}
            </p>
          )}
          {uncertain && !reconciled && (
            <>
              {check.isError && (
                <p role="alert" data-testid="sourcing-check-failed">
                  {t("sourcing.loadFailed")}
                </p>
              )}
              <Button
                type="button"
                variant="outline"
                disabled={check.isPending}
                onClick={() => check.mutate()}
                data-testid="sourcing-check-library"
              >
                {t("sourcing.viewLibrary")}
              </Button>
            </>
          )}
          {!archived && (
            <div className="flex flex-wrap justify-end gap-2">
              {!dirty && saved?.status === "draft" && open && (
                <Button
                  variant="outline"
                  type="button"
                  disabled={locked}
                  onClick={() => setAction("activate")}
                  data-testid="sourcing-activate"
                >
                  {t("sourcing.activate")}
                </Button>
              )}
              {!dirty && saved?.status === "active" && (
                <Button
                  variant="outline"
                  type="button"
                  disabled={locked}
                  onClick={() => setAction("archive")}
                  data-testid="sourcing-archive"
                >
                  {t("sourcing.archive")}
                </Button>
              )}
              <Button disabled={!dirty || locked} data-testid="sourcing-save">
                {t("sourcing.save")}
              </Button>
            </div>
          )}
        </form>
        {changed && !dirty && (
          <p role="status" data-testid="sourcing-preview-changed">
            {t("sourcing.previewChanged")}
          </p>
        )}
        {saved && !dirty && canPreview && !write.isPending && (
          <SequencePreview
            key={saved.updated_at}
            scope={scope}
            sequence={saved}
            selected={selected}
            select={select}
            refresh={(latest) => {
              if (dirty || write.isPending) return;
              apply(latest);
              setChanged(true);
            }}
          />
        )}
        <AlertDialog
          open={!!action}
          onOpenChange={(visible) => {
            if (!visible) setAction(undefined);
          }}
        >
          {action && (
            <AlertDialogContent>
              <AlertDialogTitle>{t(`sourcing.${action}`)}</AlertDialogTitle>
              <AlertDialogDescription>{t(`sourcing.${action}Hint`)}</AlertDialogDescription>
              <AlertDialogFooter>
                <AlertDialogCancel data-testid="sourcing-back">{t("sourcing.cancel")}</AlertDialogCancel>
                <AlertDialogAction
                  data-testid="sourcing-confirm"
                  onClick={() => (action === "discard" ? close() : submit(action))}
                >
                  {t(`sourcing.${action}`)}
                </AlertDialogAction>
              </AlertDialogFooter>
            </AlertDialogContent>
          )}
        </AlertDialog>
      </SheetContent>
    </Sheet>
  );
}
