import { useState } from "react";

import { useMutation, useMutationState, useQuery, useQueryClient } from "@tanstack/react-query";

import type { ParseKeys } from "i18next";
import { Play, Wrench } from "lucide-react";
import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { EmptyState } from "@/components/shell/empty-state";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { useMe } from "@/lib/access";
import { isApiError } from "@/lib/api-client";
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import { GATE_PROPOSALS_QUERY_KEY } from "@/lib/gate-proposals";
import { isTranslationKey } from "@/lib/i18n";
import {
  isObject,
  type JsonObject,
  type JsonRpcRequest,
  type JsonRpcResponse,
  type McpTool,
  mcpToolsQueryOptions,
  parseArguments,
  rpcRequest,
  sendRpc,
  toArguments,
  toFormValues,
  toolVariants,
  unheldMembers,
} from "@/lib/mcp";
import { assertOnline, isNotSent } from "@/lib/not-sent";

import { ConfirmAction, type ConfirmRequest } from "./confirm-action";
import { ErrorText, Section } from "./shared";
import { ToolDoc } from "./tool-doc";
import { ToolForm } from "./tool-form";
import { CODE_CLASSES, CodeBlock, USER_CONTENT } from "./user-content";

export const DECISIONS_SECTION_ID = "mcp-decisions";

export function Playground() {
  const { t } = useTranslation();
  const tools = useQuery(mcpToolsQueryOptions());
  const [selected, setSelected] = useState<string | null>(null);
  const tool = tools.data?.find((candidate) => candidate.name === selected) ?? tools.data?.[0];

  return (
    <Section
      testId="mcp-playground"
      title={t("settings.mcp.playground.title")}
      description={t("settings.mcp.playground.description")}
    >
      {tools.isPending ? <QueryLoading testId="mcp-tools-loading" label={t("settings.mcp.loading")} /> : null}
      {tools.isError ? (
        <QueryError
          error={tools.error}
          testId="mcp-tools-error"
          message={t("settings.mcp.playground.loadFailed")}
          retryLabel={t("settings.mcp.retry")}
          onRetry={() => void tools.refetch()}
        />
      ) : null}
      {tools.isSuccess && !tool ? (
        <EmptyState
          icon={Wrench}
          title={t("settings.mcp.playground.empty.title")}
          description={t("settings.mcp.playground.empty.description")}
        />
      ) : null}
      {tool ? (
        <div className="grid grid-cols-[minmax(0,1fr)] gap-4 lg:grid-cols-[minmax(0,16rem)_minmax(0,1fr)]">
          <ul className="flex flex-col gap-2" aria-label={t("settings.mcp.playground.tools")}>
            {tools.data?.map((candidate) => (
              <li key={candidate.name}>
                <ToolButton
                  tool={candidate}
                  selected={candidate.name === tool.name}
                  onSelect={() => setSelected(candidate.name)}
                />
              </li>
            ))}
          </ul>
          <ToolRunner key={tool.name} tool={tool} />
        </div>
      ) : null}
    </Section>
  );
}

function ToolButton({ tool, selected, onSelect }: { tool: McpTool; selected: boolean; onSelect: () => void }) {
  const { t } = useTranslation();
  const readOnly = tool.annotations?.readOnlyHint === true;

  return (
    <button
      type="button"
      aria-pressed={selected}
      onClick={onSelect}
      data-testid={`mcp-tool-${tool.name}`}
      className="bg-card hover:bg-secondary focus-visible:ring-ring aria-pressed:border-foreground flex w-full flex-col items-start gap-1 rounded-md border p-3 text-left outline-hidden focus-visible:ring-2"
    >
      <span className="font-mono text-xs font-medium break-all" {...USER_CONTENT}>
        {tool.title ?? tool.name}
      </span>
      <span className="text-muted-foreground text-xs">
        {tool.description ? <ToolDoc tool={tool.name} fallback={tool.description} /> : null}
      </span>
      <Badge variant={readOnly ? "outline" : "secondary"} className="font-normal">
        {t(readOnly ? "settings.mcp.playground.readOnly" : "settings.mcp.playground.writes")}
      </Badge>
    </button>
  );
}

type Run = { request: JsonRpcRequest; response: JsonRpcResponse };

function ToolRunner({ tool }: { tool: McpTool }) {
  const { t } = useTranslation();
  const me = useMe();
  const queryClient = useQueryClient();
  const variants = toolVariants(tool.inputSchema);
  const [variantId, setVariantId] = useState(variants[0]?.id ?? "");
  const [values, setValues] = useState<Record<string, string>>({});
  // `null` while the form is shown; the text of the raw editor otherwise.
  const [raw, setRaw] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<ConfirmRequest | null>(null);
  // Set when the form was asked for and could not hold the raw arguments.
  const [refused, setRefused] = useState(false);

  const variant = variants.find((candidate) => candidate.id === variantId) ?? variants[0];
  const args = raw === null ? (variant ? toArguments(variant, values) : {}) : parseArguments(raw);

  // The call and its outcome live in the mutation cache, per tool, not in this runner: selecting
  // another tool neither loses a pending write nor offers to send it again. A change of the
  // signed-in account clears the cache.
  const mutationKey = ["mcp-run", tool.name];
  const mutation = useMutation({
    mutationKey,
    gcTime: Number.POSITIVE_INFINITY,
    // Offline, fail at once: a paused call would be sent on reconnect, after the page was left.
    networkMode: "always",
    mutationFn: async (callArguments: JsonObject): Promise<Run> => {
      // A call that got no answer may have made a change: offline, that stays the thing to say.
      // A refusal in between settles nothing about it; only a later answer does.
      const earlier = queryClient.getMutationCache().findAll({ mutationKey, exact: true }).slice(0, -1);
      const settled = earlier.findLast(
        ({ state }) => state.status === "success" || isCandidateWriteOutcomeUnknown(state.error),
      );
      assertOnline(settled?.state.error ?? undefined);
      const request = rpcRequest("tools/call", { name: tool.name, arguments: callArguments });
      return { request, response: await sendRpc(request) };
    },
    onSettled: () => {
      // A call with no answer may also have recorded a proposal.
      if (tool.annotations?.readOnlyHint !== true) {
        void queryClient.invalidateQueries({ queryKey: GATE_PROPOSALS_QUERY_KEY });
      }
    },
    onSuccess: () => {
      // A tool can change what other pages show.
      if (tool.annotations?.readOnlyHint !== true) {
        void queryClient.invalidateQueries({ queryKey: ["jobs"] });
      }
    },
  });

  const call = useMutationState({
    filters: { mutationKey, exact: true },
    select: (entry) => entry.state,
  }).at(-1);
  const pending = call?.status === "pending";
  const outcome = call?.data as Run | undefined;

  const unheld = refused && raw !== null && variant && args ? unheldMembers(variant, args) : [];

  const toggleRaw = () => {
    if (!variant) {
      return;
    }
    if (raw === null) {
      setRaw(JSON.stringify(toArguments(variant, values), null, 2));
    } else if (args && unheldMembers(variant, args).length > 0) {
      setRefused(true);
    } else if (args) {
      setRefused(false);
      setValues(toFormValues(variant, args));
      setRaw(null);
    }
  };

  // Like `toggleRaw`, never drops raw text: only the gate's constants change in it, and text that
  // is not a JSON object keeps its variant.
  const selectVariant = (id: string) => {
    if (raw !== null) {
      const next = variants.find((candidate) => candidate.id === id);
      if (!args || !next) {
        return;
      }
      setRaw(JSON.stringify({ ...args, ...next.constants }, null, 2));
    }
    setVariantId(id);
    setRefused(false);
  };

  const run = () => {
    if (!args) {
      return;
    }
    if (tool.annotations?.readOnlyHint === true) {
      mutation.mutate(args);
      return;
    }
    setConfirm({
      testId: "mcp-run-dialog",
      title: t("settings.mcp.playground.confirm.title", { tool: tool.name }),
      description: t("settings.mcp.playground.confirm.description", { name: me?.user?.display_name ?? "" }),
      confirm: t("settings.mcp.playground.run"),
      // The dialog closes at once; the outcome, or the failure, shows under the form.
      run: () => {
        mutation.mutate(args);
        return Promise.resolve();
      },
      errorMessage: () => t("settings.mcp.errors.failed"),
    });
  };

  const error = call?.error;
  return (
    <div className="flex min-w-0 flex-col gap-4">
      {variants.length > 1 ? (
        <FieldShell testId="mcp-variant" label={t("settings.mcp.playground.gate")}>
          {(control) => (
            <Select value={variantId} onValueChange={selectVariant}>
              <SelectTrigger {...control} className="w-full" data-testid="mcp-variant">
                <SelectValue />
              </SelectTrigger>
              <SelectContent position="popper">
                {variants.map((option) => (
                  <SelectItem key={option.id} value={option.id}>
                    <span {...USER_CONTENT}>{option.id}</span>
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          )}
        </FieldShell>
      ) : null}
      <div className="flex justify-end">
        <Button
          type="button"
          variant="outline"
          size="sm"
          aria-pressed={raw !== null}
          onClick={toggleRaw}
          data-testid="mcp-raw-toggle"
        >
          {t("settings.mcp.playground.rawToggle")}
        </Button>
      </div>
      {raw === null ? (
        variant ? (
          <ToolForm
            tool={tool.name}
            variant={variant}
            values={values}
            onChange={(name, value) => setValues((current) => ({ ...current, [name]: value }))}
          />
        ) : null
      ) : (
        <FieldShell
          testId="mcp-raw"
          label={t("settings.mcp.playground.rawLabel")}
          error={args ? undefined : t("settings.mcp.playground.invalidJson")}
        >
          {(control) => (
            <Textarea
              {...control}
              data-testid="mcp-raw"
              className="min-h-40 font-mono"
              spellCheck={false}
              value={raw}
              onChange={(event) => setRaw(event.target.value)}
            />
          )}
        </FieldShell>
      )}
      {unheld.length > 0 ? (
        <ErrorText testId="mcp-raw-unheld">
          <span>
            {t("settings.mcp.playground.unheldMembers")}{" "}
            <span className="font-mono break-all" {...USER_CONTENT}>
              {unheld.join(", ")}
            </span>
          </span>
        </ErrorText>
      ) : null}
      <div>
        <Button type="button" onClick={run} disabled={!args || pending} data-testid="mcp-run">
          <Play size={16} strokeWidth={1.75} aria-hidden="true" />
          {t(pending ? "settings.mcp.playground.running" : "settings.mcp.playground.run")}
        </Button>
      </div>
      {call?.status === "error" ? (
        <ErrorText testId="mcp-run-error">
          {isApiError(error) && error.status === 429
            ? t("settings.mcp.errors.rateLimited", { seconds: error.retryAfterSeconds ?? 60 })
            : t(isNotSent(error) ? "errors.notSent" : "settings.mcp.playground.runFailed")}
        </ErrorText>
      ) : null}
      {outcome ? <Outcome run={outcome} /> : null}
      <ConfirmAction request={confirm} onClose={() => setConfirm(null)} />
    </div>
  );
}

function Outcome({ run }: { run: Run }) {
  const { t } = useTranslation();
  const { result, error } = run.response;
  const content = result?.structuredContent;
  const pending = isObject(content) && content.status === "pending_confirmation";

  return (
    <div className="flex min-w-0 flex-col gap-3" data-testid="mcp-outcome" aria-live="polite">
      {error ? (
        <ErrorText testId="mcp-rpc-error">
          {t("settings.mcp.playground.rpcError", { code: error.code })} <span {...USER_CONTENT}>{error.message}</span>
        </ErrorText>
      ) : null}
      {result?.isError === true && isObject(content) ? <ToolProblem problem={content} /> : null}
      {result ? (
        <CodeBlock testId="mcp-result" label={t("settings.mcp.playground.result")}>
          {JSON.stringify(content ?? result, null, 2)}
        </CodeBlock>
      ) : null}
      {pending ? (
        <a href={`#${DECISIONS_SECTION_ID}`} className="text-foreground text-sm underline underline-offset-4">
          {t("settings.mcp.playground.goToDecisions")}
        </a>
      ) : null}
      <div className="grid grid-cols-[minmax(0,1fr)] gap-3 2xl:grid-cols-2">
        <CodeBlock testId="mcp-rpc-request" label={t("settings.mcp.playground.request")}>
          {JSON.stringify(run.request, null, 2)}
        </CodeBlock>
        <CodeBlock testId="mcp-rpc-response" label={t("settings.mcp.playground.response")}>
          {JSON.stringify(run.response, null, 2)}
        </CodeBlock>
      </div>
    </div>
  );
}

/** A tool error as its Problem Details, with the translated title of its type. */
function ToolProblem({ problem }: { problem: JsonObject }) {
  const { t, i18n } = useTranslation();
  const slug = typeof problem.type === "string" ? problem.type.split(":").at(-1) : undefined;
  const key = `settings.mcp.playground.problems.${slug}`;
  const title: ParseKeys | null = isTranslationKey(i18n, key) ? key : null;
  const errors = Array.isArray(problem.errors) ? problem.errors.filter(isObject) : [];

  return (
    <div
      role="alert"
      data-testid="mcp-tool-error"
      className="border-destructive flex flex-col gap-1 rounded-md border p-3"
    >
      <p className="text-destructive text-sm font-medium">
        {title ? t(title) : <span {...USER_CONTENT}>{String(problem.title ?? "")}</span>}
      </p>
      <p className={`${CODE_CLASSES} text-muted-foreground`} {...USER_CONTENT}>
        {String(problem.status ?? "")} {String(problem.type ?? "")}
      </p>
      {errors.map((item) => (
        <p key={`${String(item.pointer)} ${String(item.code)}`} className={CODE_CLASSES} {...USER_CONTENT}>
          {String(item.pointer ?? "")} {String(item.code ?? item.message ?? "")}
        </p>
      ))}
    </div>
  );
}
