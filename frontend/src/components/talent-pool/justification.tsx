import { useTranslation } from "react-i18next";

import { MONO_CLASSES, USER_CONTENT } from "@/components/privacy/portal-format";
import type { TalentItem } from "@/lib/talent-pool";

/** Why the server ranked a candidate: both ranks, the preferences and the matched skills (spec §6.5). */
export function Justification({
  justification,
  testId,
}: {
  justification: TalentItem["justification"];
  testId: string;
}) {
  const { t } = useTranslation();
  const { semantic, text, matched_skills: skills, preferences } = justification;
  const rows = [
    {
      id: "semantic",
      value: semantic
        ? t("talentPool.why.semanticValue", { rank: semantic.rank, similarity: semantic.similarity })
        : t("talentPool.why.notRanked"),
    },
    { id: "text", value: text ? t("talentPool.why.rankValue", { rank: text.rank }) : t("talentPool.why.notRanked") },
    { id: "pay", value: preferences ? t(`talentPool.why.preference.${preferences.pay}`) : t("candidates.masked") },
    {
      id: "contractType",
      value: preferences ? t(`talentPool.why.preference.${preferences.contract_type}`) : t("candidates.masked"),
    },
  ] as const;
  return (
    <dl className="grid gap-2">
      {rows.map((row) => (
        <div key={row.id} className="flex justify-between gap-3" data-testid={`${testId}-${row.id}`}>
          <dt className="text-muted-foreground">{t(`talentPool.why.${row.id}`)}</dt>
          <dd className="text-right">{row.value}</dd>
        </div>
      ))}
      <div className="flex flex-col gap-1" data-testid={`${testId}-skills`}>
        <dt className="text-muted-foreground">{t("talentPool.columns.skills")}</dt>
        <dd>
          {skills === null ? (
            t("candidates.masked")
          ) : skills.length === 0 ? (
            "—"
          ) : (
            <ul {...USER_CONTENT}>
              {skills.map((skill) => (
                <li key={`${skill.chip}:${skill.skill}`} className="flex justify-between gap-3">
                  <span>{skill.skill}</span>
                  <span className={MONO_CLASSES}>{skill.last_used}</span>
                </li>
              ))}
            </ul>
          )}
        </dd>
      </div>
    </dl>
  );
}
