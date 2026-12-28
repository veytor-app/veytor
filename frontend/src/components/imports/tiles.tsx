import { useTranslation } from "react-i18next";

import type { components } from "@/lib/api-types.gen";

type Schema = components["schemas"];

/** One number per card: the label above, the number, what it means below. */
function Tiles({ tiles }: { tiles: readonly (readonly [string, string, number, string])[] }) {
  const { i18n } = useTranslation();
  const count = new Intl.NumberFormat(i18n.language);
  return (
    <dl className="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-5">
      {tiles.map(([key, label, value, hint]) => (
        <div key={key} className="bg-card shadow-card flex flex-col gap-1 rounded-xl border p-5">
          <dt className="text-muted-foreground text-sm">{label}</dt>
          <dd
            className="font-display text-4xl font-bold tracking-tight tabular-nums"
            data-testid={`import-tile-${key}`}
          >
            {count.format(value)}
          </dd>
          <dd className="text-muted-foreground text-xs">{hint}</dd>
        </div>
      ))}
    </dl>
  );
}

/** What the dry run says an import would do, with its notice totals. */
export function PreviewTiles({ summary }: { summary: Schema["ImportPreviewSummary"] }) {
  const { t } = useTranslation();
  const values = [
    ["create", summary.create],
    ["merge", summary.merge],
    ["applications", summary.applications_to_create],
    ["keys", summary.keys_to_add],
    ["skip", summary.skip],
    ["error", summary.error],
    ["noticeEmail", summary.notices.email],
    ["noticePhone", summary.notices.phone],
    ["noticeNone", summary.notices.undelivered],
    ["keyChange", summary.key_change_notices],
  ] as const;
  return (
    <Tiles
      tiles={values.map(
        ([key, value]) => [key, t(`imports.tiles.${key}`), value, t(`imports.tileHints.${key}`)] as const,
      )}
    />
  );
}

/** What a commit did. */
export function CommitTiles({ summary }: { summary: Schema["ImportCommitSummary"] }) {
  const { t } = useTranslation();
  const values = [
    ["created", summary.created],
    ["merged", summary.merged],
    ["applications", summary.applications],
    ["keys", summary.keys_added],
    ["skipped", summary.skipped],
    ["error", summary.error],
  ] as const;
  return (
    <Tiles
      tiles={values.map(
        ([key, value]) => [key, t(`imports.result.tiles.${key}`), value, t(`imports.result.tileHints.${key}`)] as const,
      )}
    />
  );
}
