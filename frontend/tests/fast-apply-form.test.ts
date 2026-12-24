import { describe, expect, test } from "vitest";

import { ApiError, NETWORK_ERROR_TYPE } from "../src/lib/api-client";
import {
  type ApplicationForm,
  applicationInput,
  EMPTY_FIELDS,
  readShownText,
  resumeError,
  submitFailure,
  validateApplication,
} from "../src/lib/fast-apply";

const sha256 = "a".repeat(64);
const form: ApplicationForm = {
  job: { id: "job", title: "Designer", language: "en-US" },
  form_revision: "revision",
  knockout_questions: [{ id: "question", question: "Can you work here?" }],
  tax_id: null,
  privacy: {
    controller: { display_name: "Northstar", privacy_contact_email: null },
    privacy_notice: { pack: "generic", version: 2, sha256, text: "Notice." },
    purposes: [
      { purpose: "ai_scoring", notice: { version: 3, sha256, text: "AI." } },
      { purpose: "talent_pool", notice: { version: 4, sha256, text: "Pool." } },
    ],
  },
  files: { accepted: ["pdf", "docx", "jpeg", "png"], max_bytes: 8 },
};
const fields = {
  ...EMPTY_FIELDS,
  fullName: " Example Candidate ",
  email: "candidate@example.test",
  answers: { question: "yes" as const },
};
const resume = new File(["%PDF"], "resume.pdf", { type: "application/pdf" });

describe("the apply form's checks", () => {
  test("accept a complete email application", () => {
    expect(validateApplication(fields, resume, form)).toEqual({});
  });

  test("name each missing field, and ask for the contact key in use", () => {
    expect(validateApplication(EMPTY_FIELDS, null, form)).toEqual({
      full_name: "nameRequired",
      email: "emailRequired",
      resume: "resumeRequired",
      question: "answer",
    });
    expect(validateApplication({ ...fields, usePhone: true, email: "" }, resume, form)).toEqual({
      phone: "phoneRequired",
    });
  });

  test("check the resume by type and size, and take a camera file without an extension", () => {
    expect(resumeError(new File(["x"], "resume.txt", { type: "text/plain" }), 8)).toBe("resumeType");
    expect(resumeError(new File(["x".repeat(9)], "resume.pdf"), 8)).toBe("resumeSize");
    expect(resumeError(new File(["x"], "image", { type: "image/jpeg" }), 8)).toBeUndefined();
  });
});

describe("the application that is sent", () => {
  test("consents to nothing unless ticked, and records the notices shown", () => {
    const input = applicationInput(fields, form, "en-US", { ref: "code" });
    expect(input).toMatchObject({
      full_name: "Example Candidate",
      consents: [],
      privacy_notice: { version: 2, sha256 },
      knockout_answers: [{ question_id: "question", answer: "yes" }],
      referral_code: "code",
    });
    const ticked = applicationInput({ ...fields, consents: ["talent_pool"] }, form, "en-US", {});
    expect(ticked.consents).toEqual([{ purpose: "talent_pool", notice_version: 4, notice_sha256: sha256 }]);
  });

  test("names no email when the phone is the contact key", () => {
    const input = applicationInput(
      { ...fields, usePhone: true, phone: "11 99999-0000", phoneCountry: "BR" },
      form,
      "pt-BR",
      {},
    );
    expect(input.email).toBeUndefined();
    expect(input).toMatchObject({ phone: "11 99999-0000", phone_country_code: "BR" });
  });
});

describe("a refused application", () => {
  const problem = (status: number, type: string, errors?: ApiError["errors"]) =>
    new ApiError({ status, type: `urn:talvoro:problem:${type}`, title: type, errors });

  test("reloads the form when its questions or notices changed", () => {
    expect(submitFailure(problem(409, "form-changed")).reload).toBe("form-changed");
    expect(submitFailure(problem(409, "notice-changed")).reload).toBe("notice-changed");
  });

  test("puts server errors on their fields", () => {
    const failure = submitFailure(
      problem(422, "validation-failed", [
        { pointer: "/application/email", code: "contact.required", message: "" },
        { pointer: "/application/phone_country_code", code: "phone.country", message: "" },
      ]),
    );
    expect(failure.fields).toEqual({ email: "contactRequired", phone: "phone" });
    expect(submitFailure(problem(422, "unsupported-file")).fields).toEqual({ resume: "resumeType" });
  });

  test("says when to wait", () => {
    expect(submitFailure(problem(429, "rate-limited")).message).toBe("rateLimited");
    expect(submitFailure(problem(503, "service-unavailable")).message).toBe("unavailable");
  });
});

describe("what the applicant was shown", () => {
  const portuguese = "b".repeat(64);
  const inPortuguese: ApplicationForm = {
    ...form,
    privacy: {
      ...form.privacy,
      privacy_notice: { ...form.privacy.privacy_notice, sha256: portuguese },
      purposes: form.privacy.purposes.map(({ purpose, notice }) => ({
        purpose,
        notice: { ...notice, sha256: portuguese },
      })),
    },
  };
  const first = readShownText(null, form, "en-US").shown;
  const switched = readShownText(first, inPortuguese, "pt-BR");

  test("is unchanged by a language switch and back", () => {
    expect(switched).toMatchObject({ noticeChanged: false, questionsChanged: false });
    expect(readShownText(switched.shown, form, "en-US")).toMatchObject({ noticeChanged: false, isNew: false });
  });

  test("changed when a notice has a new version, or a new hash in the same language", () => {
    const newVersion = {
      ...inPortuguese,
      privacy: {
        ...inPortuguese.privacy,
        purposes: inPortuguese.privacy.purposes.map(({ purpose, notice }) => ({
          purpose,
          notice: { ...notice, version: 9 },
        })),
      },
    };
    const replaced = readShownText(first, newVersion, "pt-BR");
    expect(replaced.noticeChanged).toBe(true);
    const newHash = {
      ...form,
      privacy: { ...form.privacy, privacy_notice: { ...form.privacy.privacy_notice, sha256: portuguese } },
    };
    expect(readShownText(first, newHash, "en-US").noticeChanged).toBe(true);
  });

  test("tracks the question set by its revision", () => {
    expect(readShownText(first, { ...form, form_revision: "next" }, "en-US").questionsChanged).toBe(true);
  });
});

describe("a submission with no answer from the API", () => {
  const problem = (status: number, type = "about:blank") => new ApiError({ type, title: "Failed", status });

  test("has an unknown outcome", () => {
    for (const error of [problem(0, NETWORK_ERROR_TYPE), problem(502), problem(504)]) {
      expect(submitFailure(error).message).toBe("unknownOutcome");
    }
  });

  test("differs from a refusal the API answers", () => {
    expect(submitFailure(problem(503, "urn:talvoro:problem:service-unavailable")).message).toBe("unavailable");
  });
});
