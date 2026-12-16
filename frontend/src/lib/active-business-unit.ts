/**
 * The active business unit (spec §11 S5 AC 1, glossary "Active business unit"): a UI choice, kept
 * per user in `localStorage`, never sent to the API as a header. The API always takes the unit from
 * the path. Archived units are never active.
 */
import { useCallback, useSyncExternalStore } from "react";

import { useMe } from "./access";
import { readPreference, STORAGE_KEYS, writePreference } from "./preferences";
import type { Me } from "./session";

export type MeBusinessUnit = Me["business_units"][number];

/** The `localStorage` key of one user's active unit, so users sharing a browser keep their own. */
export function activeBusinessUnitKey(userId: string): string {
  return `${STORAGE_KEYS.activeBusinessUnit}.${userId}`;
}

/** The units the switcher offers: every unit the user can read that is not archived, in API order. */
export function selectableBusinessUnits(me: Me | undefined): MeBusinessUnit[] {
  return me?.business_units.filter((unit) => !unit.archived) ?? [];
}

/** The stored unit if it is still selectable, else the first selectable unit, else `null`. */
export function resolveActiveBusinessUnit(
  units: readonly MeBusinessUnit[],
  storedId: string | null,
): MeBusinessUnit | null {
  return units.find((unit) => unit.id === storedId) ?? units[0] ?? null;
}

const listeners = new Set<() => void>();

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  // Another tab of the same user changing the active unit.
  globalThis.addEventListener?.("storage", listener);
  return () => {
    listeners.delete(listener);
    globalThis.removeEventListener?.("storage", listener);
  };
}

/** Stores the user's active unit and tells every component that shows it. */
export function storeActiveBusinessUnit(userId: string, businessUnitId: string): void {
  writePreference(activeBusinessUnitKey(userId), businessUnitId);
  for (const listener of listeners) {
    listener();
  }
}

export type ActiveBusinessUnit = {
  /** The active unit, or `null` when the user can read no unit. */
  unit: MeBusinessUnit | null;
  /** Every unit the user can switch to. */
  units: MeBusinessUnit[];
  select: (businessUnitId: string) => void;
};

/** The signed-in user's active unit and the units they can switch to. */
export function useActiveBusinessUnit(): ActiveBusinessUnit {
  const me = useMe();
  const userId = me?.user?.id;
  const storedId = useSyncExternalStore(
    subscribe,
    () => (userId ? readPreference(activeBusinessUnitKey(userId)) : null),
    () => null,
  );
  const units = selectableBusinessUnits(me);
  const select = useCallback(
    (businessUnitId: string) => {
      if (userId) {
        storeActiveBusinessUnit(userId, businessUnitId);
      }
    },
    [userId],
  );
  return { unit: resolveActiveBusinessUnit(units, storedId), units, select };
}
