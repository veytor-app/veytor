import { useTranslation } from "react-i18next";

import { Badge } from "@/components/ui/badge";
import { isTranslationKey } from "@/lib/i18n";

import type { Detail, Submission } from "./contract";
import { DiscRadarChart } from "./disc-radar-chart";

function DiscResult({ item }: { item: Submission }) {
  const { t } = useTranslation();
  if (item.disc_incomplete) return <p>{t("assessments.staff.discIncomplete")}</p>;
  if (!item.disc) {
    if (item.status === "submitted" || item.status === "timed_out") {
      return <p>{t("assessments.staff.discUnavailable")}</p>;
    }
    return null;
  }
  const profiles = [{ label: t("assessments.staff.candidateProfile"), vector: item.disc }];
  if (item.ideal_disc) profiles.push({ label: t("assessments.staff.idealProfile"), vector: item.ideal_disc });
  return (
    <div className="grid min-w-0 gap-2 sm:[&_figure]:grid-cols-1 [&_td]:px-1 [&_th]:px-1">
      <DiscRadarChart profiles={profiles} />
      {item.ideal_disc && item.disc_distance !== null && (
        <p data-testid="disc-distance">
          {t("assessments.staff.distance", { value: (item.disc_distance / 100).toFixed(2) })}
        </p>
      )}
      <p className="text-muted-foreground">{t("assessments.staff.selfReport")}</p>
    </div>
  );
}

export function AssessmentResults({ item }: { item: Submission }) {
  const { t, i18n } = useTranslation();
  if (item.results_erased) return <p>{t("assessments.staff.erased")}</p>;
  if (item.results_voided) return <p>{t("assessments.staff.voided")}</p>;
  const { score, passed, progression } = item;
  return (
    <div className="grid min-w-0 gap-1 tabular-nums" data-testid={`result-${item.id}`}>
      {item.template.kind === "disc" && <DiscResult item={item} />}
      {score && (
        <p>
          {t("assessments.staff.score", {
            earned: score.earned_points,
            total: score.total_points,
            percent: new Intl.NumberFormat(i18n.language, { style: "percent", maximumFractionDigits: 2 }).format(
              score.percent_hundredths / 10000,
            ),
          })}
        </p>
      )}
      {passed !== null && <p>{t(passed ? "assessments.staff.passed" : "assessments.staff.notPassed")}</p>}
      {item.knockout_flagged && <p className="text-ember-foreground">{t("assessments.staff.knockout")}</p>}
      {progression && <p>{t(`assessments.staff.progression.${progression.outcome}`)}</p>}
    </div>
  );
}

export function AssessmentQuestions({ detail }: { detail: Detail }) {
  const { t, i18n } = useTranslation();
  if (detail.results_erased || detail.results_voided) return null;
  return (
    <ol className="grid gap-4" data-testid={`answers-${detail.id}`}>
      {detail.questions.map((question, index) => {
        const { answer } = question;
        if ("statements" in question) {
          return (
            <li key={question.id} className="grid gap-1">
              <h4 className="font-semibold">{t("assessments.staff.block", { number: index + 1 })}</h4>
              {answer && "most" in answer ? (
                (["most", "least"] as const).map((choice) => {
                  const statement = question.statements.find((s) => s.id === answer[choice]);
                  const key = `assessments.disc.v1.${statement?.id}`;
                  return (
                    <p key={choice}>
                      {t(`assessments.staff.${choice}`)}
                      {" · "}
                      {statement && isTranslationKey(i18n, key) ? t(key) : t("assessments.staff.unanswered")}
                      {statement && ` (${statement.dimension})`}
                    </p>
                  );
                })
              ) : (
                <p>{t("assessments.staff.unanswered")}</p>
              )}
            </li>
          );
        }
        const selected = !answer
          ? []
          : "option_id" in answer
            ? [answer.option_id]
            : "option_ids" in answer
              ? answer.option_ids
              : [];
        return (
          <li key={question.id} className="grid gap-2 wrap-anywhere">
            <h4 className="font-semibold">{question.prompt}</h4>
            {!answer && <p>{t("assessments.staff.unanswered")}</p>}
            {answer && "text" in answer && <p className="whitespace-pre-wrap">{answer.text}</p>}
            {question.options.map((option) => (
              <div key={option.id} className="flex flex-wrap items-center gap-2">
                <span>{option.label}</span>
                {selected.includes(option.id) && <Badge>{t("assessments.staff.selected")}</Badge>}
                {option.correct && <Badge variant="secondary">{t("assessments.staff.correct")}</Badge>}
                {question.knockout?.disqualifying_option_ids.includes(option.id) && (
                  <Badge variant="ember">{t("assessments.staff.disqualifying")}</Badge>
                )}
              </div>
            ))}
            {question.points > 0 && (
              <p>
                {t("assessments.staff.points", {
                  earned: question.earned ? question.points : 0,
                  total: question.points,
                })}
              </p>
            )}
          </li>
        );
      })}
    </ol>
  );
}
