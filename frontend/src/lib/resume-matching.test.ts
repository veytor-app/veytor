import { describe, expect, it } from "vitest";

import { ApiError } from "./api-client";
import { RESUME_MAX_BYTES, uploadErrorKey, uploadResume } from "./resume-matching";

const failure = (status: number, type = "about:blank") => new ApiError({ type, title: "Failed", status });

describe("uploadErrorKey", () => {
  it("names the unsupported file, the size limit, and the anonymized candidate", () => {
    expect(uploadErrorKey(failure(422, "urn:talvoro:problem:unsupported-file"))).toBe(
      "candidates.resume.upload.unsupported",
    );
    expect(uploadErrorKey(failure(413))).toBe("candidates.resume.upload.tooLarge");
    expect(uploadErrorKey(failure(410))).toBe("candidates.resume.upload.anonymized");
    expect(uploadErrorKey(failure(422, "urn:talvoro:problem:validation-failed"))).toBe(
      "candidates.resume.upload.failed",
    );
  });
});

describe("uploadResume", () => {
  it("refuses a file over the size limit before it is sent", async () => {
    const file = new File([new Uint8Array(RESUME_MAX_BYTES + 1)], "resume.pdf");
    const error = await uploadResume("unit", "candidate", file).catch((thrown: unknown) => thrown);
    expect(uploadErrorKey(error)).toBe("candidates.resume.upload.tooLarge");
  });
});
