import { CircleAlert } from "lucide-react";

/** What a settings page says after an out-of-date refusal or a lost answer. */
export function SaveNoticeMessage({ testId, kind, lines }: { testId: string; kind: string; lines: string[] }) {
  return (
    <div
      role="alert"
      data-testid={testId}
      data-kind={kind}
      className="bg-secondary text-secondary-foreground flex items-start gap-2 rounded-md border p-3 text-sm"
    >
      <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
      <div className="flex flex-col gap-1">
        {lines.map((line) => (
          <p key={line}>{line}</p>
        ))}
      </div>
    </div>
  );
}
