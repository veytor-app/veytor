/**
 * Reads the emails the API sent through the local Mailpit (`MAILPIT_HTTP_PORT`, loopback only).
 * A message is found by its recipient, which every scenario makes unique, never as "the latest
 * message", so scenarios running in parallel never read each other's mail. Waiting polls Mailpit's
 * search API until the message is there: no fixed delay.
 */
import { expect } from "@playwright/test";

type MailpitSummary = { ID: string; MessageID: string; Created: string };
type MailpitMessage = { ID: string; MessageID: string; Subject: string; Text: string };

/** The kinds of links the API emails, by the app path they open (spec §7.4, §7.5). */
export type EmailedLinkKind = "accept-invitation" | "reset-password";

function mailpitApi(path: string): string {
  const port = process.env.MAILPIT_HTTP_PORT;
  if (!port) {
    throw new Error("MAILPIT_HTTP_PORT is not set: start Mailpit on 127.0.0.1 and export it.");
  }
  return `http://127.0.0.1:${port}/api/v1/${path}`;
}

async function getJson<T>(path: string): Promise<T> {
  const response = await fetch(mailpitApi(path));
  if (!response.ok) {
    throw new Error(`Mailpit ${path} answered ${response.status}`);
  }
  return (await response.json()) as T;
}

/** Every message sent to `recipient`, newest first. */
async function messagesTo(recipient: string): Promise<MailpitSummary[]> {
  const query = encodeURIComponent(`to:"${recipient}"`);
  return (await getJson<{ messages: MailpitSummary[] }>(`search?query=${query}`)).messages;
}

/** Waits until `recipient` has received `count` messages, then returns them, newest first. */
export async function waitForMessages(recipient: string, count: number): Promise<MailpitSummary[]> {
  let messages: MailpitSummary[] = [];
  await expect
    .poll(
      async () => {
        messages = await messagesTo(recipient);
        return messages.length;
      },
      { message: `${count} email(s) to the test recipient`, timeout: 30_000 },
    )
    .toBeGreaterThanOrEqual(count);
  return messages;
}

/** The subject and plain text of every message to `recipient` whose subject is `subject`. */
export async function messagesWithSubject(
  recipient: string,
  subject: string,
): Promise<{ subject: string; text: string }[]> {
  const found: { subject: string; text: string }[] = [];
  for (const summary of await messagesTo(recipient)) {
    const message = await getJson<MailpitMessage>(`message/${summary.ID}`);
    if (message.Subject === subject) found.push({ subject: message.Subject, text: message.Text });
  }
  return found;
}

/** Waits until `recipient` has received a message with `subject`, then returns the newest one's text. */
export async function waitForSubject(recipient: string, subject: string): Promise<string> {
  let text = "";
  await expect
    .poll(
      async () => {
        const [newest] = await messagesWithSubject(recipient, subject);
        text = newest?.text ?? "";
        return newest !== undefined;
      },
      { message: `an email to the test recipient with the subject "${subject}"`, timeout: 60_000 },
    )
    .toBe(true);
  return text;
}

/** The number of messages `recipient` has received so far. */
export async function messageCount(recipient: string): Promise<number> {
  return (await messagesTo(recipient)).length;
}

/**
 * The link of the `count`-th email to `recipient` (the newest once there are `count`): the app URL
 * whose fragment carries the token.
 */
export async function emailedLink(recipient: string, kind: EmailedLinkKind, count = 1): Promise<URL> {
  return emailedLinkTo(recipient, `/auth/${kind}`, kind, count);
}

/** Count distinct invitations in delivery order. Privacy notices and retries can arrive between them. */
export async function emailedAssessmentLink(recipient: string, ordinal: number): Promise<URL> {
  const pattern = /https?:\/\/[^\s"<>]+\/assessments\/open#token=[A-Za-z0-9_-]+/g;
  let found: string | undefined;
  await expect
    .poll(
      async () => {
        const links = new Set<string>();
        const messages = await messagesTo(recipient);
        for (const summary of messages.reverse()) {
          const message = await getJson<MailpitMessage>(`message/${summary.ID}`);
          for (const match of message.Text.matchAll(pattern)) {
            links.add(match[0]);
            if (links.size === ordinal) {
              found = match[0];
              return true;
            }
          }
        }
        return false;
      },
      { message: `${ordinal} distinct assessment link(s) to the test recipient`, timeout: 30_000 },
    )
    .toBe(true);
  return checkedLink(found);
}

/** The offer link (`/offer/open#token=…`) of the `count`-th email to `recipient`. */
export async function emailedOfferLink(recipient: string, count: number): Promise<URL> {
  return emailedLinkTo(recipient, "/offer/open", "offer", count);
}

/** The booking link (`/schedule/open#token=…`, scheduling spec §7.5) of the `count`-th email to `recipient`. */
export async function emailedBookingLink(recipient: string, count: number): Promise<URL> {
  return emailedLinkTo(recipient, "/schedule/open", "booking", count);
}

/**
 * The privacy portal link (`/privacy/{organization_slug}/open#token=…`, consent spec §7.3) of the
 * `count`-th email to `recipient`. Creating a candidate sends the first one, with the privacy notice.
 */
export async function emailedPortalLink(recipient: string, organizationSlug: string, count = 1): Promise<URL> {
  return emailedLinkTo(recipient, `/privacy/${organizationSlug}/open`, "privacy portal", count);
}

/** The link of the application confirmation email that is the `count`-th to `recipient` (spec §7.6). */
export async function emailedConfirmationLink(recipient: string, organizationSlug: string, count = 1): Promise<URL> {
  return emailedLinkTo(recipient, `/privacy/${organizationSlug}/confirm`, "application confirmation", count);
}

/**
 * Polls until `recipient` has at least `count` messages and the newest one carries a link to
 * `path`. An earlier email to the same address (an invitation before a reset, a notice before a
 * requested link) is never read in place of a late one.
 */
async function emailedLinkTo(recipient: string, path: string, name: string, count: number): Promise<URL> {
  const escaped = path.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const pattern = new RegExp(`https?://[^\\s"<>]+${escaped}#token=[A-Za-z0-9_-]+`);
  let found: string | undefined;
  await expect
    .poll(
      async () => {
        const messages = await messagesTo(recipient);
        const newest = messages.length >= count ? messages[0] : undefined;
        if (!newest) {
          return false;
        }
        const message = await getJson<MailpitMessage>(`message/${newest.ID}`);
        found = pattern.exec(message.Text)?.[0];
        return found !== undefined;
      },
      { message: `the newest of ${count} email(s) to the test recipient has a ${name} link`, timeout: 30_000 },
    )
    .toBe(true);
  return checkedLink(found);
}

function checkedLink(found: string | undefined): URL {
  if (!found) throw new Error("Missing emailed link");
  const link = new URL(found);
  // The token travels only in the fragment, never in the path or the query string (spec §4).
  expect(link.search, "query string of the emailed link").toBe("");
  return link;
}

/** The token of an emailed link: what the page reads from the fragment. */
export function linkToken(link: URL): string {
  return new URLSearchParams(link.hash.slice(1)).get("token") ?? "";
}
