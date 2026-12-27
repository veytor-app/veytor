import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { useMe } from "@/lib/access";
import type { ToolField, ToolVariant } from "@/lib/mcp";

import { ToolDoc } from "./tool-doc";
import { USER_CONTENT } from "./user-content";

/** Radix refuses an empty item value, so "not set" has a value of its own. */
const UNSET = "__unset__";

export function ToolForm({
  tool,
  variant,
  values,
  onChange,
}: {
  tool: string;
  variant: ToolVariant;
  values: Readonly<Record<string, string>>;
  onChange: (name: string, value: string) => void;
}) {
  return (
    <div
      className="grid grid-cols-[minmax(0,1fr)] gap-4 xl:grid-cols-[repeat(2,minmax(0,1fr))]"
      data-testid="mcp-tool-form"
    >
      {variant.fields.map((field) => (
        <Field key={field.name} tool={tool} field={field} value={values[field.name] ?? ""} onChange={onChange} />
      ))}
    </div>
  );
}

function Field({
  tool,
  field,
  value,
  onChange,
}: {
  tool: string;
  field: ToolField;
  value: string;
  onChange: (name: string, value: string) => void;
}) {
  const { t } = useTranslation();
  const me = useMe();
  const testId = `mcp-arg-${field.name}`;
  // Argument names are the tool's own, from `tools/list`, not app copy.
  const label = (
    <>
      <span {...USER_CONTENT}>{field.name}</span>
      {field.required ? (
        <span className="text-muted-foreground font-normal">{t("settings.mcp.playground.required")}</span>
      ) : null}
    </>
  );
  const hint =
    field.kind === "strings" || field.description ? (
      <>
        {field.kind === "strings" ? `${t("settings.mcp.playground.onePerLine")} ` : null}
        {field.description ? <ToolDoc tool={tool} argument={field.name} fallback={field.description} /> : null}
      </>
    ) : undefined;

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
    <div className={field.kind === "json" || field.kind === "strings" ? "xl:col-span-2" : "min-w-0"}>
      <FieldShell testId={testId} label={label} hint={hint}>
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
