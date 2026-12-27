import { Check } from "lucide-react";
import { useTranslation } from "react-i18next";

export const IMPORT_STEPS = ["upload", "columns", "values", "preview", "import"] as const;
export type ImportStep = (typeof IMPORT_STEPS)[number];

/** Where the batch is. It follows the batch's status; the steps before it are done. */
export function ImportStepper({ current }: { current: ImportStep }) {
  const { t } = useTranslation();
  const at = IMPORT_STEPS.indexOf(current);
  return (
    <ol aria-label={t("imports.stepper.label")} className="mb-6 flex flex-wrap gap-2" data-testid="import-stepper">
      {IMPORT_STEPS.map((step, index) => (
        <li
          key={step}
          aria-current={index === at ? "step" : undefined}
          data-testid={`import-step-${step}`}
          data-state={index === at ? "current" : index < at ? "done" : "next"}
          className={
            index === at
              ? "bg-primary text-primary-foreground flex items-center gap-2 rounded-full border px-3 py-1 text-sm font-semibold"
              : "bg-card text-muted-foreground flex items-center gap-2 rounded-full border px-3 py-1 text-sm"
          }
        >
          {index < at ? (
            <Check size={16} strokeWidth={1.75} aria-hidden="true" />
          ) : (
            <span aria-hidden="true" className="tabular-nums">
              {index + 1}
            </span>
          )}
          {t(`imports.stepper.${step}`)}
        </li>
      ))}
    </ol>
  );
}
