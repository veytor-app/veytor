import { describe, expect, it } from "vitest";

import { ApiError } from "./api-client";
import { uploadErrorKey } from "./resume-matching";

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
