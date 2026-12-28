import { expect, type Page, type Response } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";
import { LEGACY_STRINGS } from "../fixtures/legacy-strings";
import { apiBaseUrl } from "./api-base";
import { type AppLocale, bundleMatchers } from "./locale-bundles";

/** A response a test expects to fail, such as a 404 it provokes on purpose. */
export type ExpectedErrorResponse = { url: string | RegExp; status: number };

/** A same-origin or API response with an HTTP error status. */
export type ErrorResponse = { url: string; status: number };

/** A console error the page logged, with the URL of the resource it is about, if any. */
type ConsoleError = { text: string; url: string };

/** Chromium's console message for a resource that answered with an HTTP error status. */
const FAILED_RESOURCE = /^Failed to load resource: the server responded with a status of (\d{3})\b/;

/** Chromium's console message for a request that got no HTTP response at all, such as a dropped connection. */
const FAILED_TRANSPORT = /^Failed to load resource: net::ERR_[A-Z_]+$/;

/** Resource types the API client produces; documents, scripts, styles, fonts, and images are app assets. */
const API_RESOURCE_TYPES = new Set(["fetch", "xhr", "eventsource", "websocket"]);

/**
 * Collects console errors, page errors, requests, and error responses for the whole test (AC-G1,
 * AC-G5, AC-G6). Every same-origin or API response with status >= 400 is a failure unless the test
 * declared it with `expectErrorResponse` first. The browser logs such a response to the console
 * too; that one log line is a console error unless the response itself was declared.
 */
export class PageMonitor {
  private readonly consoleLog: ConsoleError[] = [];
  readonly pageErrors: string[] = [];
  readonly requests: string[] = [];
  readonly apiCalls: string[] = [];
  readonly errorResponses: ErrorResponse[] = [];
  private readonly expectedErrors: ExpectedErrorResponse[] = [];
  private readonly expectedFailures: string[] = [];
  private readonly inFlight = new Set<object>();
  /** For each of `apiCalls`, the business units of the user signed in when the page sent it. */
  private readonly apiCallUnits: ReadonlySet<string>[] = [];
  private userId: string | undefined;
  private units = new Set<string>();
  private idleWaiters: (() => void)[] = [];

  /**
   * @param appOrigin the origin the app is served from.
   * @param apiBase where the API client sends requests; by default resolved from `VITE_API_BASE_URL`.
   */
  constructor(
    page: Page,
    readonly appOrigin: string,
    readonly apiBase: string = apiBaseUrl(appOrigin),
  ) {
    page.on("console", (message) => {
      if (message.type() === "error") {
        this.consoleLog.push({ text: message.text(), url: message.location().url });
      }
    });
    page.on("pageerror", (error) => this.pageErrors.push(error.message));
    page.on("request", (request) => {
      this.requests.push(request.url());
      if (API_RESOURCE_TYPES.has(request.resourceType())) {
        this.apiCalls.push(request.url());
        this.apiCallUnits.push(this.units);
      }
      this.inFlight.add(request);
    });
    page.on("requestfinished", (request) => this.settle(request));
    page.on("requestfailed", (request) => this.settle(request));
    page.on("response", (response) => {
      // An SSE body stays open for the lifetime of the board. Audit its
      // response status as usual and settle the handshake when headers arrive.
      if (response.request().resourceType() === "eventsource") this.settle(response.request());
      if (response.status() === 200 && response.request().method() === "GET" && response.url() === this.sessionUrl()) {
        this.readUnits(response);
      }
      if (response.status() < 400) {
        return;
      }
      const url = response.url();
      if (new URL(url).origin === this.appOrigin || url.startsWith(this.apiBase)) {
        this.errorResponses.push({ url, status: response.status() });
      }
    });
  }

  /** Declares a same-origin or API error response this test provokes on purpose. */
  expectErrorResponse(expected: ExpectedErrorResponse): void {
    this.expectedErrors.push(expected);
  }

  /**
   * Declares a request to exactly `url` that this test makes fail on purpose with no HTTP response
   * (`route.abort`), so the browser's console line for it is not an error of the page.
   */
  expectFailedRequest(url: string): void {
    this.expectedFailures.push(url);
  }

  /**
   * Declares the `401` of `GET /v1/me` a route guard gets while the browser has no session: the
   * guard expects it and sends the user to sign-in (spec §11 S2, AC 4).
   */
  expectSignedOutSessionCheck(): void {
    this.expectErrorResponse({ url: this.sessionUrl(), status: 401 });
  }

  private isExpected({ url, status }: ErrorResponse): boolean {
    return this.expectedErrors.some(
      (expected) =>
        expected.status === status &&
        (typeof expected.url === "string" ? expected.url === url : expected.url.test(url)),
    );
  }

  /**
   * Console errors (AC-G1), except the browser's own log line for an error response the test
   * declared. Every other console error counts, also for a declared URL with another status.
   */
  get consoleErrors(): string[] {
    return this.consoleLog
      .filter(({ text, url }) => {
        if (FAILED_TRANSPORT.test(text) && this.expectedFailures.includes(url)) {
          return false;
        }
        const status = FAILED_RESOURCE.exec(text)?.[1];
        return status === undefined || !this.isExpected({ url, status: Number(status) });
      })
      .map(({ text }) => text);
  }

  /** Error responses no test declared. */
  unexpectedErrorResponses(): ErrorResponse[] {
    return this.errorResponses.filter((response) => !this.isExpected(response));
  }

  /** Fails the test on any undeclared same-origin or API response with status >= 400. */
  expectNoErrorResponses(): void {
    expect(this.unexpectedErrorResponses(), "same-origin or API responses with status >= 400").toEqual([]);
  }

  /** Waits for ordinary requests to finish and stream handshakes to settle. */
  idle(): Promise<void> {
    if (this.inFlight.size === 0) {
      return Promise.resolve();
    }
    return new Promise((resolve) => this.idleWaiters.push(resolve));
  }

  /** Requests to any origin other than the app's own (AC-G5). */
  foreignRequests(): string[] {
    return this.requests.filter((url) => {
      const { origin, protocol } = new URL(url);
      return protocol !== "data:" && protocol !== "blob:" && origin !== this.appOrigin;
    });
  }

  /**
   * Requests the page sent through `fetch`, XHR, or a socket to the API base (AC-G6). The resource
   * type tells them apart from asset loads, which share the origin root when the base is unset.
   */
  apiRequests(): string[] {
    return this.apiCalls.filter((url) => url.startsWith(this.apiBase));
  }

  /**
   * `apiRequests` below the API base, each with the business units its sender belongs to, by the
   * page's `GET /v1/me` answers.
   */
  apiRequestsWithUnits(): { url: string; path: string; units: ReadonlySet<string> }[] {
    return this.apiCalls.flatMap((url, index) => {
      const units = this.apiCallUnits[index];
      return units && url.startsWith(this.apiBase) ? [{ url, path: url.slice(this.apiBase.length), units }] : [];
    });
  }

  /** The URL of the app shell's readiness probe, `GET /readyz` on the API base. */
  readinessUrl(): string {
    return new URL("readyz", this.apiBase).toString();
  }

  /** The URL of the session check, `GET /v1/me` on the API base. */
  sessionUrl(): string {
    return new URL("v1/me", this.apiBase).toString();
  }

  /** The URL of the edition probe, `GET /v1/edition` on the API base: the sign-in page asks it to know whether to offer SSO. */
  editionUrl(): string {
    return new URL("v1/edition", this.apiBase).toString();
  }

  /** The URL of sign-in and sign-out, `/v1/auth/sessions` and `/v1/auth/sessions/current`. */
  signInUrl(): string {
    return new URL("v1/auth/sessions", this.apiBase).toString();
  }

  signOutUrl(): string {
    return new URL("v1/auth/sessions/current", this.apiBase).toString();
  }

  /**
   * Reads the user's business units from a `GET /v1/me` answer as it arrives: the browser drops
   * the body once the page navigates. `idle` waits for the read.
   */
  private readUnits(response: Response): void {
    const read = {};
    this.inFlight.add(read);
    response
      .json()
      .then(({ user, business_units }: components["schemas"]["Me"]) => {
        // An answer to an API key names no user.
        if (this.userId !== undefined && this.userId !== user?.id) {
          this.units = new Set();
        }
        this.userId = user?.id;
        for (const unit of business_units) {
          this.units.add(unit.id);
        }
      })
      // A body the browser already dropped adds no unit, so its reads stay undeclared.
      .catch(() => undefined)
      .finally(() => this.settle(read));
  }

  private settle(request: object): void {
    if (!this.inFlight.delete(request)) return;
    if (this.inFlight.size === 0) {
      const waiters = this.idleWaiters;
      this.idleWaiters = [];
      for (const resolve of waiters) {
        resolve();
      }
    }
  }
}

type PageStrings = { texts: string[]; attributes: string[]; title: string; meta: string[] };

/**
 * Visible text nodes plus user-facing attributes, as rendered right now. Text inside
 * `[data-user-content]` (a user's name, email, or organization, from the API) is not app copy and
 * is skipped; the contrast audit still checks it.
 */
export async function readPageStrings(page: Page): Promise<PageStrings> {
  return page.evaluate(() => {
    const texts: string[] = [];
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      const text = node.textContent?.trim() ?? "";
      const parent = node.parentElement;
      if (!text || !parent || parent.closest("script, style, noscript, [data-user-content]")) {
        continue;
      }
      if (parent.checkVisibility({ opacityProperty: true, visibilityProperty: true })) {
        texts.push(text);
      }
    }
    const attributes = [...document.body.querySelectorAll("[aria-label], [title], [placeholder], img[alt]")]
      .filter((element) => element.checkVisibility() && !element.closest("[data-user-content]"))
      .flatMap((element) =>
        ["aria-label", "title", "placeholder", "alt"].map((name) => element.getAttribute(name)?.trim() ?? ""),
      )
      .filter(Boolean);
    const meta = [...document.head.querySelectorAll("meta[content]")].map(
      (element) => element.getAttribute("content") ?? "",
    );
    return { texts, attributes, title: document.title, meta };
  });
}

const RAW_KEY = /^[a-z][a-zA-Z]*(?:\.[a-zA-Z0-9-]+)+$/;

/**
 * AC-G2, AC-G3, AC-G4: no template strings, no raw keys, and every string from the active bundle.
 * A page that shows text no bundle holds (step numbers, counts, format names) lists it in `literals`,
 * which each string must match whole.
 */
export async function expectLocalizedStrings(
  page: Page,
  locale: AppLocale,
  { literals }: { literals?: RegExp } = {},
): Promise<void> {
  const strings = await readPageStrings(page);
  const everything = [...strings.texts, ...strings.attributes, strings.title, ...strings.meta].join("\n").toLowerCase();

  const legacy = LEGACY_STRINGS.filter((entry) => everything.includes(entry.toLowerCase()));
  expect(legacy, "legacy template strings (AC-G2)").toEqual([]);

  const rawKeys = [...strings.texts, ...strings.attributes].filter((text) => RAW_KEY.test(text));
  expect(rawKeys, "raw i18n keys (AC-G3)").toEqual([]);

  const matchers = bundleMatchers(locale);
  const foreign = [...strings.texts, ...strings.attributes].filter(
    (text) => !literals?.test(text) && !matchers.some((matcher) => matcher.test(text)),
  );
  expect(foreign, `strings that are not in ${locale}.json (AC-G4)`).toEqual([]);
}

/**
 * Resolves once every finite CSS animation and transition in the document has finished, such as a
 * dialog's fade-in. `toBeVisible()` passes at the first frame, so an audit that reads opacity must
 * wait for this event first. Infinite animations (spinners) are left running.
 */
export async function animationsFinished(page: Page): Promise<void> {
  await page.evaluate(() =>
    Promise.all(
      document
        .getAnimations()
        .filter((animation) => animation.effect?.getComputedTiming().endTime !== Number.POSITIVE_INFINITY)
        .map((animation) => animation.finished.catch(() => undefined)),
    ).then(() => undefined),
  );
}

export type ContrastFailure = { text: string; ratio: number; required: number; color: string; background: string };

/**
 * WCAG 2.1 AA contrast audit (AC-G7): 4.5:1 for body text, 3:1 for large text and for icons.
 * Colors are resolved by painting them on a canvas, so any CSS color syntax and every
 * semi-transparent background layer are composited exactly as the browser does.
 */
export async function findContrastFailures(page: Page, scope = "body"): Promise<ContrastFailure[]> {
  // A colour that is still changing is not the colour a person reads.
  await animationsFinished(page);
  return page.evaluate((scope) => {
    const root = document.querySelector(scope);
    if (!root) throw new Error(`Contrast audit could not find ${scope}`);
    const canvas = document.createElement("canvas");
    canvas.width = 1;
    canvas.height = 1;
    const context = canvas.getContext("2d", { willReadFrequently: true });
    if (!context) {
      throw new Error("No 2D canvas context");
    }

    const pixel = (): [number, number, number] => {
      const [r = 0, g = 0, b = 0] = context.getImageData(0, 0, 1, 1).data;
      return [r, g, b];
    };

    const luminance = ([r, g, b]: [number, number, number]): number => {
      const channel = (value: number) => {
        const s = value / 255;
        return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
      };
      return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
    };

    const ancestry = (element: Element): Element[] => {
      const chain: Element[] = [];
      for (let current: Element | null = element; current; current = current.parentElement) {
        chain.unshift(current);
      }
      return chain;
    };

    const measure = (element: Element, required: number, text: string) => {
      context.globalAlpha = 1;
      context.fillStyle = "#ffffff";
      context.fillRect(0, 0, 1, 1);
      let opacity = 1;
      for (const layer of ancestry(element)) {
        const style = getComputedStyle(layer);
        opacity *= Number(style.opacity);
        context.globalAlpha = 1;
        context.fillStyle = style.backgroundColor;
        context.fillRect(0, 0, 1, 1);
      }
      const background = pixel();
      const color = getComputedStyle(element).color;
      context.globalAlpha = opacity;
      context.fillStyle = color;
      context.fillRect(0, 0, 1, 1);
      const foreground = pixel();
      const [lighter, darker] = [luminance(background), luminance(foreground)].sort((a, b) => b - a) as [
        number,
        number,
      ];
      const ratio = (lighter + 0.05) / (darker + 0.05);
      return ratio + 0.005 < required
        ? [{ text, ratio: Math.round(ratio * 100) / 100, required, color, background: `rgb(${background.join(" ")})` }]
        : [];
    };

    const isVisible = (element: Element) =>
      element.checkVisibility({ opacityProperty: true, visibilityProperty: true });

    const textFailures = [...root.querySelectorAll("*")].flatMap((element) => {
      const text = [...element.childNodes]
        .filter((node) => node.nodeType === Node.TEXT_NODE)
        .map((node) => node.textContent?.trim() ?? "")
        .join(" ")
        .trim();
      if (!text || element.closest("script, style, noscript, svg") || !isVisible(element)) {
        return [];
      }
      const style = getComputedStyle(element);
      const size = Number.parseFloat(style.fontSize);
      const large = size >= 24 || (size >= 18.66 && Number(style.fontWeight) >= 700);
      return measure(element, large ? 3 : 4.5, text);
    });

    const iconFailures = [...root.querySelectorAll("svg")]
      .filter((icon) => isVisible(icon))
      .flatMap((icon) =>
        measure(icon, 3, `icon in ${icon.parentElement?.getAttribute("data-testid") ?? icon.parentElement?.tagName}`),
      );

    return [...textFailures, ...iconFailures];
  }, scope);
}

/**
 * True when the focused element shows a ring or outline painted in `--ring`, as the token is where the
 * element is: the sidebar and other ink surfaces scope a lighter one.
 */
export async function focusRingUsesRingToken(page: Page): Promise<boolean> {
  return page.evaluate(() => {
    const element = document.activeElement;
    if (!element || element === document.body) {
      return false;
    }
    const style = getComputedStyle(element);
    const ring = style.getPropertyValue("--ring").trim();
    const candidates = [
      style.outlineStyle !== "none" && Number.parseFloat(style.outlineWidth) > 0 ? style.outlineColor : "",
      ...(style.boxShadow === "none"
        ? []
        : (style.boxShadow.match(/(?:rgba?|color|oklab|oklch|lab|lch)\([^)]*\)/g) ?? [])),
    ].filter(Boolean);

    const canvas = document.createElement("canvas");
    canvas.width = 1;
    canvas.height = 1;
    const context = canvas.getContext("2d", { willReadFrequently: true });
    if (!context) {
      return false;
    }
    const rgb = (color: string): number[] => {
      context.clearRect(0, 0, 1, 1);
      context.fillStyle = color;
      context.fillRect(0, 0, 1, 1);
      const [r = 0, g = 0, b = 0, a = 0] = context.getImageData(0, 0, 1, 1).data;
      return a === 0 ? [] : [r, g, b];
    };
    const expected = rgb(ring);
    return candidates.some((candidate) => {
      const actual = rgb(candidate);
      return (
        actual.length === 3 && actual.every((channel, index) => Math.abs(channel - (expected[index] ?? -999)) <= 3)
      );
    });
  });
}
