import { expect, test } from "vitest";

import { recordedRequestBody, withdrawalBody } from "./recorded-request";

const seen = { phone: "+12025550111", phone_revision: 7 };
const receipt = { received_on: "2026-01-20", received_via: "phone_call", identity_checked: true };

function request() {
  const form = new FormData();
  form.set("received_on", receipt.received_on);
  form.set("received_via", receipt.received_via);
  form.set("kind", "human_review");
  form.set("ai_audit_entry_id", "evaluation");
  form.set("identity_checked", "on");
  form.set("phone_checked", "on");
  return form;
}

test("both records require an explicit identity check independent of phone possession", () => {
  const form = request();
  form.delete("identity_checked");
  expect(withdrawalBody(form)).toBeNull();
  expect(recordedRequestBody(form, seen)).toBeNull();
});

test("withdrawal includes only receipt and identity, even with request fields present", () => {
  expect(withdrawalBody(request())).toStrictEqual(receipt);
});

test("a checked phone uses the displayed revision and requires a phone", () => {
  const form = request();
  expect(recordedRequestBody(form, seen)).toStrictEqual({
    ...receipt,
    kind: "human_review",
    ai_audit_entry_id: "evaluation",
    phone_checked: true,
    phone_revision: 7,
  });
  expect(recordedRequestBody(form, { ...seen, phone: null })).toBeNull();
});

test.each(["export", "erasure", "dispute"])("%s excludes prior evaluation and unchecked phone", (kind) => {
  const form = request();
  form.set("kind", kind);
  form.set("message", "  Details  ");
  form.delete("phone_checked");
  expect(recordedRequestBody(form, seen)).toStrictEqual({ ...receipt, kind, message: "Details" });
});
