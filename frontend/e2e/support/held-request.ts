import type { Page } from "@playwright/test";

/** A promise and the function that settles it. */
function signal() {
  let resolve = () => {};
  const promise = new Promise<void>((done) => {
    resolve = done;
  });
  return { promise, resolve: () => resolve() };
}

/**
 * Sends the first matching request to the API, then keeps its answer from the page until
 * `release`. So the server has done the write while the page still waits.
 *
 * `redact` replaces members of the answer, so that a secret never reaches the page. `count` is the
 * number of matching requests the page sent.
 */
export async function holdRequest(
  page: Page,
  url: string | RegExp,
  matches: (body: string, method: string) => boolean,
  redact: Record<string, string> = {},
) {
  let sent = 0;
  const answered = signal();
  const released = signal();
  const delivered = signal();
  await page.route(url, async (route) => {
    const request = route.request();
    if (!matches(request.postData() ?? "", request.method())) {
      await route.fallback();
      return;
    }
    sent += 1;
    if (sent > 1) {
      await route.fallback();
      return;
    }
    const response = await route.fetch();
    answered.resolve();
    await released.promise;
    await route.fulfill(
      Object.keys(redact).length > 0 ? { response, json: { ...(await response.json()), ...redact } } : { response },
    );
    delivered.resolve();
  });
  return {
    answered: answered.promise,
    count: () => sent,
    release: async () => {
      released.resolve();
      await delivered.promise;
    },
  };
}
