/** Values from the API, not app copy: the browser does not translate them; the string audit skips them. */
export const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

export const CODE_CLASSES = "font-mono text-xs tabular-nums";

/** Monospaced text from the API or for the user to copy; scrolls, and the keyboard can reach it. */
export function CodeBlock({ testId, label, children }: { testId: string; label: string; children: string }) {
  return (
    <figure className="flex min-w-0 flex-col gap-1">
      <figcaption className="text-muted-foreground text-xs font-medium">{label}</figcaption>
      <pre
        // biome-ignore lint/a11y/noNoninteractiveTabindex: a scrollable region must be reachable by keyboard.
        tabIndex={0}
        data-testid={testId}
        className={`${CODE_CLASSES} bg-card focus-visible:ring-ring max-h-80 overflow-auto rounded-md border p-3 outline-hidden focus-visible:ring-2`}
        {...USER_CONTENT}
      >
        {children}
      </pre>
    </figure>
  );
}
