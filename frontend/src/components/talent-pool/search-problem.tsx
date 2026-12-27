import type { ReactNode } from "react";

import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/privacy/portal-format";
import { Button } from "@/components/ui/button";
import { hasOrgPermission, useMe } from "@/lib/access";
import { isApiError } from "@/lib/api-client";
import { isTranslationKey } from "@/lib/i18n";
import { type FieldError, type SearchState, submittedText } from "@/lib/talent-pool";

import { LookupResult } from "./lookup-result";
import { useProblemText } from "./problem-text";
import type { Lookup } from "./talent-pool-page";

export type Refusal = { error: unknown; request: { query: string } | SearchState };

type Part = { id: string; error: FieldError; text: string; start: number; end: number };

/** The refused parts of the submitted texts. Offsets are UTF-16, as JavaScript strings are. */
function refusedParts({ error, request }: Refusal, code: string): Part[] {
  if (!isApiError(error)) {
    return [];
  }
  return (error.errors ?? []).flatMap((item, index) => {
    const text = submittedText(request, item.pointer);
    return item.code === code && text !== undefined && item.start != null && item.end != null
      ? [{ id: `run-${index}`, error: item, text, start: item.start, end: item.end }]
      : [];
  });
}

function Marked({ part, children }: { part: Part; children?: ReactNode }) {
  return (
    <li className="flex flex-col gap-2" data-testid={`talent-${part.id}`}>
      <p className="break-words whitespace-pre-wrap" {...USER_CONTENT}>
        {part.text.slice(0, part.start)}
        <mark className="bg-destructive/15 text-foreground decoration-destructive underline underline-offset-4">
          {part.text.slice(part.start, part.end)}
        </mark>
        {part.text.slice(part.end)}
      </p>
      {children}
    </li>
  );
}

/** Why a search did not run: a contact key in it, a blocked phrase, or a failure. */
export function SearchProblem({
  refusal,
  lookups,
  onLookup,
}: {
  refusal: Refusal;
  lookups: Record<string, Lookup>;
  onLookup: (id: string, key: string) => Promise<void>;
}) {
  const { t, i18n } = useTranslation();
  const me = useMe();
  const problemText = useProblemText();
  const keys = refusedParts(refusal, "talent_search.query_holds_identity_key");
  const blocked = refusedParts(refusal, "talent_search.query_blocked");

  if (isApiError(refusal.error) && refusal.error.type.endsWith("ai-not-configured")) {
    return (
      <div
        role="alert"
        className="bg-card shadow-card rounded-xl border p-3 text-sm"
        data-testid="talent-ai-not-configured"
      >
        <p>{t("jobs.architect.errors.notConfigured")}</p>
        {hasOrgPermission(me, "llm_credentials.manage") ? (
          <Link
            to="/settings/ai"
            className="text-primary underline underline-offset-4"
            data-testid="talent-ai-settings"
          >
            {t("jobs.architect.errors.notConfiguredLink")}
          </Link>
        ) : (
          <p className="text-muted-foreground">{t("jobs.architect.errors.notConfiguredAsk")}</p>
        )}
      </div>
    );
  }
  if (keys.length === 0 && blocked.length === 0) {
    return (
      <p role="alert" className="text-destructive text-sm" data-testid="talent-error">
        {problemText(refusal.error)}
      </p>
    );
  }
  const ruleLabel = (rule: string | undefined) => {
    const key = `jobs.workflow.rules.${rule ?? ""}`;
    return rule && isTranslationKey(i18n, key) ? t(key) : t("talentPool.problems.blockedRule");
  };
  return (
    <div role="alert" className="border-destructive bg-card flex flex-col gap-3 rounded-md border p-3 text-sm">
      <p className="font-medium" data-testid={keys.length > 0 ? "talent-key-refused" : "talent-blocked"}>
        {t(keys.length > 0 ? "talentPool.problems.holdsKey" : "talentPool.problems.blocked")}
      </p>
      <ul className="flex flex-col gap-3">
        {keys.map((part) => (
          <Marked key={part.id} part={part}>
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="self-start"
              onClick={() => void onLookup(part.id, part.text.slice(part.start, part.end))}
              data-testid={`talent-${part.id}-lookup`}
            >
              {t("talentPool.lookup.action")}
            </Button>
            {lookups[part.id] ? <LookupResult id={part.id} lookup={lookups[part.id] as Lookup} /> : null}
          </Marked>
        ))}
        {blocked.map((part) => (
          <Marked key={part.id} part={part}>
            <p className="text-muted-foreground">{ruleLabel(part.error.rule_id)}</p>
          </Marked>
        ))}
      </ul>
    </div>
  );
}
