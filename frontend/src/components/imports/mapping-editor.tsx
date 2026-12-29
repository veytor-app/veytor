import { useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/privacy/portal-format";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { countriesQueryOptions } from "@/lib/business-units";
import {
  assignTarget,
  IMPORT_TARGETS,
  type MappingDraft,
  mappingProblems,
  parserMapping,
  targetOfColumn,
  toMapping,
} from "@/lib/import-mapping";
import { type ImportBatch, type ImportMapping, importKey, putImportMapping } from "@/lib/imports";

import { isMappingCode, type MappingProblemCode } from "./codes";
import { ValueMapping } from "./value-mapping";

export type MappingStep = "columns" | "values";

const NONE = "none";

export type MappingFailure = "conflict" | "unknown" | "failed";

/** The codes whose control is on the value step. */
const VALUE_CODES: readonly MappingProblemCode[] = [
  "mapping.unknown_job",
  "mapping.unknown_stage",
  "mapping.stage_not_active",
];
/** The codes of the rules about which targets are mapped: shown above the columns. */
const COLUMN_CODES: readonly MappingProblemCode[] = [
  "mapping.identity_key_required",
  "mapping.name_required",
  "mapping.name_conflict",
  "mapping.stage_without_job",
  "mapping.column_reused",
  "mapping.unknown_column",
];

type Props = {
  businessUnitId: string;
  batch: ImportBatch;
  step: MappingStep;
  /** `undefined` leaves the mapping for the preview. */
  onStep: (step: MappingStep | undefined) => void;
  /** The page holds the choices and the failure: a new revision mounts the editor again. */
  draft: MappingDraft;
  onDraft: (update: (current: MappingDraft) => MappingDraft) => void;
  onSaved: () => void;
  failure: MappingFailure | undefined;
  onFailure: (failure: MappingFailure | undefined) => void;
};

/** Map columns, then map values (migration importer spec §9 S3, criteria 3 and 4). */
export function MappingEditor({
  businessUnitId,
  batch,
  step,
  onStep,
  draft,
  onDraft: setDraft,
  onSaved,
  failure,
  onFailure,
}: Props) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [codes, setCodes] = useState<MappingProblemCode[]>([]);

  const save = useMutation({
    mutationFn: (mapping: ImportMapping) => putImportMapping(businessUnitId, batch.id, batch.mapping_revision, mapping),
    onMutate: () => {
      setCodes([]);
      onFailure(undefined);
      // The choices on screen stay, also when another revision arrives first.
      setDraft((current) => current);
    },
    onSuccess: (next) => {
      queryClient.setQueryData([...importKey(businessUnitId, batch.id), "batch"], next);
      onSaved();
      onStep(undefined);
    },
    onError: (error) => {
      const refused = isApiError(error) && error.status === 422 ? (error.errors ?? []) : [];
      const known = refused.map((item) => item.code).filter(isMappingCode);
      if (known.length > 0) {
        setCodes([...new Set(known)]);
        onStep(known.every((code) => VALUE_CODES.includes(code)) ? "values" : "columns");
        return;
      }
      const stale = isApiError(error) && (error.status === 409 || error.status === 410);
      onFailure(stale ? "conflict" : isWriteOutcomeUnknown(error) ? "unknown" : "failed");
      void queryClient.invalidateQueries({ queryKey: importKey(businessUnitId, batch.id) });
    },
  });

  const submit = () => save.mutate(toMapping(batch, draft));
  const failureMessage = failure ? (
    <p role="alert" className="text-destructive text-sm" data-testid="import-mapping-failure">
      {t(`imports.mapping.${failure}`)}
    </p>
  ) : null;

  if (step === "values") {
    return (
      <div className="flex flex-col gap-4">
        <ProblemList codes={codes.filter((code) => VALUE_CODES.includes(code))} />
        <ValueMapping businessUnitId={businessUnitId} batch={batch} draft={draft} onChange={setDraft} />
        {failureMessage}
        <div className="flex flex-wrap gap-2">
          <Button variant="outline" onClick={() => onStep("columns")} data-testid="import-back-columns">
            {t("imports.mapping.back")}
          </Button>
          <Button onClick={submit} disabled={save.isPending} data-testid="import-preview-submit">
            {t("imports.mapping.preview")}
          </Button>
        </div>
      </div>
    );
  }

  const next = () => {
    const problems = mappingProblems(draft.fields);
    setCodes(problems);
    if (problems.length > 0) return;
    if (draft.fields.job === undefined) submit();
    else onStep("values");
  };

  return (
    <div className="flex flex-col gap-4">
      <ParserOptions
        batch={batch}
        disabled={save.isPending}
        onRead={(change) => save.mutate(parserMapping(batch, change))}
      />
      <ProblemList codes={codes.filter((code) => COLUMN_CODES.includes(code))} />
      <div className="bg-card overflow-x-auto rounded-xl border">
        <Table data-testid="import-columns">
          <TableHeader>
            <TableRow>
              <TableHead scope="col">{t("imports.mapping.column")}</TableHead>
              <TableHead scope="col">{t("imports.mapping.samples")}</TableHead>
              <TableHead scope="col">{t("imports.mapping.target")}</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {(batch.columns ?? []).map((column, index) => {
              const target = targetOfColumn(draft.fields, index);
              const suggested = target !== undefined && batch.suggested_mapping?.[target] === index;
              return (
                // The columns of one inspected file never move, and two may share a label.
                // biome-ignore lint/suspicious/noArrayIndexKey: the index is the column's identity (spec §6.1).
                <TableRow key={index} data-testid={`import-column-${index}`}>
                  <TableCell className="max-w-56 font-medium break-words whitespace-normal" {...USER_CONTENT}>
                    {column.label}
                  </TableCell>
                  <TableCell className="text-muted-foreground max-w-80 break-words whitespace-normal">
                    <span {...USER_CONTENT}>{column.samples.join(" · ")}</span>
                  </TableCell>
                  <TableCell>
                    <div className="flex flex-wrap items-center gap-2">
                      <Select
                        value={target ?? NONE}
                        onValueChange={(value) =>
                          setDraft((current) => ({
                            ...current,
                            fields: assignTarget(
                              current.fields,
                              index,
                              IMPORT_TARGETS.find((known) => known === value),
                            ),
                          }))
                        }
                      >
                        <SelectTrigger
                          className="min-w-52"
                          aria-label={t("imports.mapping.targetOf", { column: column.label })}
                          data-testid={`import-target-${index}`}
                        >
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                          <SelectItem value={NONE}>{t("imports.mapping.ignore")}</SelectItem>
                          {IMPORT_TARGETS.map((known) => (
                            <SelectItem key={known} value={known}>
                              {t(`imports.targets.${known}`)}
                            </SelectItem>
                          ))}
                        </SelectContent>
                      </Select>
                      {suggested ? (
                        <Badge variant="secondary" data-testid={`import-suggested-${index}`}>
                          {t("imports.mapping.suggested")}
                        </Badge>
                      ) : null}
                    </div>
                    {target === "tax_id" && codes.includes("mapping.tax_id_unsupported") ? (
                      <Problem code="mapping.tax_id_unsupported" />
                    ) : null}
                  </TableCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      </div>
      <Defaults
        draft={draft}
        codes={codes}
        onChange={(defaults) => setDraft((current) => ({ ...current, defaults }))}
      />
      {failureMessage}
      <div>
        <Button onClick={next} disabled={save.isPending} data-testid="import-continue">
          {t(draft.fields.job === undefined ? "imports.mapping.preview" : "imports.mapping.continue")}
        </Button>
      </div>
    </div>
  );
}

function Problem({ code }: { code: MappingProblemCode }) {
  const { t } = useTranslation();
  return (
    <p role="alert" className="text-destructive mt-1 text-sm whitespace-normal" data-testid={`import-problem-${code}`}>
      {t(`imports.codes.${code}`)}
    </p>
  );
}

function ProblemList({ codes }: { codes: readonly MappingProblemCode[] }) {
  return codes.length > 0 ? (
    <div>
      {codes.map((code) => (
        <Problem key={code} code={code} />
      ))}
    </div>
  ) : null;
}

const FORMATS = ["csv", "json"] as const;
const ENCODINGS = ["utf-8", "windows-1252"] as const;
const DELIMITERS = [",", ";", "\t", "|"] as const;
const DELIMITER_KEYS = { ",": "comma", ";": "semicolon", "\t": "tab", "|": "pipe" } as const;

/** How the file is read. A change reads the file again, so it is applied on its own. */
function ParserOptions({
  batch,
  disabled,
  onRead,
}: {
  batch: ImportBatch;
  disabled: boolean;
  onRead: (change: Pick<ImportMapping, "format" | "encoding" | "delimiter">) => void;
}) {
  const { t } = useTranslation();
  const [format, setFormat] = useState(batch.format ?? "csv");
  const [encoding, setEncoding] = useState(batch.encoding ?? "utf-8");
  const [delimiter, setDelimiter] = useState(batch.delimiter ?? ",");
  const change = {
    ...(format === batch.format ? {} : { format }),
    ...(format === "csv" && encoding !== batch.encoding ? { encoding } : {}),
    ...(format === "csv" && delimiter !== batch.delimiter ? { delimiter } : {}),
  };
  return (
    <fieldset className="bg-card flex flex-wrap items-end gap-4 rounded-xl border p-4" data-testid="import-parser">
      <legend className="sr-only">{t("imports.parser.title")}</legend>
      <Choice
        label={t("imports.parser.format")}
        testId="import-format"
        value={format}
        onChange={(value) => setFormat(FORMATS.find((known) => known === value) ?? format)}
        options={FORMATS.map((value) => [value, value.toUpperCase()])}
      />
      {format === "csv" ? (
        <>
          <Choice
            label={t("imports.parser.encoding")}
            testId="import-encoding"
            value={encoding}
            onChange={(value) => setEncoding(ENCODINGS.find((known) => known === value) ?? encoding)}
            options={[
              ["utf-8", "UTF-8"],
              ["windows-1252", "Windows-1252"],
            ]}
          />
          <Choice
            label={t("imports.parser.delimiter")}
            testId="import-delimiter"
            value={delimiter}
            onChange={(value) => setDelimiter(DELIMITERS.find((known) => known === value) ?? delimiter)}
            options={DELIMITERS.map((value) => [value, t(`imports.parser.${DELIMITER_KEYS[value]}`)])}
          />
        </>
      ) : null}
      <Button
        variant="outline"
        disabled={disabled || Object.keys(change).length === 0}
        onClick={() => onRead(change)}
        data-testid="import-read-again"
      >
        {t("imports.parser.readAgain")}
      </Button>
    </fieldset>
  );
}

function Choice({
  label,
  testId,
  value,
  onChange,
  options,
}: {
  label: string;
  testId: string;
  value: string;
  onChange: (value: string) => void;
  options: readonly (readonly [string, string])[];
}) {
  const id = `${testId}-control`;
  return (
    <div className="flex flex-col gap-2">
      <Label htmlFor={id}>{label}</Label>
      <Select value={value} onValueChange={onChange}>
        <SelectTrigger id={id} className="min-w-44" data-testid={testId}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {options.map(([option, text]) => (
            <SelectItem key={option} value={option}>
              {text}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </div>
  );
}

const DATE_FORMATS = ["YYYY-MM-DD", "DD/MM/YYYY", "MM/DD/YYYY"] as const;
const LOCALES = ["en-US", "pt-BR"] as const;

/** A value left to the unit is not sent: the server takes the unit's and its pack's default. */
function Defaults({
  draft,
  codes,
  onChange,
}: {
  draft: MappingDraft;
  codes: readonly MappingProblemCode[];
  onChange: (defaults: MappingDraft["defaults"]) => void;
}) {
  const { t, i18n } = useTranslation();
  const countries = useQuery(countriesQueryOptions());
  const names = new Intl.DisplayNames([i18n.language], { type: "region" });
  const set = (key: keyof MappingDraft["defaults"], value: string) => {
    const { [key]: _, ...rest } = draft.defaults;
    onChange(value === NONE ? rest : { ...rest, [key]: value });
  };
  const unitDefault: [string, string] = [NONE, t("imports.defaults.unit")];
  return (
    <fieldset className="bg-card flex flex-wrap items-start gap-4 rounded-xl border p-4">
      <legend className="sr-only">{t("imports.defaults.title")}</legend>
      <div>
        <Choice
          label={t("imports.defaults.country")}
          testId="import-default-country"
          value={draft.defaults.country_code ?? NONE}
          onChange={(value) => set("country_code", value)}
          options={[unitDefault, ...(countries.data ?? []).map(({ code }) => [code, names.of(code) ?? code] as const)]}
        />
        {codes.includes("country_code.unknown") ? <Problem code="country_code.unknown" /> : null}
      </div>
      <div>
        <Choice
          label={t("imports.defaults.locale")}
          testId="import-default-locale"
          value={draft.defaults.locale ?? NONE}
          onChange={(value) => set("locale", value)}
          options={[unitDefault, ...LOCALES.map((value) => [value, t(`imports.defaults.locales.${value}`)] as const)]}
        />
        {codes.includes("locale.unsupported") ? <Problem code="locale.unsupported" /> : null}
      </div>
      <Choice
        label={t("imports.defaults.dateFormat")}
        testId="import-default-date"
        value={draft.defaults.date_format ?? NONE}
        onChange={(value) => set("date_format", value)}
        options={[unitDefault, ...DATE_FORMATS.map((value) => [value, value] as const)]}
      />
    </fieldset>
  );
}
