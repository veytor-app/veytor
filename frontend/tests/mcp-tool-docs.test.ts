import { describe, expect, it } from "vitest";

import { type McpTool, toolVariants } from "@/lib/mcp";
import enUS from "@/locales/en-US.json";
import ptBR from "@/locales/pt-BR.json";

import { readFileSync } from "node:fs";

// The tools the server really offers: `openapi/mcp-tools.json`, which a server test keeps current.
const catalog: { tools: McpTool[] } = JSON.parse(
  readFileSync(new URL("../../openapi/mcp-tools.json", import.meta.url), "utf8"),
);

/** The texts the playground shows of each tool, as the server writes them. */
const served = Object.fromEntries(
  catalog.tools.map((tool) => [
    tool.name,
    {
      description: tool.description,
      args: Object.fromEntries(
        toolVariants(tool.inputSchema)
          .flatMap((variant) => variant.fields)
          .flatMap((field) => (field.description ? [[field.name, field.description]] : [])),
      ),
    },
  ]),
);

const names = (docs: typeof served) =>
  Object.entries(docs)
    .map(([tool, doc]) => [tool, Object.keys(doc.args).sort()])
    .sort();

describe("MCP playground tool texts", () => {
  it("has the server's own text in en-US, so a changed description is translated again", () => {
    expect(enUS.settings.mcp.playground.toolDocs).toEqual(served);
  });

  it("translates every tool and described argument, and no other, in pt-BR", () => {
    expect(names(ptBR.settings.mcp.playground.toolDocs)).toEqual(names(served));
  });
});
