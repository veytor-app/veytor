import type { ComponentProps } from "react";

/**
 * The import progress bar. Tailwind's border reset takes `<progress>` out of native rendering, where
 * `accent-color` has no effect and the browser paints its own colors, so the bar is styled here.
 */
export function ProgressBar(props: Omit<ComponentProps<"progress">, "className">) {
  return (
    <progress
      {...props}
      className="bg-muted [&::-moz-progress-bar]:bg-primary [&::-webkit-progress-bar]:bg-muted [&::-webkit-progress-value]:bg-primary h-2 w-full appearance-none overflow-hidden rounded-full"
    />
  );
}
