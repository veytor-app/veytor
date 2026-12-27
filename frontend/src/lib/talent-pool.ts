/**
 * Talent pool search (talent pool search and rediscovery spec §7.2 to §7.3, §9 S4): the three
 * calls, the search state kept in the URL fragment, and the filter's removable parts.
 */
import { type ApiClient, apiClient } from "./api-client";
import type { components } from "./api-types.gen";

type Schema = components["schemas"];

export type TalentFilter = Schema["StructuredSearchFilter"];
export type TalentResult = Schema["TalentSearchResult"];
export type TalentItem = Schema["TalentSearchItem"];
export type TalentContact = Schema["CandidateContact"];
export type TalentFinding = Schema["TalentSearchFinding"];
export type TalentNote = Schema["TalentSearchNote"];
export type TalentLookup = Schema["TalentKeyLookupResult"];
export type FieldError = Schema["FieldError"];

/** The ranking constants of spec §6.5, shown by "How search ranks". */
export const RRF_K = 60;
export const BRANCH_DEPTH = 200;
export const MAX_RESULTS = 200;
export const PAGE_SIZE = 25;
export const QUERY_MAX_LENGTH = 500;
export const KEY_MAX_LENGTH = 320;

/** What the URL fragment holds: only a search the server accepted. */
export type SearchState = {
  semanticText: string;
  filter: TalentFilter;
  /** The sealed cursor of the shown page; absent on the first page. */
  cursor?: string;
};

const FRAGMENT_PREFIX = "#s=";

/** A search of the fragment, with the business unit it was accepted in: it runs there only. */
export type KeptSearch = { businessUnitId: string; state: SearchState };

export function encodeFragment({ businessUnitId, state }: KeptSearch): string {
  return `${FRAGMENT_PREFIX}${encodeURIComponent(JSON.stringify({ businessUnitId, ...state }))}`;
}

/** The search of a fragment, or `null` when it holds none. The server validates the filter itself. */
export function decodeFragment(hash: string): KeptSearch | null {
  if (!hash.startsWith(FRAGMENT_PREFIX)) {
    return null;
  }
  try {
    const value: unknown = JSON.parse(decodeURIComponent(hash.slice(FRAGMENT_PREFIX.length)));
    if (
      !isRecord(value) ||
      typeof value.businessUnitId !== "string" ||
      typeof value.semanticText !== "string" ||
      !isFilter(value.filter)
    ) {
      return null;
    }
    return {
      businessUnitId: value.businessUnitId,
      state: {
        semanticText: value.semanticText,
        filter: value.filter,
        ...(typeof value.cursor === "string" ? { cursor: value.cursor } : {}),
      },
    };
  } catch {
    return null;
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** The shape the chips read, so a hand-edited link never breaks the page. */
function isFilter(value: unknown): value is TalentFilter {
  if (!isRecord(value)) {
    return false;
  }
  const { skills, experience, location, compensation, contract_types: types } = value;
  return (
    (skills === undefined ||
      (Array.isArray(skills) && skills.every((s) => isRecord(s) && typeof s.name === "string"))) &&
    (experience == null || isRecord(experience)) &&
    (location == null || (isRecord(location) && typeof location.country_code === "string")) &&
    (compensation == null ||
      (isRecord(compensation) &&
        typeof compensation.currency === "string" &&
        typeof compensation.period === "string")) &&
    (types === undefined || (Array.isArray(types) && types.every((type) => typeof type === "string")))
  );
}

/** One removable part of the filter, and the request pointer its findings carry. */
export type ChipRef =
  | { kind: "skill"; index: number }
  | { kind: "experience" }
  | { kind: "location" }
  | { kind: "compensation" }
  | { kind: "contract_type"; id: string };

export function chipRefs(filter: TalentFilter): ChipRef[] {
  const experience = filter.experience;
  return [
    ...(filter.skills ?? []).map((_, index): ChipRef => ({ kind: "skill", index })),
    ...(experience?.min_years != null || experience?.max_years != null ? [{ kind: "experience" } as const] : []),
    ...(filter.location ? [{ kind: "location" } as const] : []),
    ...(filter.compensation ? [{ kind: "compensation" } as const] : []),
    ...(filter.contract_types ?? []).map((id): ChipRef => ({ kind: "contract_type", id })),
  ];
}

export function chipKey(chip: ChipRef): string {
  if (chip.kind === "skill") {
    return `skill-${chip.index}`;
  }
  return chip.kind === "contract_type" ? `contract_type-${chip.id}` : chip.kind;
}

/** Whether a finding's pointer concerns this chip. */
export function chipHasPointer(chip: ChipRef, pointer: string): boolean {
  switch (chip.kind) {
    case "skill":
      return pointer === `/filter/skills/${chip.index}/name`;
    case "contract_type":
      return pointer.startsWith("/filter/contract_types");
    default:
      return pointer.startsWith(`/filter/${chip.kind}`);
  }
}

export function withoutChip(filter: TalentFilter, chip: ChipRef): TalentFilter {
  const next = { ...filter };
  switch (chip.kind) {
    case "skill":
      next.skills = (filter.skills ?? []).filter((_, index) => index !== chip.index);
      break;
    case "contract_type":
      next.contract_types = (filter.contract_types ?? []).filter((id) => id !== chip.id);
      break;
    default:
      delete next[chip.kind];
  }
  return next;
}

export function isEmptySearch(state: Pick<SearchState, "semanticText" | "filter">): boolean {
  return state.semanticText.trim() === "" && chipRefs(state.filter).length === 0;
}

export function searchTalent(businessUnitId: string, state: SearchState, client: ApiClient = apiClient) {
  return client.POST("/v1/business-units/{business_unit_id}/talent-pool/search", {
    params: { path: { business_unit_id: businessUnitId } },
    body: {
      semantic_text: state.semanticText,
      filter: state.filter,
      limit: PAGE_SIZE,
      ...(state.cursor ? { cursor: state.cursor } : {}),
    },
  });
}

export function naturalSearchTalent(businessUnitId: string, query: string, client: ApiClient = apiClient) {
  return client.POST("/v1/business-units/{business_unit_id}/talent-pool/natural-search", {
    params: { path: { business_unit_id: businessUnitId } },
    body: { query, limit: PAGE_SIZE },
  });
}

export function lookupTalent(businessUnitId: string, key: string, client: ApiClient = apiClient) {
  return client.POST("/v1/business-units/{business_unit_id}/talent-pool/lookup", {
    params: { path: { business_unit_id: businessUnitId } },
    body: { key },
  });
}

/** A finding to show, with the words it names. */
export type FindingGroup = { finding: TalentFinding; words: string[] };

/**
 * The server reports one finding per word for sex or age, and repeats a word it finds in both the
 * query and the text matched by meaning. They share one note, which names each word once.
 */
export function groupFindings(findings: TalentFinding[]): FindingGroup[] {
  const groups: FindingGroup[] = [];
  let protectedTerms: FindingGroup | undefined;
  for (const finding of findings) {
    if (finding.rule_id !== "talent_search.protected_term") {
      groups.push({ finding, words: [] });
      continue;
    }
    if (!protectedTerms) {
      protectedTerms = { finding, words: [] };
      groups.push(protectedTerms);
    }
    const word = finding.excerpt;
    if (word && !protectedTerms.words.some((other) => other.toLowerCase() === word.toLowerCase())) {
      protectedTerms.words.push(word);
    }
  }
  return groups;
}

/**
 * Whether the search does not use this skill chip (spec §7.2): no letter is left of its name
 * outside its own words for sex or age, so a number alone, as in "female 30", does not count. The server marks them in UTF-16 units, as strings
 * here count. A finding of another chip, left from the answer before an edit, marks nothing.
 */
export function isUnusedSkill(name: string, findings: TalentFinding[]): boolean {
  const marked = findings.filter(
    ({ rule_id, start, end, excerpt }) =>
      rule_id === "talent_search.protected_term" && start != null && end != null && name.slice(start, end) === excerpt,
  );
  if (marked.length === 0) {
    return false;
  }
  let rest = "";
  for (let at = 0; at < name.length; at += 1) {
    const inside = marked.some(({ start, end }) => at >= (start ?? 0) && at < (end ?? 0));
    rest += inside ? " " : name[at];
  }
  return !/\p{L}/u.test(rest);
}

/** The submitted text a refused request's pointer names. */
export function submittedText(request: { query: string } | SearchState, pointer: string): string | undefined {
  if ("query" in request) {
    return pointer === "/query" ? request.query : undefined;
  }
  if (pointer === "/semantic_text") {
    return request.semanticText;
  }
  const skill = /^\/filter\/skills\/(\d+)\/name$/.exec(pointer);
  return skill ? request.filter.skills?.[Number(skill[1])]?.name : undefined;
}

export type ContactLine =
  | { kind: "value"; value: string }
  /** The candidate has none of the three keys. */
  | { kind: "none" }
  /** A key the viewer may not see: nothing is said about it. */
  | { kind: "hidden" };

/** The line under a candidate's name (spec §9 S4 item 5): email, else phone, else LinkedIn. */
export function contactLine(candidate: TalentContact): ContactLine {
  const keys = ["email", "phone", "linkedin_url"] as const;
  for (const key of keys) {
    const value = candidate[key];
    if (value && !candidate.masked_fields.includes(key)) {
      return { kind: "value", value };
    }
  }
  return keys.some((key) => candidate.masked_fields.includes(key)) ? { kind: "hidden" } : { kind: "none" };
}
