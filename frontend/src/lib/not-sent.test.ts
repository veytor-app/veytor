import { onlineManager } from "@tanstack/react-query";

import { afterEach, describe, expect, it, vi } from "vitest";

import { assertOnline, isNotSent, NotSentError, onlineWrites } from "./not-sent";

afterEach(() => onlineManager.setOnline(true));

describe("assertOnline", () => {
  it("lets a write start online, also after an attempt with an unknown outcome", () => {
    expect(() => assertOnline()).not.toThrow();
    expect(() => assertOnline(new Error("lost"))).not.toThrow();
  });

  it("says offline that nothing was sent", () => {
    onlineManager.setOnline(false);
    expect(() => assertOnline()).toThrow(NotSentError);
    expect(isNotSent(new Error("lost"))).toBe(false);
  });

  it("keeps an earlier unknown outcome unknown", () => {
    onlineManager.setOnline(false);
    const lost = new Error("lost");
    expect(() => assertOnline(lost)).toThrow(lost);
  });
});

describe("onlineWrites", () => {
  const lost = new Error("lost");
  const refused = new Error("refused");
  const fail = (error: Error) => () => Promise.reject(error);
  const writes = () => onlineWrites((error) => error === lost);

  it("sends nothing offline", async () => {
    onlineManager.setOnline(false);
    const write = vi.fn(() => Promise.resolve());
    await expect(writes()(write)).rejects.toBeInstanceOf(NotSentError);
    expect(write).not.toHaveBeenCalled();
  });

  it("keeps a lost attempt unknown offline, until one succeeds", async () => {
    const attempt = writes();
    await expect(attempt(fail(lost))).rejects.toBe(lost);
    await expect(attempt(fail(refused))).rejects.toBe(refused);
    onlineManager.setOnline(false);
    await expect(attempt(() => Promise.resolve())).rejects.toBe(lost);
    onlineManager.setOnline(true);
    await attempt(() => Promise.resolve());
    onlineManager.setOnline(false);
    await expect(attempt(() => Promise.resolve())).rejects.toBeInstanceOf(NotSentError);
  });

  it("does not remember a refusal", async () => {
    const attempt = writes();
    await expect(attempt(fail(refused))).rejects.toBe(refused);
    onlineManager.setOnline(false);
    await expect(attempt(() => Promise.resolve())).rejects.toBeInstanceOf(NotSentError);
  });
});
