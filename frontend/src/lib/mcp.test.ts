import { describe, expect, it } from "vitest";

import catalog from "../../../openapi/mcp-tools.json";
import { parseArguments, toArguments, toFormValues, toolVariants, unheldMembers } from "./mcp";

const createDraft = catalog.tools.find((tool) => tool.name === "ats_create_job_draft");

describe("the tool form model", () => {
  it("gives every argument of the published draft tool a field", () => {
    const [variant] = toolVariants(createDraft?.inputSchema ?? {});
    const kinds = Object.fromEntries(variant?.fields.map((field) => [field.name, field.kind]) ?? []);
    expect(Object.keys(kinds).sort()).toEqual(Object.keys(createDraft?.inputSchema.properties ?? {}).sort());
    expect(kinds).toMatchObject({ title: "string", salary_min_cents: "number", language: "enum", openings: "json" });
    expect(
      variant?.fields
        .filter((field) => field.required)
        .map((field) => field.name)
        .sort(),
    ).toEqual(["business_unit_id", "title"]);
  });

  it("splits a oneOf by gate and fixes the gate of each shape", () => {
    const variants = toolVariants({
      oneOf: ["job_approval", "offer_approval"].map((gate) => ({
        type: "object",
        properties: { gate: { const: gate }, comment: { type: "string" } },
      })),
    });
    expect(variants.map((variant) => variant.id)).toEqual(["job_approval", "offer_approval"]);
    const [first] = variants;
    expect(first && toArguments(first, {})).toEqual({ gate: "job_approval" });
  });

  it("leaves out empty values, types the others, and reads them back", () => {
    const [variant] = toolVariants({
      type: "object",
      properties: {
        title: { type: "string" },
        limit: { type: ["integer", "null"] },
        urgent: { type: "boolean" },
        tags: { type: "array", items: { type: "string" } },
        extra: { type: "object" },
      },
    });
    if (!variant) {
      throw new Error("no variant");
    }
    const args = toArguments(variant, { title: " ", limit: "5", urgent: "false", tags: "a\n\nb", extra: '{"a":1}' });
    expect(args).toEqual({ limit: 5, urgent: false, tags: ["a", "b"], extra: { a: 1 } });
    expect(toArguments(variant, toFormValues(variant, args))).toEqual(args);
    expect(toArguments(variant, { limit: "five" })).toEqual({ limit: "five" });
  });

  it("names the raw members the form cannot hold", () => {
    const variant = { id: "a", constants: { gate: "a" }, fields: [{ name: "title", kind: "string", required: true }] };
    const held = { gate: "a", title: "x" };
    expect(unheldMembers(variant as never, held)).toEqual([]);
    expect(unheldMembers(variant as never, { ...held, gate: "b", extra: 1 })).toEqual(["gate", "extra"]);
  });

  it("accepts only a JSON object in the raw editor", () => {
    expect(parseArguments('{"a":1}')).toEqual({ a: 1 });
    expect(parseArguments("[1]")).toBeNull();
    expect(parseArguments("{")).toBeNull();
  });
});
