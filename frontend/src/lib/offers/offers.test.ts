import { InfiniteQueryObserver, onlineManager, QueryClient, QueryObserver } from "@tanstack/react-query";

import { describe, expect, it, vi } from "vitest";

import { ApiError, apiClient, INVALID_RESPONSE_TYPE } from "@/lib/api-client";
import ptBR from "@/locales/pt-BR.json";

import {
  applicationOffersQuery,
  membersQuery,
  myApprovalsQuery,
  type Offer,
  runOfferAction,
  unitOffersQuery,
} from "./api";
import { offerErrorKey, offerErrorWait } from "./errors";
import { type OfferForm, offerBody, offerPatch } from "./form";
import { letterBlocks, missingTerms, previewLetter } from "./letter";

const form: OfferForm = {
  job_opening_id: "opening",
  contract_type: "clt",
  start_date: "",
  currency: "BRL",
  base_salary_cents: "0,29",
  sign_on_bonus_cents: "",
  variable_pay_target_cents: "1000.5",
  salary_period: "month",
  additional_terms: "",
  letter_body: "Hello",
  approver_user_ids: [],
  expires_in_days: "7",
};

describe("missingTerms", () => {
  const offer = {
    letter_body: "{{base_salary} and {additional_terms}",
    sign_on_bonus_cents: 0,
    variable_pay_target_cents: null,
    additional_terms: "Laptop",
  };

  it("names each required or set term the letter does not show; escaped braces show nothing", () => {
    expect(missingTerms(offer)).toEqual(["base_salary", "start_date", "sign_on_bonus"]);
  });
});

describe("the opening field's name", () => {
  it("is the word the options and errors use", () => {
    expect(ptBR.offers.opening.numbered).toContain(ptBR.offers.fields.job_opening_id);
  });
});

describe("offerBody", () => {
  it("converts major units exactly and clears empty values", () => {
    const result = offerBody(form);
    expect(result).toEqual({
      ok: true,
      body: expect.objectContaining({
        base_salary_cents: 29,
        sign_on_bonus_cents: null,
        variable_pay_target_cents: 100050,
        start_date: null,
        expires_in_days: 7,
      }),
    });
  });

  it("uses the currency exponent", () => {
    const result = offerBody({ ...form, currency: "JPY", variable_pay_target_cents: "" });
    expect(result).toEqual({ ok: false, errors: { base_salary_cents: "offers.editor.amount.too_many_decimals" } });
  });
});

describe("offerPatch", () => {
  const patch = (initial: Partial<OfferForm>, changes: Partial<OfferForm>) =>
    offerPatch({ ...form, ...initial }, { ...form, ...initial, ...changes });

  const money = {
    currency: "BRL",
    salary_period: "month",
    base_salary_cents: 29,
    sign_on_bonus_cents: null,
    variable_pay_target_cents: 100050,
  };

  it("leaves the default letter to the server when only a term changes", () => {
    expect(patch({}, { sign_on_bonus_cents: "500" })).toEqual({
      ok: true,
      body: { ...money, sign_on_bonus_cents: 50000 },
    });
  });

  it("sends the currency and period with any changed amount, and no money otherwise", () => {
    expect(patch({}, { base_salary_cents: "12000" })).toEqual({
      ok: true,
      body: { ...money, base_salary_cents: 1200000 },
    });
    expect(patch({}, { salary_period: "year" })).toEqual({ ok: true, body: { ...money, salary_period: "year" } });
    expect(patch({}, { additional_terms: "Remote" })).toEqual({ ok: true, body: { additional_terms: "Remote" } });
  });

  it("sends an edited letter", () => {
    expect(patch({}, { letter_body: "Hi" })).toEqual({ ok: true, body: { letter_body: "Hi" } });
  });

  it("sends an empty list when every approver is removed", () => {
    expect(patch({ approver_user_ids: ["a"] }, { approver_user_ids: [] })).toEqual({
      ok: true,
      body: { approver_user_ids: [] },
    });
  });

  it("converts the amounts again in another currency", () => {
    expect(patch({}, { currency: "USD" })).toEqual({
      ok: true,
      body: expect.objectContaining({ currency: "USD", base_salary_cents: 29 }),
    });
  });
});

describe("offerErrorKey", () => {
  it("names the wait after a rate limit or a busy server", () => {
    const refusal = (status: number, retryAfterSeconds?: number) =>
      new ApiError(
        { type: "about:blank", title: "Refused", status },
        retryAfterSeconds === undefined ? undefined : { retryAfterSeconds },
      );
    expect(offerErrorKey(refusal(429))).toBe("offers.errors.rateLimited");
    expect(offerErrorKey(refusal(503))).toBe("offers.errors.busy");
    expect(offerErrorWait(refusal(503, 5))).toEqual({ count: 5 });
    expect(offerErrorWait(refusal(429))).toEqual({ count: 60 });
  });

  it("does not call a lost commit a busy server", () => {
    const lost = new ApiError({ type: "urn:talvoro:problem:outcome-unknown", title: "Unknown", status: 503 });
    expect(offerErrorKey(lost)).toBe("offers.errors.outcomeUnknown");
  });

  const conflict = new ApiError({ type: "urn:talvoro:problem:offer-state-conflict", title: "Conflict", status: 409 });

  it("names the rejected stage only where nothing else can conflict", () => {
    expect(offerErrorKey(conflict, { rejectedStage: true })).toBe("offers.errors.applicationRejected");
    expect(offerErrorKey(conflict)).toBe("offers.errors.stateConflict");
  });
});

describe("letter preview", () => {
  it("fills known values, keeps missing placeholders, and unescapes braces", () => {
    expect(previewLetter("{{x}} {job_title} {start_date}", { job_title: "Engineer" })).toBe(
      "{x} Engineer {start_date}",
    );
  });

  it("splits paragraphs and lists", () => {
    expect(letterBlocks("Hi\nthere\n\n- one\n- two")).toEqual([
      { kind: "paragraph", text: "Hi\nthere" },
      { kind: "list", items: ["one", "two"] },
    ]);
  });
});

describe("an action without a response", () => {
  const unanswered = new ApiError({ type: "about:blank", title: "Network request failed", status: 0 });

  it("says for a send, resend or share that the outcome is not known", () => {
    expect(offerErrorKey(unanswered, { unanswered: true })).toBe("offers.errors.outcomeUnknown");
    expect(offerErrorKey(unanswered)).toBe("offers.errors.generic");
  });

  it.each([
    ["a timeout", "about:blank", 408],
    ["an unreadable answer", INVALID_RESPONSE_TYPE, 200],
    ["an untyped server error", "about:blank", 500],
    ["an untyped unavailable server", "about:blank", 503],
  ])("says the same after %s, only for those actions", (_, type, status) => {
    const error = new ApiError({ type, title: "Unknown", status });
    expect(offerErrorKey(error, { unanswered: true })).toBe("offers.errors.outcomeUnknown");
    expect(offerErrorKey(error)).toBe(status === 503 ? "offers.errors.busy" : "offers.errors.generic");
  });

  it("still calls a refusal that stored nothing a busy server, with its wait", () => {
    const busy = new ApiError(
      { type: "urn:talvoro:problem:service-unavailable", title: "Busy", status: 503 },
      { retryAfterSeconds: 5 },
    );
    expect(offerErrorKey(busy, { unanswered: true })).toBe("offers.errors.busy");
    expect(offerErrorWait(busy)).toEqual({ count: 5 });
  });
});

it.each(["send", "resend", "share"] as const)(
  "sends no %s while offline and never calls its outcome unknown",
  async (action) => {
    const post = vi.spyOn(apiClient, "POST").mockResolvedValue({} as never);
    onlineManager.setOnline(false);
    try {
      const error = await runOfferAction("unit", { id: "offer", revision: 1 } as Offer, { action }).catch((e) => e);
      expect(offerErrorKey(error, { unanswered: true })).toBe("offers.errors.generic");
      expect(post).not.toHaveBeenCalled();
    } finally {
      onlineManager.setOnline(true);
      post.mockRestore();
    }
  },
);

describe("the offer reads", () => {
  it.each([
    ["an application's offers", QueryObserver, applicationOffersQuery("unit", "application")],
    ["a unit's offers", InfiniteQueryObserver, unitOffersQuery("unit", undefined)],
    ["the approvals", InfiniteQueryObserver, myApprovalsQuery("user")],
    ["the members", QueryObserver, membersQuery("unit")],
  ])("marks %s read on reconnect as background, so it keeps no session alive", async (_name, Observer, options) => {
    const get = vi.spyOn(apiClient, "GET").mockResolvedValue({ items: [] } as never);
    const client = new QueryClient();
    client.mount();
    const stop = new (Observer as typeof QueryObserver)(client, { ...options, staleTime: 0 } as never).subscribe(
      () => {},
    );
    await vi.waitFor(() => expect(client.isFetching()).toBe(0));
    onlineManager.setOnline(false);
    onlineManager.setOnline(true);
    await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(2));
    const headers = get.mock.calls.map((call) => (call[1] as { headers?: unknown }).headers);
    expect(headers).toEqual([undefined, { "X-Talvoro-Background": "1" }]);
    stop();
    client.unmount();
    client.clear();
    get.mockRestore();
  });
});
