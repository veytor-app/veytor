/**
 * Saves a JSON document the app already holds as a file, through a temporary object URL: the
 * browser's own download, with no second request to the API.
 */
export function saveJsonFile(data: unknown, fileName: string): void {
  saveFile(new Blob([`${JSON.stringify(data, null, 2)}\n`], { type: "application/json" }), fileName);
}

/** Saves a file the app already holds, such as one it read with a credential in a header. */
export function saveFile(blob: Blob, fileName: string): void {
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = fileName;
  link.rel = "noopener";
  link.style.display = "none";
  document.body.append(link);
  link.click();
  link.remove();
  // Some browsers read the object URL after `click` returns: release it once the download began.
  window.setTimeout(() => URL.revokeObjectURL(url), 60_000);
}
