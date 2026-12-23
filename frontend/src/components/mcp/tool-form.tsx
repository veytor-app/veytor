import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { useMe } from "@/lib/access";
import type { ToolField, ToolVariant } from "@/lib/mcp";

import { USER_CONTENT } from "./user-content";

/** Radix refuses an empty item value, so "not set" has a value of its own. */
const UNSET = "__unset__";

export function ToolForm({
  variant,
  values,
  onChange,
}: {
  variant: ToolVariant;
  values: Readonly<Record<string, string>>;
  onChange: (name: string, value: string) => void;
}) {
  return (
    <div className="grid gap-4 md:grid-cols-2" data-testid="mcp-tool-form">
      {variant.fields.map((field) => (
        <Field key={field.name} field={field} value={values[field.name] ?? ""} onChange={onChange} />
      ))}
    </div>
  );
}

function Field({
  field,
  value,
  onChange,
}: {
  field: ToolField;
  value: string;
  onChange: (name: string, value: string) => void;
}) {
  const { t } = useTranslation();
  const me = useMe();
  const testId = `mcp-arg-${field.name}`;
  // Argument names and descriptions are the tool's own, from `tools/list`.
  const label = field.required ? t("settings.mcp.playground.required", { name: field.name }) : field.name;
  const hint = [field.kind === "strings" ? t("settings.mcp.playground.onePerLine") : null, field.description]
    .filter(Boolean)
    .join(" ");

  const options: { value: string; label: string }[] | null =
    field.name === "business_unit_id"
      ? (me?.business_units ?? [])
          .filter((unit) => !unit.archived)
          .map((unit) => ({ value: unit.id, label: unit.name }))
      : field.kind === "boolean"
        ? ["true", "false"].map((option) => ({ value: option, label: option }))
        : field.kind === "enum"
          ? (field.options ?? []).map((option) => ({ value: option, label: option }))
          : null;

  return (
    <div className={field.kind === "json" || field.kind === "strings" ? "md:col-span-2" : "min-w-0"}>
      <FieldShell testId={testId} label={label} hint={hint || undefined}>
        {(control) => {
          if (options) {
            return (
              <Select value={value || UNSET} onValueChange={(next) => onChange(field.name, next === UNSET ? "" : next)}>
                <SelectTrigger {...control} className="w-full" data-testid={testId}>
                  <SelectValue />
                </SelectTrigger>
                <SelectContent position="popper">
                  <SelectItem value={UNSET}>{t("settings.mcp.playground.unset")}</SelectItem>
                  {options.map((option) => (
                    <SelectItem key={option.value} value={option.value} data-testid={`${testId}-${option.value}`}>
                      <span {...USER_CONTENT}>{option.label}</span>
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            );
          }
          if (field.kind === "json" || field.kind === "strings") {
            return (
              <Textarea
                {...control}
                data-testid={testId}
                className="font-mono"
                spellCheck={false}
                value={value}
                onChange={(event) => onChange(field.name, event.target.value)}
              />
            );
          }
          return (
            <Input
              {...control}
              data-testid={testId}
              inputMode={field.kind === "number" ? "numeric" : "text"}
              autoComplete="off"
              value={value}
              onChange={(event) => onChange(field.name, event.target.value)}
            />
          );
        }}
      </FieldShell>
    </div>
  );
}
