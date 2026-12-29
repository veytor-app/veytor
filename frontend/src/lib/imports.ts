/**
 * The migration importer through the generated client (migration importer spec §§6.2, 7.3, 7.4).
 * Every operation needs `imports.manage` in the unit.
 *
 * A batch is asked again while the server works on it (`inspecting`, `validating`, `committing`), by
 * `pollImports`.
 */
import { infiniteQueryOptions, type QueryClient, type QueryKey, queryOptions } from "@tanstack/react-query";

import {
  ApiError,
  apiClient,
  createApiClient,
  HTTP_ERROR_TYPE,
  NETWORK_ERROR_TYPE,
  notifyApiError,
} from "./api-client";
import type { components } from "./api-types.gen";
import { backgroundHeaders, liveReads, pollActive } from "./background-reads";
import { xhrFetch } from "./xhr-fetch";

type Schema = components["schemas"];

export type ImportBatch = Schema["ImportBatch"];

/** Set on the way from the upload to its import, which then takes the focus. */
export type ImportHistoryState = { uploaded?: boolean };
export type ImportColumn = Schema["ImportColumn"];
export type ImportColumnValue = Schema["ImportColumnValue"];
export type ImportMapping = Schema["ImportMapping"];
export type ImportTarget = Schema["ImportTarget"];
export type ImportRow = Schema["ImportRow"];
export type ImportRowAction = Schema["ImportRowAction"];
export type ImportStatus = Schema["ImportStatus"];

export const MAX_UPLOAD_BYTES = 25 * 1024 * 1024;
export const ROWS_PAGE_SIZE = 200;
/** How often a batch the server is working on is asked again. */
export const WORKING_POLL_MS = 1500;
/** The version of the confirmation text the page shows (spec §7.6). A new text takes a new number. */
export const CONFIRMATION_VERSION = 1;
export const HISTORY_PAGE_SIZE = 20;

const WORKING: readonly ImportStatus[] = ["inspecting", "validating", "committing"];

export const IMPORTS_QUERY_KEY = ["imports"] as const;

/** Whether the server is still working on a batch in this status. */
/** A dry run that would write nobody: the API answers its commit with `import.nothing_to_commit`. */
export function hasNothingToImport(batch: ImportBatch) {
  const preview = batch.summary.preview;
  return batch.status === "previewed" && !!preview && preview.create + preview.merge === 0;
}

export function isWorking(status: ImportStatus) {
  return WORKING.includes(status);
}

/** Asks for a batch or the history again, as background reads; returns the stop. */
export function pollImports(client: QueryClient, queryKey: QueryKey) {
  return pollActive(client, queryKey, WORKING_POLL_MS);
}

function batchPath(unit: string, id: string) {
  return { business_unit_id: unit, import_id: id };
}

export function importKey(unit: string, id: string) {
  return [...IMPORTS_QUERY_KEY, unit, id] as const;
}

export function importQueryOptions(unit: string, id: string) {
  return queryOptions({
    ...liveReads,
    staleTime: 0,
    queryKey: [...importKey(unit, id), "batch"],
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/imports/{import_id}", {
        params: { path: batchPath(unit, id) },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

/** Distinct values of a column, or of a column within another's (stages within jobs). */
export function columnValuesQueryOptions(unit: string, id: string, revision: number, column: number, within?: number) {
  return queryOptions({
    queryKey: [...importKey(unit, id), "values", revision, column, within ?? null],
    queryFn: ({ signal }) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/imports/{import_id}/values", {
        params: {
          path: batchPath(unit, id),
          query: { column, ...(within === undefined ? {} : { within_column: within }) },
        },
        signal,
      }),
  });
}

/** The unit's imports, newest first. */
export function importHistoryQueryOptions(unit: string) {
  return infiniteQueryOptions({
    ...liveReads,
    staleTime: 0,
    queryKey: [...IMPORTS_QUERY_KEY, unit, "history"],
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/imports", {
        params: {
          path: { business_unit_id: unit },
          query: { limit: HISTORY_PAGE_SIZE, ...(context.pageParam ? { cursor: context.pageParam } : {}) },
        },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
    initialPageParam: "",
    getNextPageParam: (page) => page.next_cursor ?? undefined,
  });
}

export type RowFilter = {
  action: ImportRowAction | undefined;
  warningsOnly: boolean;
  /** Only rows the commit refused because the data changed. */
  changedOnly?: boolean;
  /** `finished_at` of an ended commit: its rows have outcomes, so the preview's cached rows are not reused. */
  finishedAt?: string | null;
};

export function importRowsQueryOptions(unit: string, id: string, revision: number, filter: RowFilter) {
  return infiniteQueryOptions({
    queryKey: [
      ...importKey(unit, id),
      "rows",
      revision,
      filter.action ?? null,
      filter.warningsOnly,
      filter.changedOnly ?? false,
      filter.finishedAt ?? null,
    ],
    queryFn: ({ pageParam, signal }) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/imports/{import_id}/rows", {
        params: {
          path: batchPath(unit, id),
          query: {
            limit: ROWS_PAGE_SIZE,
            ...(filter.action ? { action: filter.action } : {}),
            ...(filter.warningsOnly ? { has_warnings: true } : {}),
            ...(filter.changedOnly ? { changed_since_preview: true } : {}),
            ...(pageParam ? { cursor: pageParam } : {}),
          },
        },
        signal,
      }),
    initialPageParam: "",
    getNextPageParam: (page) => page.next_cursor ?? undefined,
  });
}

export function uploadImport(unit: string, file: File, onProgress: (fraction: number) => void) {
  const client = createApiClient({
    baseUrl: import.meta.env.VITE_API_BASE_URL,
    fetch: xhrFetch(onProgress),
    onError: notifyApiError,
  });
  return client.POST("/v1/business-units/{business_unit_id}/imports", {
    params: { path: { business_unit_id: unit } },
    // The generated type describes the multipart part; the serializer sends the file.
    body: { file: file.name },
    bodySerializer: () => {
      const form = new FormData();
      form.set("file", file);
      return form;
    },
  });
}

export function putImportMapping(unit: string, id: string, revision: number, mapping: ImportMapping) {
  return apiClient.PUT("/v1/business-units/{business_unit_id}/imports/{import_id}/mapping", {
    params: { path: batchPath(unit, id) },
    body: { expected_mapping_revision: revision, mapping },
  });
}

export function commitImport(unit: string, id: string, previewRevision: number) {
  return apiClient.POST("/v1/business-units/{business_unit_id}/imports/{import_id}/commit", {
    params: { path: batchPath(unit, id) },
    body: { expected_preview_revision: previewRevision, confirmation_version: CONFIRMATION_VERSION },
  });
}

/** Cancels a batch, or asks a committing one to stop. */
export function cancelImport(unit: string, id: string) {
  return apiClient.POST("/v1/business-units/{business_unit_id}/imports/{import_id}/cancel", {
    params: { path: batchPath(unit, id) },
  });
}

/**
 * Downloads the error CSV with the app's language, which the API writes its messages in. The answer
 * is `text/csv`, which the JSON client refuses, so this asks with `fetch`.
 */
export async function downloadImportErrors(unit: string, id: string, locale: string): Promise<void> {
  const base = (import.meta.env.VITE_API_BASE_URL ?? "").replace(/\/+$/, "");
  const path = `/v1/business-units/${encodeURIComponent(unit)}/imports/${encodeURIComponent(id)}/errors.csv`;
  let response: Response;
  try {
    response = await fetch(`${base}${path}`, { headers: { accept: "text/csv", "accept-language": locale } });
  } catch (cause) {
    throw new ApiError({ type: NETWORK_ERROR_TYPE, title: "Network request failed", status: 0 }, { cause });
  }
  if (!response.ok) {
    const error = new ApiError({ type: HTTP_ERROR_TYPE, title: `HTTP ${response.status}`, status: response.status });
    notifyApiError(error);
    throw error;
  }
  const url = URL.createObjectURL(await response.blob());
  const link = document.createElement("a");
  link.href = url;
  link.download = `import-${id}-errors.csv`;
  link.style.display = "none";
  document.body.append(link);
  link.click();
  link.remove();
  // Some browsers read the object URL after `click` returns: release it once the download began.
  window.setTimeout(() => URL.revokeObjectURL(url), 60_000);
}
