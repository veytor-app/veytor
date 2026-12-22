import { describe, expect, it } from "vitest";

import { hasEnterpriseModule } from "./license";

describe("hasEnterpriseModule (enterprise license spec §9 S3)", () => {
  it("allows only the modules `Me` lists", () => {
    const me = { enterprise_modules: ["sso_saml" as const] };

    expect(hasEnterpriseModule(me, "sso_saml")).toBe(true);
    expect(hasEnterpriseModule(me, "white_label_rpo")).toBe(false);
  });

  it("allows nothing before `Me` is known", () => {
    expect(hasEnterpriseModule(undefined, "sso_saml")).toBe(false);
  });
});
