import type { TFunction } from "i18next";

import { stageName } from "@/components/pipeline/labels";
import type { components } from "@/lib/api-types.gen";

type FunnelBar = components["schemas"]["FunnelBar"];

/** The label of an API key in one group of `analytics.*`; the contract's keys are stable (spec §7.2). */
export function analyticsLabel(
  t: TFunction,
  group:
    | "widgets"
    | "columns"
    | "sources"
    | "purposes"
    | "requestKinds"
    | "measures"
    | "tabs"
    | "offerBars"
    | "cancelReasons"
    | "outcomes"
    | "declineReasons",
  key: string,
): string {
  // The keys are built from API values, so the typed key union cannot name them.
  return (t as (name: string) => string)(`analytics.${group}.${key}`);
}

export function barLabel(t: TFunction, widget: string, bar: FunnelBar): string {
  if (widget === "offer_funnel") return analyticsLabel(t, "offerBars", bar.key);
  return stageName(t, { name: bar.label, default_key: bar.key });
}
