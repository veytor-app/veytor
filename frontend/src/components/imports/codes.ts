/** The codes the importer answers with, so a code the app has no text for is never shown raw. */
import type { components } from "@/lib/api-types.gen";

type Schema = components["schemas"];

const FILE_CODES = {
  "file.unreadable": true,
  "file.not_an_array": true,
  "file.duplicate_member": true,
  "file.json_member_limit": true,
  "file.no_header": true,
  "file.too_many_rows": true,
  "file.too_many_columns": true,
  "file.cell_too_long": true,
  "file.nested_too_deep": true,
  permission_revoked: true,
  job_failed: true,
} as const satisfies Record<Schema["ImportFailureCode"], true>;

export function isFileCode(code: string | undefined): code is Schema["ImportFailureCode"] {
  return code !== undefined && Object.hasOwn(FILE_CODES, code);
}

const MAPPING_CODES = {
  "mapping.identity_key_required": true,
  "mapping.name_required": true,
  "mapping.name_conflict": true,
  "mapping.stage_without_job": true,
  "mapping.tax_id_unsupported": true,
  "mapping.unknown_job": true,
  "mapping.unknown_stage": true,
  "mapping.stage_not_active": true,
  "mapping.column_reused": true,
  "mapping.unknown_column": true,
  "country_code.unknown": true,
  "locale.unsupported": true,
} as const satisfies Record<
  | Schema["ImportMappingCode"]
  | "mapping.column_reused"
  | "mapping.unknown_column"
  | "country_code.unknown"
  | "locale.unsupported",
  true
>;

export type MappingProblemCode = keyof typeof MAPPING_CODES;

export function isMappingCode(code: string | undefined): code is MappingProblemCode {
  return code !== undefined && Object.hasOwn(MAPPING_CODES, code);
}
