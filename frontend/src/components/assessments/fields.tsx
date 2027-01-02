import type { ReactNode } from "react";

import { useTranslation } from "react-i18next";

import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";

import type { Manage } from "./contract";

export function Choice({
  id,
  label,
  placeholder,
  options,
  value,
  onChange,
}: {
  id: string;
  label: string;
  placeholder: string;
  options: readonly { id: string; label: ReactNode }[];
  value: string;
  onChange: (id: string) => void;
}) {
  return (
    <div className="grid gap-2">
      <Label htmlFor={id}>{label}</Label>
      <Select value={value} onValueChange={onChange} required>
        <SelectTrigger id={id} data-testid={id} className="w-full">
          <SelectValue placeholder={placeholder} />
        </SelectTrigger>
        <SelectContent>
          {options.map((option) => (
            <SelectItem key={option.id} value={option.id} data-testid={`${id}-${option.id}`}>
              {option.label}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </div>
  );
}

export function ProgressionFields<T extends { passing_score?: number | null; advance_to_stage_id?: string | null }>({
  stages,
  currentStageId,
  template,
  input,
  update,
}: {
  stages: Manage["stages"];
  currentStageId: string;
  template: Manage["templates"][number] | undefined;
  input: T;
  update: (value: T) => void;
}) {
  const { t } = useTranslation();
  const current = stages.findIndex((stage) => stage.id === currentStageId);
  const targets =
    current < 0 ? [] : stages.slice(current + 1).filter((stage) => stage.category === "active" && !stage.archived_at);
  if (!template?.scored || template.kind === "disc" || !targets.length) return null;
  return (
    <>
      <div className="grid gap-2">
        <Label htmlFor="assessment-passing">{t("assessments.staff.passing")}</Label>
        <Input
          type="number"
          id="assessment-passing"
          data-testid="assessment-passing"
          min={0}
          max={100}
          value={input.passing_score ?? ""}
          onChange={(event) =>
            update({
              ...input,
              passing_score: event.target.value ? Number(event.target.value) : undefined,
              advance_to_stage_id: event.target.value ? input.advance_to_stage_id : undefined,
            })
          }
        />
      </div>
      {input.passing_score != null && (
        <Choice
          id="assessment-target"
          label={t("assessments.staff.target")}
          placeholder={t("assessments.staff.chooseStage")}
          options={targets}
          value={input.advance_to_stage_id ?? ""}
          onChange={(advance_to_stage_id) => update({ ...input, advance_to_stage_id })}
        />
      )}
    </>
  );
}

export function ExpiryField({
  days,
  change,
}: {
  days: number | null | undefined;
  change: (value: number | undefined) => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="grid gap-2">
      <Label htmlFor="assessment-expiry">{t("assessments.staff.expiry")}</Label>
      <Input
        type="number"
        id="assessment-expiry"
        data-testid="assessment-expiry"
        min={1}
        max={30}
        value={days ?? ""}
        onChange={(event) => change(event.target.value ? Number(event.target.value) : undefined)}
      />
    </div>
  );
}
