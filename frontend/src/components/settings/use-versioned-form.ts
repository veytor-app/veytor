import { useCallback, useEffect, useRef, useState } from "react";

import { type FetchQueryOptions, type QueryKey, useQueryClient } from "@tanstack/react-query";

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
 * background read brought in. With no open edit, a newer configuration replaces the values. After an
 * out-of-date refusal or a lost answer it reads the configuration again.
 */
export function useVersionedForm<Stored extends { version: string }, Values extends FieldValues, Key extends QueryKey>({
  form,
  stored,
  query,
  valuesOf,
  secret,
  sameEndpoint,
  openOutsideForm = false,
}: {
  form: UseFormReturn<Values>;
  stored: Stored | null;
  query: FetchQueryOptions<Stored | null, Error, Stored | null, Key> & { queryKey: Key };
  valuesOf: (stored: Stored | null) => Values;
  /** The write-only field. */
  secret: keyof Values & string;
  /** Whether a secret typed for one configuration would go to the same place with the other. */
  sameEndpoint: (mine: Values, theirs: Values) => boolean;
  /** An edit the form's values do not show yet. */
  openOutsideForm?: boolean;
}) {
  const queryClient = useQueryClient();
  const base = useRef(stored);
  const [notice, setNotice] = useState<SaveNotice | null>(null);

  const adopt = useCallback(
    (latest: Stored | null) => {
      base.current = latest;
      form.reset(valuesOf(latest) as DefaultValues<Values>);
    },
    [form, valuesOf],
  );

  useEffect(() => {
    if (!openOutsideForm && JSON.stringify(form.getValues()) === JSON.stringify(valuesOf(base.current))) {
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
      await queryClient.cancelQueries({ queryKey: query.queryKey, exact: true });
      latest = await queryClient.fetchQuery({ ...query, staleTime: 0 });
    } catch {
      const secretTyped = form.getValues()[secret] !== "";
      if (outdated) {
        // Nobody knows where the stored configuration sends a secret now.
        form.resetField(secret as never);
      }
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
    const next = rebase(valuesOf(base.current), mine, theirs);
    const dropSecret = secretTyped && !sameEndpoint(mine, theirs);
    base.current = latest;
    form.reset((dropSecret ? { ...next, [secret]: "" } : next) as DefaultValues<Values>);
    setNotice({ kind: "changed", secretTyped: dropSecret });
  };

  return {
    /** The version the edit started from, `null` when it saw no configuration. */
    expectedVersion: () => base.current?.version ?? null,
    adopt,
    recover,
    notice,
    clearNotice: () => setNotice(null),
  };
}
