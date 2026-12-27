import { type FormEvent, useCallback, useEffect, useRef, useState } from "react";

import { Link } from "@tanstack/react-router";

import { Search, UserSearch } from "lucide-react";
import { Trans, useTranslation } from "react-i18next";

import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useMe } from "@/lib/access";
import { type MeBusinessUnit, useActiveBusinessUnit } from "@/lib/active-business-unit";
import { isApiError } from "@/lib/api-client";
import {
  decodeFragment,
  encodeFragment,
  isEmptySearch,
  isSearchFragment,
  KEY_MAX_LENGTH,
  lookupTalent,
  naturalSearchTalent,
  QUERY_MAX_LENGTH,
  type SearchState,
  searchTalent,
  type TalentLookup,
  type TalentNote,
  type TalentResult,
} from "@/lib/talent-pool";
import { searchOwner, takePendingFragment, writeFragment } from "@/lib/talent-pool-pending";

import { HowSearchRanks } from "./how-search-ranks";
import { LookupResult } from "./lookup-result";
import { ResultsTable } from "./results-table";
import { SearchChips } from "./search-chips";
import { type Refusal, SearchProblem } from "./search-problem";

type Shown = {
  state: SearchState;
  result: TalentResult;
  unparsed: string[];
  notes: TalentNote[];
  /** The words a country came from; only a plain-words search knows them. */
  countrySource: string | undefined;
};

export type Lookup =
  | { status: "pending" }
  | { status: "done"; result: TalentLookup }
  | { status: "failed"; error: unknown };

/**
 * `/talent-pool` (talent pool search and rediscovery spec §9 S4): a search in plain words, the
 * filter it was read as, and the ranked candidates. The accepted search lives in the URL fragment.
 */
export function TalentPoolPage() {
  const { unit } = useActiveBusinessUnit();
  // One page per unit: switching units never shows the previous unit's candidates.
  return unit ? <UnitTalentPool key={unit.id} unit={unit} /> : null;
}

function UnitTalentPool({ unit }: { unit: MeBusinessUnit }) {
  const { t } = useTranslation();
  const userId = useMe()?.user?.id;
  const { units } = useActiveBusinessUnit();
  const queryInput = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const [shown, setShown] = useState<Shown | null>(null);
  const [pending, setPending] = useState<"translating" | "searching" | null>(null);
  const [refusal, setRefusal] = useState<Refusal | null>(null);
  /** The unit of the fragment's search, when it is not this one. */
  const [otherUnitId, setOtherUnitId] = useState<string | null>(null);
  /** The fragment claims a search that cannot be read, such as a link of an older format. */
  const [unreadable, setUnreadable] = useState(false);
  /** The cursors of the pages before the shown one, for "Previous". */
  const [previous, setPrevious] = useState<(string | undefined)[]>([]);
  const [lookups, setLookups] = useState<Record<string, Lookup>>({});
  /** Only the latest request may change the page. */
  const latest = useRef(0);
  /** An answer that arrives after the user left, or switched unit, changes nothing. */
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  /** The latest lookup of each part: an older answer never replaces a newer one. */
  const lookupTickets = useRef<Record<string, number>>({});
  const isStale = useCallback((ticket: number) => !mounted.current || ticket !== latest.current, []);

  const begin = useCallback((kind: "translating" | "searching") => {
    latest.current += 1;
    setPending(kind);
    setRefusal(null);
    setLookups({});
    setOtherUnitId(null);
    setUnreadable(false);
    return latest.current;
  }, []);

  /** A 403 says this viewer may no longer search, so the earlier rows, with names and emails, go. */
  const refuse = useCallback((refused: Refusal) => {
    if (isApiError(refused.error) && refused.error.status === 403) {
      setShown(null);
      setPrevious([]);
    }
    setRefusal(refused);
  }, []);

  /** Takes the search and whatever it showed off the page. */
  const reset = useCallback(() => {
    latest.current += 1;
    setPending(null);
    setRefusal(null);
    setLookups({});
    setShown(null);
    setPrevious([]);
    setOtherUnitId(null);
    setUnreadable(false);
  }, []);

  const clear = () => {
    reset();
    setQuery("");
    writeFragment("", userId);
  };

  /** The structured search: chip edits, pages, and reloads. It never translates. */
  const search = useCallback(
    async (state: SearchState, pages: (string | undefined)[] = []) => {
      const ticket = begin("searching");
      try {
        let accepted = state;
        let history = pages;
        let result: TalentResult;
        try {
          result = await searchTalent(unit.id, accepted);
        } catch (error) {
          // A cursor opens only for the user and search it was sealed for: start at the first page.
          if (!accepted.cursor || !isApiError(error) || error.status !== 400) {
            throw error;
          }
          accepted = { semanticText: state.semanticText, filter: state.filter };
          history = [];
          result = await searchTalent(unit.id, accepted);
        }
        if (isStale(ticket)) {
          return;
        }
        setShown((current) => ({
          state: accepted,
          result,
          // Hints and the country's words belong to the query, so a chip edit keeps them.
          unparsed: current?.unparsed ?? [],
          notes: current?.notes ?? [],
          countrySource: current?.countrySource,
        }));
        setPrevious(history);
        writeFragment(encodeFragment({ businessUnitId: unit.id, state: accepted }), userId);
      } catch (error) {
        if (!isStale(ticket)) {
          refuse({ error, request: state });
        }
      } finally {
        if (!isStale(ticket)) {
          setPending(null);
        }
      }
    },
    [begin, isStale, refuse, unit.id, userId],
  );

  const translate = async (event: FormEvent) => {
    event.preventDefault();
    const text = query.trim();
    if (!text) {
      return;
    }
    const ticket = begin("translating");
    try {
      const { interpretation, result } = await naturalSearchTalent(unit.id, text);
      if (isStale(ticket)) {
        return;
      }
      const state = { semanticText: interpretation.semantic_text, filter: interpretation.filter };
      setShown({
        state,
        result,
        unparsed: interpretation.unparsed,
        notes: interpretation.notes,
        countrySource: result.findings.find((finding) => finding.source_text)?.source_text,
      });
      setPrevious([]);
      writeFragment(encodeFragment({ businessUnitId: unit.id, state }), userId);
    } catch (error) {
      if (!isStale(ticket)) {
        refuse({ error, request: { query: text } });
      }
    } finally {
      if (!isStale(ticket)) {
        setPending(null);
      }
    }
  };

  // A reload or a shared link: the fragment's search, as the signed-in user.
  const restored = useRef(false);
  useEffect(() => {
    const restore = () => {
      const owner = searchOwner();
      if (window.location.hash && owner && owner !== userId) {
        // Without a user the session is ending: the entry stays for its owner.
        if (!userId) {
          return;
        }
        writeFragment("", userId);
      } else if (window.location.hash && userId) {
        // Owned from now on, also when the search is refused.
        writeFragment(window.location.hash, userId);
      }
      // The kept fragment is taken only without one in the URL: as the session ends, the page can
      // remount before sign-in opens, and must leave it for later.
      // Without a user the session is ending: the kept search waits for the next sign-in.
      const hash = window.location.hash || (userId ? takePendingFragment(userId) : "");
      const kept = decodeFragment(hash);
      if (!kept) {
        if (isSearchFragment(hash)) {
          reset();
          setUnreadable(true);
        } else {
          setUnreadable(false);
        }
        return;
      }
      if (kept.businessUnitId === unit.id) {
        setShown(null);
        void search(kept.state);
        return;
      }
      // Another unit's search sends nothing here. It stays in the URL, so switching runs it.
      reset();
      setOtherUnitId(kept.businessUnitId);
      writeFragment(hash, userId);
    };
    if (!restored.current) {
      restored.current = true;
      restore();
    }
    // Another link opened in this tab changes only the fragment.
    window.addEventListener("hashchange", restore);
    return () => window.removeEventListener("hashchange", restore);
  }, [reset, search, unit.id, userId]);

  /** Looks a contact key up. Neither the key nor the answer goes into the URL. */
  const lookup = async (id: string, key: string) => {
    const ticket = latest.current;
    const own = (lookupTickets.current[id] ?? 0) + 1;
    lookupTickets.current[id] = own;
    const set = (value: Lookup) => {
      if (!isStale(ticket) && lookupTickets.current[id] === own) {
        setLookups((current) => ({ ...current, [id]: value }));
      }
    };
    set({ status: "pending" });
    try {
      set({ status: "done", result: await lookupTalent(unit.id, key) });
    } catch (error) {
      set({ status: "failed", error });
    }
  };

  const edit = (state: SearchState) => {
    if (isEmptySearch(state)) {
      // The last chip takes the chip list with it: go on from the search field.
      clear();
      queryInput.current?.focus();
    } else {
      void search(state);
    }
  };

  const otherUnit = units.find((other) => other.id === otherUnitId);

  return (
    <div data-testid="page-talent-pool" className="flex flex-col gap-4">
      <PageHeader title={t("nav.talentPool")} description={t("talentPool.description")} actions={<HowSearchRanks />} />
      <search>
        <form onSubmit={(event) => void translate(event)} className="flex flex-wrap gap-2">
          <Input
            ref={queryInput}
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            maxLength={QUERY_MAX_LENGTH}
            aria-label={t("talentPool.queryLabel")}
            aria-describedby="talent-query-hint"
            placeholder={t("talentPool.queryPlaceholder")}
            className="min-w-0 flex-1 basis-64"
            data-testid="talent-query"
          />
          <Button type="submit" disabled={!query.trim() || pending !== null} data-testid="talent-submit">
            <Search size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("talentPool.submit")}
          </Button>
          <Button
            type="button"
            variant="outline"
            disabled={!query.trim() || query.trim().length > KEY_MAX_LENGTH}
            onClick={() => void lookup("query", query.trim())}
            data-testid="talent-lookup"
          >
            <UserSearch size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("talentPool.lookup.action")}
          </Button>
        </form>
        <p id="talent-query-hint" className="mt-2 text-muted-foreground text-sm" data-testid="talent-query-hint">
          <Trans
            i18nKey="talentPool.queryHint"
            components={{ candidates: <Link to="/candidates" className="underline underline-offset-4" /> }}
          />
        </p>
      </search>
      {lookups.query ? <LookupResult id="query" lookup={lookups.query} /> : null}
      {pending ? (
        <p role="status" className="text-muted-foreground text-sm" data-testid={`talent-${pending}`}>
          {t(`talentPool.${pending}`)}
        </p>
      ) : null}
      {refusal ? <SearchProblem refusal={refusal} lookups={lookups} onLookup={lookup} /> : null}
      {otherUnitId ? (
        <p role="status" className="text-sm" data-testid="talent-other-unit">
          {otherUnit ? t("talentPool.otherUnit.named", { name: otherUnit.name }) : t("talentPool.otherUnit.unnamed")}
        </p>
      ) : null}
      {unreadable ? (
        <p role="status" className="text-sm" data-testid="talent-unreadable-link">
          {t("talentPool.unreadableLink")}
        </p>
      ) : null}
      {shown ? (
        <>
          <SearchChips
            unit={unit}
            state={shown.state}
            findings={shown.result.findings}
            unparsed={shown.unparsed}
            notes={shown.notes}
            countrySource={shown.countrySource}
            disabled={pending !== null}
            onChange={edit}
            onClear={clear}
          />
          <ResultsTable
            result={shown.result}
            disabled={pending !== null}
            onFirst={
              shown.state.cursor && previous.length === 0
                ? () => void search({ semanticText: shown.state.semanticText, filter: shown.state.filter })
                : undefined
            }
            onPrevious={
              previous.length > 0
                ? () => {
                    const cursor = previous.at(-1);
                    const { semanticText, filter } = shown.state;
                    void search({ semanticText, filter, ...(cursor ? { cursor } : {}) }, previous.slice(0, -1));
                  }
                : undefined
            }
            onNext={
              shown.result.next_cursor
                ? () => {
                    const cursor = shown.result.next_cursor;
                    if (cursor) {
                      void search({ ...shown.state, cursor }, [...previous, shown.state.cursor]);
                    }
                  }
                : undefined
            }
          />
        </>
      ) : !pending && !refusal && !otherUnitId && !unreadable ? (
        <EmptyState
          icon={UserSearch}
          title={t("talentPool.start.title")}
          description={t("talentPool.start.description")}
        />
      ) : null}
    </div>
  );
}
