import { afterEach, describe, expect, it, vi } from "vitest";

const RECORD = { organizationSlug: "acme", organizationName: "Acme Ltd", businessUnitName: "Acme Sao Paulo Unit" };
const CONTROLLER = { organization_name: "Acme Ltd", business_unit_name: "Acme Sao Paulo Unit" };

/**
 * A browser with a cookie jar. `refuse` drops every write, and `shadow` adds a second cookie of the
 * same name with another value, as a more specific path or a sibling host could.
 */
function stubBrowser({ protocol = "https:", refuse = false }: { protocol?: string; refuse?: boolean } = {}) {
  const jar = new Map<string, string>();
  const extra: string[] = [];
  const writes: string[] = [];
  vi.stubGlobal("window", { location: { protocol } });
  vi.stubGlobal("document", {
    get cookie() {
      return [...[...jar].map(([name, value]) => `${name}=${value}`), ...extra].join("; ");
    },
    set cookie(line: string) {
      writes.push(line);
      if (refuse) {
        return;
      }
      const [pair = "", ...attributes] = line.split("; ");
      const [name = "", value = ""] = pair.split("=");
      if (attributes.includes("Max-Age=0")) {
        jar.delete(name);
      } else {
        jar.set(name, value);
      }
    },
  });
  return { jar, extra, writes };
}

/** The module as a freshly loaded page sees it: nothing in memory. */
async function loadPage() {
  vi.resetModules();
  return import("./portal-session");
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("portal session record", () => {
  it("uses the __Host- prefix with Path=/ on HTTPS, and no candidate field", async () => {
    const { jar, writes } = stubBrowser();
    const page = await loadPage();
    page.recordPortalSession(RECORD);

    expect(writes[0]).toContain("__Host-veytor_portal_org=");
    expect(writes[0]).toContain("Path=/");
    expect(writes[0]).not.toContain("Domain");
    expect(writes[0]).toContain("Secure");
    expect(writes[0]).toContain("SameSite=Strict");
    expect([...jar.values()].join()).not.toMatch(/email|full_name|candidate/i);
    expect((await loadPage()).readPortalSessionRecord()).toEqual(RECORD);
  });

  it("falls back to a bare name under /privacy on plain HTTP", async () => {
    const { jar, writes } = stubBrowser({ protocol: "http:" });
    const page = await loadPage();
    page.recordPortalSession(RECORD);

    expect([...jar.keys()]).toEqual(["veytor_portal_org"]);
    expect(writes[0]).toContain("Path=/privacy");
    expect(writes[0]).not.toContain("Secure");
  });

  it("keeps the record of this tab when the browser refuses the cookie", async () => {
    stubBrowser({ refuse: true });
    const page = await loadPage();
    page.recordPortalSession(RECORD);

    expect(page.readPortalSessionRecord()).toEqual(RECORD);
    expect(page.isRecordedForAddress("ACME", CONTROLLER)).toBe(true);
    // A reload loses it: no record, no session for the address.
    expect((await loadPage()).readPortalSessionRecord()).toBeNull();
  });

  it("never reads a stale record when a refused write leaves another organization's cookie", async () => {
    const { jar } = stubBrowser();
    const first = await loadPage();
    first.recordPortalSession({ ...RECORD, organizationSlug: "other", organizationName: "Other" });
    // The next write is refused: the cookie of the earlier session stays.
    vi.stubGlobal("document", {
      get cookie() {
        return [...jar].map(([name, value]) => `${name}=${value}`).join("; ");
      },
      set cookie(_line: string) {},
    });
    first.recordPortalSession(RECORD);

    expect(first.readPortalSessionRecord()).toEqual(RECORD);
    expect(
      first.isRecordedForAddress("other", { organization_name: "Other", business_unit_name: RECORD.businessUnitName }),
    ).toBe(false);
  });

  it("reads more than one cookie of the name as no record", async () => {
    const { extra } = stubBrowser();
    const page = await loadPage();
    page.recordPortalSession(RECORD);
    extra.push(
      `__Host-veytor_portal_org=${encodeURIComponent(JSON.stringify({ ...RECORD, organizationSlug: "evil" }))}`,
    );

    expect(page.readPortalSessionRecord()).toBeNull();
    expect(page.isRecordedForAddress("evil", CONTROLLER)).toBe(false);
  });

  it("forgets the record, and never reads a record the browser did not remove", async () => {
    const { jar } = stubBrowser();
    const page = await loadPage();
    page.recordPortalSession(RECORD);
    page.clearPortalSessionRecord();
    expect(page.readPortalSessionRecord()).toBeNull();
    expect(jar.size).toBe(0);

    page.recordPortalSession(RECORD);
    vi.stubGlobal("document", {
      get cookie() {
        return [...jar].map(([name, value]) => `${name}=${value}`).join("; ");
      },
      set cookie(_line: string) {},
    });
    page.clearPortalSessionRecord();
    expect(page.readPortalSessionRecord()).toBeNull();
  });

  it("matches the address and the controller, not either alone", async () => {
    stubBrowser();
    const page = await loadPage();
    page.recordPortalSession(RECORD);

    expect(page.isRecordedForAddress("acme", CONTROLLER)).toBe(true);
    expect(page.isRecordedForAddress("other", CONTROLLER)).toBe(false);
    expect(page.isRecordedForAddress("acme", { ...CONTROLLER, organization_name: "Other" })).toBe(false);
  });
});

it("rejects a stale overview after changing units or signing out", async () => {
  stubBrowser();
  const page = await loadPage();
  page.recordPortalSession(RECORD);
  expect(page.isRecordedForAddress("acme", CONTROLLER)).toBe(true);
  page.recordPortalSession({ ...RECORD, businessUnitName: "South" });
  expect(page.isRecordedForAddress("acme", CONTROLLER)).toBe(false);
  const current = { ...CONTROLLER, business_unit_name: "South" };
  expect(page.isRecordedForAddress("acme", current)).toBe(true);
  page.clearPortalSessionRecord();
  expect(page.isRecordedForAddress("acme", current)).toBe(false);
});

describe("portal session record of 1.0.0", () => {
  const stored = (slug: string) => encodeURIComponent(JSON.stringify({ ...RECORD, organizationSlug: slug }));

  it("is read, gives way to the new name, and is cleared with it", async () => {
    const { jar } = stubBrowser();
    jar.set("__Host-talvoro_portal_org", stored("old"));
    const page = await loadPage();
    expect(page.readPortalSessionRecord()?.organizationSlug).toBe("old");

    jar.set("__Host-veytor_portal_org", stored("new"));
    expect(page.readPortalSessionRecord()?.organizationSlug).toBe("new");

    page.clearPortalSessionRecord();
    expect([...jar.keys()]).toEqual([]);
    expect(page.readPortalSessionRecord()).toBeNull();
  });

  it("is cleared when a new sign-in is recorded", async () => {
    const { jar } = stubBrowser();
    jar.set("__Host-talvoro_portal_org", stored("old"));
    const page = await loadPage();

    page.recordPortalSession(RECORD);

    expect([...jar.keys()]).toEqual(["__Host-veytor_portal_org"]);
  });
});
