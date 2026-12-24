/**
 * The MCP playground's side of `/mcp` (MCP server and webhooks spec §6.2, §9 S5): JSON-RPC 2.0
 * calls with the session, and the form model built from a tool's `inputSchema`. The form never
 * judges the arguments: the server validates them and answers with a tool error.
 */
import { queryOptions } from "@tanstack/react-query";

import { type ApiClient, ApiError, apiClient, INVALID_RESPONSE_TYPE } from "./api-client";
import type { paths } from "./api-types.gen";

type McpBody = paths["/mcp"]["post"]["requestBody"]["content"]["application/json"];

export type JsonObject = Record<string, unknown>;

export type JsonRpcRequest = { jsonrpc: "2.0"; id: number; method: string; params?: JsonObject };
export type JsonRpcResponse = {
  jsonrpc: "2.0";
  id: unknown;
  result?: JsonObject;
  error?: { code: number; message: string; data?: unknown };
};

export type McpTool = {
  name: string;
  title?: string;
  description?: string;
  annotations?: { readOnlyHint?: boolean };
  inputSchema: JsonObject;
};

export function isObject(value: unknown): value is JsonObject {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

let nextId = 0;

export function rpcRequest(method: string, params?: JsonObject): JsonRpcRequest {
  nextId += 1;
  return { jsonrpc: "2.0", id: nextId, method, ...(params ? { params } : {}) };
}

export async function sendRpc(
  request: JsonRpcRequest,
  client: ApiClient = apiClient,
  signal?: AbortSignal,
): Promise<JsonRpcResponse> {
  const response: unknown = await client.POST("/mcp", {
    body: request as unknown as McpBody,
    ...(signal ? { signal } : {}),
  });
  if (!isObject(response)) {
    throw new ApiError({ type: INVALID_RESPONSE_TYPE, title: "Unexpected response", status: 200 });
  }
  return response as JsonRpcResponse;
}

export function mcpToolsQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: ["mcp-tools"],
    queryFn: async ({ signal }): Promise<McpTool[]> => {
      const response = await sendRpc(rpcRequest("tools/list"), client, signal);
      const tools = response.result?.tools;
      if (!Array.isArray(tools)) {
        throw new ApiError({ type: INVALID_RESPONSE_TYPE, title: "Unexpected response", status: 200 });
      }
      return tools as McpTool[];
    },
  });
}

export type FieldKind = "string" | "number" | "boolean" | "enum" | "strings" | "json";

export type ToolField = {
  name: string;
  kind: FieldKind;
  required: boolean;
  description?: string;
  format?: string;
  options?: string[];
};

/** One shape of the arguments: the whole schema, or one `oneOf` branch of it (by `gate`). */
export type ToolVariant = { id: string; constants: JsonObject; fields: ToolField[] };

/** The schema without its "or null" wrapper, following a local `$ref`. */
function resolve(schema: unknown, root: JsonObject): JsonObject {
  if (!isObject(schema)) {
    return {};
  }
  if (typeof schema.$ref === "string") {
    const name = schema.$ref.replace(/^#\/\$defs\//, "");
    return resolve(isObject(root.$defs) ? root.$defs[name] : undefined, root);
  }
  const branches = schema.oneOf ?? schema.anyOf;
  if (Array.isArray(branches)) {
    const real = branches.filter((branch) => !(isObject(branch) && branch.type === "null"));
    if (real.length === 1) {
      return { description: schema.description, ...resolve(real[0], root) };
    }
  }
  return schema;
}

function typeOf(schema: JsonObject): unknown {
  return Array.isArray(schema.type) ? schema.type.find((type) => type !== "null") : schema.type;
}

function toField(name: string, raw: unknown, required: boolean, root: JsonObject): ToolField {
  const schema = resolve(raw, root);
  const field: ToolField = {
    name,
    required,
    kind: "json",
    ...(typeof schema.description === "string" ? { description: schema.description } : {}),
    ...(typeof schema.format === "string" ? { format: schema.format } : {}),
  };
  if (Array.isArray(schema.enum)) {
    return { ...field, kind: "enum", options: schema.enum.filter((value) => typeof value === "string") };
  }
  const type = typeOf(schema);
  if (type === "string") {
    return { ...field, kind: "string" };
  }
  if (type === "integer" || type === "number") {
    return { ...field, kind: "number" };
  }
  if (type === "boolean") {
    return { ...field, kind: "boolean" };
  }
  if (type === "array" && typeOf(resolve(schema.items, root)) === "string") {
    return { ...field, kind: "strings" };
  }
  return field;
}

function constantOf(schema: unknown): unknown {
  if (!isObject(schema)) {
    return undefined;
  }
  return schema.const ?? (Array.isArray(schema.enum) && schema.enum.length === 1 ? schema.enum[0] : undefined);
}

function variantOf(schema: JsonObject, root: JsonObject, id: string): ToolVariant {
  const properties = isObject(schema.properties) ? schema.properties : {};
  const required = new Set(Array.isArray(schema.required) ? schema.required : []);
  const constants: JsonObject = {};
  const fields: ToolField[] = [];
  for (const [name, property] of Object.entries(properties)) {
    const constant = constantOf(property);
    if (constant === undefined) {
      fields.push(toField(name, property, required.has(name), root));
    } else {
      constants[name] = constant;
    }
  }
  // Required arguments come first; the others keep the schema's order.
  return { id, constants, fields: fields.toSorted((a, b) => Number(b.required) - Number(a.required)) };
}

export function toolVariants(inputSchema: JsonObject): ToolVariant[] {
  if (Array.isArray(inputSchema.oneOf)) {
    return inputSchema.oneOf.map((branch, index) => {
      const variant = variantOf(resolve(branch, inputSchema), inputSchema, String(index));
      return { ...variant, id: String(variant.constants.gate ?? index) };
    });
  }
  return [variantOf(inputSchema, inputSchema, "default")];
}

/** The arguments the form's text values stand for. An empty value is left out. */
export function toArguments(variant: ToolVariant, values: Readonly<Record<string, string>>): JsonObject {
  const result: JsonObject = { ...variant.constants };
  for (const { name, kind } of variant.fields) {
    const text = values[name] ?? "";
    if (text.trim() === "") {
      continue;
    }
    if (kind === "number") {
      const number = Number(text);
      // Not a number: sent as typed, so the server says what is wrong.
      result[name] = Number.isFinite(number) ? number : text;
    } else if (kind === "boolean") {
      result[name] = text === "true";
    } else if (kind === "strings") {
      result[name] = text
        .split("\n")
        .map((line) => line.trim())
        .filter(Boolean);
    } else if (kind === "json") {
      try {
        result[name] = JSON.parse(text);
      } catch {
        result[name] = text;
      }
    } else {
      result[name] = text;
    }
  }
  return result;
}

/** The form values that stand for `args`: the way back from the raw JSON editor. */
export function toFormValues(variant: ToolVariant, args: JsonObject): Record<string, string> {
  const values: Record<string, string> = {};
  for (const { name, kind } of variant.fields) {
    const value = args[name];
    if (value === undefined || value === null) {
      continue;
    }
    if (kind === "strings" && Array.isArray(value)) {
      values[name] = value.join("\n");
    } else {
      values[name] = typeof value === "object" ? JSON.stringify(value, null, 2) : String(value);
    }
  }
  return values;
}

/**
 * The members of `args` that the form would drop or overwrite: names the schema does not have, and
 * constants with another value.
 */
export function unheldMembers(variant: ToolVariant, args: JsonObject): string[] {
  const fields = new Set(variant.fields.map((field) => field.name));
  return Object.keys(args).filter(
    (name) =>
      !fields.has(name) &&
      !(
        Object.hasOwn(variant.constants, name) && JSON.stringify(args[name]) === JSON.stringify(variant.constants[name])
      ),
  );
}

/** The JSON object in the raw editor, or `null` when it does not hold one. */
export function parseArguments(text: string): JsonObject | null {
  try {
    const value: unknown = JSON.parse(text);
    return isObject(value) ? value : null;
  } catch {
    return null;
  }
}
