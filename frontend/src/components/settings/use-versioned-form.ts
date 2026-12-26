import { useCallback, useEffect, useRef, useState } from "react";

import { type QueryKey, useQueryClient } from "@tanstack/react-query";

import type { DefaultValues, FieldValues, UseFormReturn } from "react-hook-form";

import { isOutdatedSave, isSaveOutcomeUnknown, rebase } from "@/lib/versioned-save";

/**
 * What the page says after a save it cannot call done or refused. `secretTyped` says that a key or
 * secret was in the field, so the page can say what became of it.
 */
export type SaveNotice = {
  kind: "changed" | "changedUnread" | "unconfirmed" | "unconfirmedUnread";
  secretTyped: boolean;
};

/**
 * A settings form that replaces a whole configuration (ADR 0022 §2 to §4). It remembers the
 * configuration the edit started from, so a save carries that version and never a newer one that a
 * background read brought in. The page judges the edit against that same `base`, so such a read never
 * stops the save that the server would refuse as out of date. With no open edit, a newer configuration replaces the values. After an
 * out-of-date refusal or a lost answer it reads the configuration again.
 */
export function useVersionedForm<Stored extends { version: string }, Values extends FieldValues>({
  form,
  stored,
  queryKey,
  read,
  valuesOf,
  secret,
  sameEndpoint,
  openOutsideForm = false,
}: {
  form: UseFormReturn<Values>;
  stored: Stored | null;
  queryKey: QueryKey;
  /** Reads the configuration from the server, past anything cached. It must fail, not wait, offline. */
  read: () => Promise<Stored | null>;
  valuesOf: (stored: Stored | null) => Values;
  /** The write-only field. */
  secret: keyof Values & string;
  /** Whether a secret typed for one configuration would go to the same place with the other. */
  sameEndpoint: (mine: Values, theirs: Values) => boolean;
  /** An edit the form's values do not show yet. */
  openOutsideForm?: boolean;
}) {
  const queryClient = useQueryClient();
  // The ref is what a save and its recovery read; the state is what the page renders.
  const baseRef = useRef(stored);
  const [base, setBase] = useState(stored);
  const [notice, setNotice] = useState<SaveNotice | null>(null);

  const startFrom = useCallback((latest: Stored | null) => {
    baseRef.current = latest;
    setBase(latest);
  }, []);

  const adopt = useCallback(
    (latest: Stored | null) => {
      startFrom(latest);
      form.reset(valuesOf(latest) as DefaultValues<Values>);
    },
    [form, valuesOf, startFrom],
  );

  useEffect(() => {
    if (!openOutsideForm && JSON.stringify(form.getValues()) === JSON.stringify(valuesOf(baseRef.current))) {
      adopt(stored);
    }
  }, [stored, openOutsideForm, form, valuesOf, adopt]);

  /** Handles an out-of-date refusal or a lost answer; other failures keep their own message. */
  const recover = async (error: unknown): Promise<void> => {
    const outdated = isOutdatedSave(error);
    if (!outdated && !isSaveOutcomeUnknown(error)) {
      return;
    }
    let latest: Stored | null;
    try {
      // A read that started before the save could answer with what was stored then.
      await queryClient.cancelQueries({ queryKey, exact: true });
      latest = await read();
    } catch {
      const secretTyped = form.getValues()[secret] !== "";
      // Nobody knows what is stored now, or where it sends a secret: the notice asks for it again.
      form.resetField(secret as never, { defaultValue: "" as never });
      setNotice({ kind: outdated ? "changedUnread" : "unconfirmedUnread", secretTyped });
      return;
    }
    const mine = form.getValues();
    const secretTyped = mine[secret] !== "";
    if (!outdated) {
      adopt(latest);
      setNotice({ kind: "unconfirmed", secretTyped });
      return;
    }
    const theirs = valuesOf(latest);
    const next = rebase(valuesOf(baseRef.current), mine, theirs);
    const dropSecret = secretTyped && !sameEndpoint(mine, theirs);
    startFrom(latest);
    form.reset((dropSecret ? { ...next, [secret]: "" } : next) as DefaultValues<Values>);
    setNotice({ kind: "changed", secretTyped: dropSecret });
  };

  return {
    /** The configuration the edit started from. */
    base,
    /** The version the edit started from, `null` when it saw no configuration. */
    expectedVersion: () => baseRef.current?.version ?? null,
    adopt,
    recover,
    notice,
    clearNotice: () => setNotice(null),
  };
}
