import { type FormEvent, useEffect, useRef, useState } from "react";

import { useQuery } from "@tanstack/react-query";

import { TriangleAlert, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { useCountryName } from "@/components/business-units/use-country-name";
import { useJobLabels } from "@/components/jobs/job-labels";
import { USER_CONTENT } from "@/components/privacy/portal-format";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import type { MeBusinessUnit } from "@/lib/active-business-unit";
import { isTranslationKey } from "@/lib/i18n";
import { jobProfileQueryOptions } from "@/lib/jobs/api";
import {
  type ChipRef,
  chipHasPointer,
  chipKey,
  chipRefs,
  type FindingGroup,
  groupFindings,
  isUnusedSkill,
  QUERY_MAX_LENGTH,
  type SearchState,
  type TalentFinding,
  type TalentNote,
  withoutChip,
} from "@/lib/talent-pool";

type Props = {
  unit: MeBusinessUnit;
  state: SearchState;
  findings: TalentFinding[];
  unparsed: string[];
  notes: TalentNote[];
  countrySource: string | undefined;
  disabled: boolean;
  onChange: (state: SearchState) => void;
  onClear: () => void;
};

/** What the search was read as: the words matched by meaning, and one removable chip per filter. */
export function SearchChips({
  unit,
  state,
  findings,
  unparsed,
  notes,
  countrySource,
  disabled,
  onChange,
  onClear,
}: Props) {
  const { t, i18n } = useTranslation();
  const [text, setText] = useState(state.semanticText);
  const [textFor, setTextFor] = useState(state.semanticText);
  if (textFor !== state.semanticText) {
    setTextFor(state.semanticText);
    setText(state.semanticText);
  }
  const section = useRef<HTMLElement>(null);
  /** Where focus returns once an edit is answered: a chip's position, or the search text. */
  const refocus = useRef<number | "text" | null>(null);
  // A disabled or removed button drops focus to the page body.
  useEffect(() => {
    const target = refocus.current;
    if (disabled || target === null) {
      return;
    }
    refocus.current = null;
    const active = document.activeElement;
    // Only lost focus is put back: never take it from where the user moved it meanwhile.
    if (active && active !== document.body && !active.matches(":disabled")) {
      return;
    }
    const buttons = section.current?.querySelectorAll<HTMLButtonElement>("li button");
    const button = typeof target === "number" ? buttons?.[Math.min(target, buttons.length - 1)] : undefined;
    (button ?? section.current?.querySelector<HTMLInputElement>("#talent-semantic"))?.focus();
  }, [disabled]);
  const label = useChipLabel(unit, state);
  const chips = chipRefs(state.filter);
  const { semanticText, filter } = state;

  const findingText = (finding: TalentFinding) => {
    const key = `jobs.workflow.rules.${finding.rule_id}`;
    const message = isTranslationKey(i18n, key) ? t(key) : t(`jobs.workflow.categories.${finding.category}`);
    const source = finding.source_text ?? (finding.rule_id.endsWith("country_without_place") ? countrySource : "");
    return source ? `${message} ${t("talentPool.findingSource", { source })}` : message;
  };
  const findingsOf = (chip: ChipRef) =>
    groupFindings(findings.filter((finding) => chipHasPointer(chip, finding.pointer)));
  const others = groupFindings(
    findings.filter((finding) => !chips.some((chip) => chipHasPointer(chip, finding.pointer))),
  );
  const note = ({ finding, words }: FindingGroup, unused = false) => (
    <FindingNote
      key={`${finding.pointer}:${finding.rule_id}:${finding.start}`}
      text={
        unused && finding.rule_id === "talent_search.protected_term"
          ? t("talentPool.chipNotUsed")
          : findingText(finding)
      }
      rule={finding.rule_id}
      words={words}
    />
  );

  const submit = (event: FormEvent) => {
    event.preventDefault();
    refocus.current = "text";
    onChange({ semanticText: text.trim(), filter });
  };

  return (
    <section
      ref={section}
      aria-label={t("talentPool.readAs")}
      className="bg-card flex flex-col gap-3 shadow-card rounded-xl border p-3"
      data-testid="talent-interpretation"
    >
      <form onSubmit={submit} className="flex flex-wrap items-center gap-2">
        <label htmlFor="talent-semantic" className="text-muted-foreground text-xs font-medium">
          {t("talentPool.semanticLabel")}
        </label>
        <Input
          id="talent-semantic"
          value={text}
          onChange={(event) => setText(event.target.value)}
          maxLength={QUERY_MAX_LENGTH}
          className="min-w-0 flex-1 basis-56"
          data-testid="talent-semantic"
        />
        <Button
          type="submit"
          variant="outline"
          size="sm"
          disabled={disabled || text.trim() === semanticText}
          data-testid="talent-semantic-update"
        >
          {t("talentPool.update")}
        </Button>
        <Button type="button" variant="ghost" size="sm" onClick={onClear} data-testid="talent-clear">
          {t("talentPool.clear")}
        </Button>
      </form>
      {chips.length > 0 ? (
        <ul className="flex flex-wrap items-start gap-2">
          {chips.map((chip, position) => {
            const key = chipKey(chip);
            const name = label(chip);
            const unused =
              chip.kind === "skill" &&
              isUnusedSkill(
                name,
                findings.filter((f) => chipHasPointer(chip, f.pointer)),
              );
            return (
              <li key={key} className="flex max-w-full flex-col gap-1" data-testid={`talent-chip-${key}`}>
                <span className="bg-muted inline-flex max-w-full items-center gap-1 self-start rounded-md border py-0.5 pr-0.5 pl-2 text-sm">
                  <span className="truncate" title={name} {...(chip.kind === "skill" ? USER_CONTENT : {})}>
                    {name}
                  </span>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon"
                    className="size-6"
                    disabled={disabled}
                    aria-label={t("talentPool.removeChip", { name })}
                    onClick={() => {
                      refocus.current = position;
                      onChange({ semanticText, filter: withoutChip(filter, chip) });
                    }}
                    data-testid={`talent-chip-${key}-remove`}
                  >
                    <X size={16} strokeWidth={1.75} aria-hidden="true" />
                  </Button>
                </span>
                {findingsOf(chip).map((group) => note(group, unused))}
              </li>
            );
          })}
        </ul>
      ) : null}
      {others.map((group) => note(group))}
      {unparsed.length > 0 ? (
        <p className="text-muted-foreground text-xs" data-testid="talent-unparsed">
          {t("talentPool.unparsed")} <span {...USER_CONTENT}>{unparsed.join(" · ")}</span>
        </p>
      ) : null}
      {notes.map((note) => (
        <p key={`${note.code}:${note.pointer}`} className="text-muted-foreground text-xs" data-testid="talent-note">
          {t(`talentPool.notes.${note.code}`)}
        </p>
      ))}
    </section>
  );
}

function FindingNote({ text, rule, words }: { text: string; rule: string; words: string[] }) {
  const { t } = useTranslation();
  return (
    <p className="text-muted-foreground flex max-w-80 items-start gap-1 text-xs" data-testid={`talent-finding-${rule}`}>
      <TriangleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="text-warning shrink-0" />
      <span>
        {text}
        {words.length > 0 ? (
          <>
            {" "}
            {t("talentPool.findingWords")} <span {...USER_CONTENT}>{words.join(" · ")}</span>
          </>
        ) : null}
      </span>
    </p>
  );
}

function useChipLabel(unit: MeBusinessUnit, { filter }: SearchState): (chip: ChipRef) => string {
  const { t, i18n } = useTranslation();
  const labels = useJobLabels();
  const countryName = useCountryName();
  const country = filter.location?.country_code ?? unit.country_code;
  const profile = useQuery({
    ...jobProfileQueryOptions(country),
    enabled: (filter.contract_types?.length ?? 0) > 0,
  });

  return (chip) => {
    switch (chip.kind) {
      case "skill":
        return filter.skills?.[chip.index]?.name ?? "";
      case "experience": {
        const { min_years: min, max_years: max } = filter.experience ?? {};
        if (min != null && max != null) {
          return t("talentPool.chips.experienceRange", { min, max });
        }
        return min != null
          ? t("talentPool.chips.experienceMin", { count: min })
          : t("talentPool.chips.experienceMax", { count: max ?? 0 });
      }
      case "location": {
        const location = filter.location;
        if (!location) {
          return "";
        }
        const place = [location.postal_code, countryName(location.country_code) ?? location.country_code]
          .filter(Boolean)
          .join(", ");
        return location.radius != null
          ? t("talentPool.chips.within", { radius: location.radius, unit: unit.distance_unit, place })
          : place;
      }
      case "compensation": {
        const pay = filter.compensation;
        const amount = pay
          ? labels.salary({
              currency: pay.currency,
              period: pay.period,
              min_cents: pay.max_cents,
              max_cents: pay.max_cents,
            })
          : null;
        return t("talentPool.chips.payUpTo", { pay: amount ?? pay?.currency ?? "", lng: i18n.language });
      }
      case "contract_type":
        return labels.contractType(
          profile.data?.pack ?? "",
          chip.id,
          profile.data?.contract_types.find((type) => type.id === chip.id)?.label,
        );
    }
  };
}
