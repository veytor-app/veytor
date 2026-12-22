import { MutationObserver, QueryClient } from "@tanstack/react-query";

import { expect, it } from "vitest";

import { settingsSave, submission } from "./settings-save";

for (const field of ["api_key", "client_secret"]) {
  it.each([true, false])(`keeps ${field} out of mutation state on success=%s`, async (success) => {
    const client = new QueryClient();
    const secret = "typed-value";
    const observer = new MutationObserver(
      client,
      settingsSave(async (body: Record<string, string>) => {
        expect(body[field]).toBe(secret);
        if (!success) throw new Error("save failed");
        return "saved";
      }),
    );
    const unsubscribe = observer.subscribe(() => undefined);
    const result = observer.mutate(submission({ [field]: secret }));
    if (success) await expect(result).resolves.toBe("saved");
    else await expect(result).rejects.toThrow("save failed");
    const [mutation] = client.getMutationCache().getAll();
    expect(mutation?.options.gcTime).toBe(0);
    expect(JSON.stringify(mutation?.state)).not.toContain(secret);
    expect(observer.getCurrentResult().variables?.take).toThrow("Submission already used");
    unsubscribe();
    client.clear();
  });
}
