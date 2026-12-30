import {
  type Answer,
  type AnswerValue,
  assessmentApi,
  Refusal,
  type RunnerState,
  type Status,
  submitBody,
} from "./assessment-api";

const RECHECK = 20_000;
const DISPLAY = 30_000;
const GRACE = 30_000;
const SUBMIT_LIMIT = 10_000;
const STATUS_LIMIT = 5_000;
const now = () => performance.now();
type ClockSample = Pick<Status, "deadline_at" | "server_now">;
const cutoff = (sample: ClockSample, started: number) =>
  started + Date.parse(sample.deadline_at ?? "") - Date.parse(sample.server_now) + GRACE;
type Phase = "storage" | "loading" | "invalid" | "invited" | "started" | "pending" | "submitted" | "timed_out";
type Save = "saving" | "saved" | "failed";
export type View = {
  phase: Phase;
  state?: RunnerState;
  seconds?: number;
  announcement?: number;
  saves?: Record<string, Save>;
  noticeChanged?: boolean;
  unavailable?: boolean;
  starting?: boolean;
};
const retryDelay = (error: unknown) => (error instanceof Refusal && error.delay ? error.delay : 1000);

/** One instance owns one visible interval. A closed instance can never publish or dispatch again. */
export class Runner {
  view: View = { phase: "loading" };
  private readonly api;
  private readonly interval = new AbortController();
  private display = new AbortController();
  private readTimer?: ReturnType<typeof setTimeout>;
  private expiryTimer?: ReturnType<typeof setTimeout>;
  private tick?: ReturnType<typeof setTimeout>;
  private authorizedUntil = 0;
  private deadline = Infinity;
  private cutoff = Infinity;
  private readNumber = 0;
  private applied = 0;
  private starting = false;
  private attemptDeadline?: string;
  private readonly saving = new Set<string>();
  private readonly revisions = new Map<string, number>();
  private readonly saves = new Map<string, Save>();
  private pending?: { body: string; expires: number };
  private payloadTimer?: ReturnType<typeof setTimeout>;
  private recoveryTimer?: ReturnType<typeof setTimeout>;
  private operation?: AbortController;
  private responseTimer?: ReturnType<typeof setTimeout>;
  private readAfter = 0;
  private failures = 0;
  private readonly retries = new Map<string, ReturnType<typeof setTimeout>>();
  private readonly saveAfter = new Map<string, number>();

  constructor(
    token: string,
    private readonly visible: () => boolean,
    private readonly clear: () => void,
    private readonly publish: (view: View) => void,
  ) {
    this.api = assessmentApi(token);
  }
  private active() {
    return !this.interval.signal.aborted && this.visible();
  }
  private show(view: View) {
    this.view = view;
    this.publish(view);
  }
  open() {
    void this.read();
  }
  close() {
    this.interval.abort();
    this.display.abort();
    this.operation?.abort();
    clearTimeout(this.tick);
    clearTimeout(this.readTimer);
    clearTimeout(this.expiryTimer);
    clearTimeout(this.recoveryTimer);
    clearTimeout(this.responseTimer);
    this.dropPayload();
    this.clearEdits();
    this.saveAfter.clear();
    this.view = { phase: "loading" };
  }
  private clearEdits() {
    for (const timer of this.retries.values()) clearTimeout(timer);
    this.retries.clear();
    this.saving.clear();
    this.revisions.clear();
    this.saves.clear();
  }
  private backoff(error: unknown) {
    const delay = Math.min(1000 * 2 ** this.failures, 10000);
    this.failures++;
    return Math.max(delay, retryDelay(error));
  }
  private finish(phase: "invalid" | "submitted" | "timed_out") {
    this.close();
    if (phase === "invalid") this.clear();
    this.show({ phase });
  }
  private terminal(status: Status["status"]) {
    if (status === "submitted" || status === "timed_out") {
      this.finish(status);
      return true;
    }
    return false;
  }
  private invalid(error: unknown) {
    if (error instanceof Refusal && error.status === 401) {
      this.finish("invalid");
      return true;
    }
    return false;
  }
  private scheduleRead(at: number) {
    clearTimeout(this.readTimer);
    this.readTimer = setTimeout(() => void this.read(), Math.max(0, Math.max(at, this.readAfter) - now()));
  }
  private expire() {
    if (!this.active() || now() < this.authorizedUntil) return;
    this.display.abort();
    this.display = new AbortController();
    this.starting = false;
    clearTimeout(this.tick);
    clearTimeout(this.expiryTimer);
    this.clearEdits();
    this.authorizedUntil = 0;
    if (this.view.phase === "pending") return;
    this.show({ phase: "loading", unavailable: true });
    this.scheduleRead(now());
  }
  private authorized() {
    if (!this.active()) return false;
    if (now() >= this.authorizedUntil) {
      if (this.authorizedUntil) this.expire();
      return false;
    }
    return true;
  }
  private reading() {
    return this.active() && this.view.phase !== "pending";
  }
  private sample(value: ClockSample, sent: number) {
    if (!value.deadline_at || (this.attemptDeadline && this.attemptDeadline !== value.deadline_at)) {
      throw new Error("Inconsistent attempt deadline");
    }
    this.attemptDeadline = value.deadline_at;
    this.cutoff = Math.min(this.cutoff, cutoff(value, sent));
    if (this.pending) {
      this.pending.expires = Math.min(this.pending.expires, this.cutoff);
      this.armPayloadExpiry();
    }
  }
  private async read(start = false) {
    if (!this.reading()) return;
    if (this.authorizedUntil && !this.authorized()) return;
    if (now() < this.readAfter) {
      this.scheduleRead(this.readAfter);
      return;
    }
    const seen = this.view.state?.notice;
    const signal = this.display.signal;
    const index = ++this.readNumber;
    const sent = now();
    if (start) {
      this.starting = true;
      this.show({ ...this.view, starting: true });
    }
    try {
      const state = start && seen ? await this.api.start(seen, signal) : await this.api.read(signal);
      if (!this.active() || signal.aborted) return;
      if (this.authorizedUntil && !this.authorized()) return;
      if (state.status !== "invited") this.sample(state, sent);
      if (this.terminal(state.status)) return;
      if (this.view.phase === "pending") return;
      if (start) this.starting = false;
      if (index < this.applied && !start) return;
      if (now() < this.readAfter || index < this.applied || now() >= sent + DISPLAY) {
        if (start && this.view.phase === "invited") this.show({ ...this.view, unavailable: true, starting: false });
        this.scheduleRead(now());
        return;
      }
      if (state.status === "invited" && this.attemptDeadline) throw new Error("Attempt already started");
      this.applied = index;
      this.failures = 0;
      this.authorizedUntil = sent + DISPLAY;
      clearTimeout(this.expiryTimer);
      this.expiryTimer = setTimeout(() => this.expire(), this.authorizedUntil - now());
      this.scheduleRead(sent + RECHECK);
      if (state.status === "invited") {
        this.show({ phase: "invited", state, starting: this.starting, noticeChanged: this.view.noticeChanged });
        return;
      }
      if (state.status !== "started") return;
      const answers = { ...state.answers };
      for (const [id, value] of Object.entries(this.view.state?.answers ?? {})) {
        if (value.revision > (answers[id]?.revision ?? 0)) answers[id] = value;
        else if (answers[id]) this.saves.set(id, "saved");
      }
      for (const [id, value] of Object.entries(answers)) {
        this.revisions.set(id, Math.max(value.revision, this.revisions.get(id) ?? 0));
      }

      this.deadline = now() + Date.parse(state.deadline_at ?? "") - Date.parse(state.server_now);
      this.show({
        phase: "started",
        state: { ...state, answers },
        saves: Object.fromEntries(this.saves),
        seconds: this.view.seconds,
        announcement: this.view.announcement,
      });
      this.countdown();
      for (const [id, status] of this.saves) {
        if (status === "saving") this.sendLatest(id);
      }
    } catch (error) {
      if (!this.active() || signal.aborted || this.invalid(error)) return;
      if (start) this.starting = false;
      if (error instanceof Refusal && error.delay) {
        this.readAfter = Math.max(this.readAfter, now() + error.delay);
        if (this.view.phase === "pending") return;
      }
      if (this.authorizedUntil && !this.authorized()) return;
      if (this.view.phase === "pending") return;
      if (index < this.applied && !start) {
        if (now() < this.readAfter) this.scheduleRead(this.readAfter);
        return;
      }
      if (start && error instanceof Refusal && error.notice && this.view.phase === "invited" && this.view.state) {
        this.applied = ++this.readNumber;
        // The conflict retires older checks without renewing the display interval.
        this.scheduleRead(this.authorizedUntil - DISPLAY + RECHECK);
        this.show({
          ...this.view,
          starting: false,
          noticeChanged: true,
          state: { ...this.view.state, notice: error.notice },
        });
        return;
      }
      if (start && this.view.phase === "started") return;
      this.readAfter = Math.max(this.readAfter, now() + this.backoff(error));
      this.show({ ...this.view, starting: this.starting, unavailable: true });
      this.scheduleRead(this.readAfter);
    }
  }
  start() {
    if (
      this.authorized() &&
      this.view.phase === "invited" &&
      !this.starting &&
      !this.view.unavailable &&
      now() >= this.readAfter
    )
      void this.read(true);
  }
  private countdown() {
    clearTimeout(this.tick);
    if (!this.authorized() || this.view.phase !== "started") return;
    const remaining = this.deadline - now();
    if (remaining <= 0) {
      this.submit();
      return;
    }
    const seconds = Math.ceil(remaining / 1000);
    const previous = this.view.seconds ?? seconds + 1;
    const announcement =
      previous > 60 && seconds <= 60 ? 60 : previous > 300 && seconds <= 300 ? 300 : this.view.announcement;
    this.show({ ...this.view, seconds, announcement });
    this.tick = setTimeout(() => this.countdown(), remaining - (seconds - 1) * 1000);
  }
  private editable() {
    return (
      this.authorized() &&
      this.view.phase === "started" &&
      !this.view.unavailable &&
      now() >= this.readAfter &&
      now() < this.deadline
    );
  }
  edit(id: string, value: AnswerValue) {
    if (!this.editable() || !this.view.state) return;
    const revision = (this.revisions.get(id) ?? 0) + 1;
    this.revisions.set(id, revision);
    const answer: Answer = { ...value, revision };
    const answers = { ...this.view.state.answers, [id]: answer };
    this.show({ ...this.view, state: { ...this.view.state, answers } });
    this.mark(id, "saving");
    this.sendLatest(id);
  }
  retry(id: string) {
    const answer = this.view.state?.answers?.[id];
    if (answer && this.editable() && this.saves.get(id) === "failed") {
      this.mark(id, "saving");
      this.sendLatest(id);
    }
  }
  private mark(id: string, status: Save) {
    if (!this.authorized() || this.view.phase !== "started") return;
    this.saves.set(id, status);
    this.show({ ...this.view, saves: Object.fromEntries(this.saves) });
  }
  private sendLatest(id: string) {
    if (this.saving.has(id) || this.retries.has(id) || !this.editable()) return;
    const wait = (this.saveAfter.get(id) ?? 0) - now();
    if (wait > 0) {
      this.retries.set(
        id,
        setTimeout(() => {
          this.retries.delete(id);
          this.sendLatest(id);
        }, wait),
      );
      return;
    }
    this.saveAfter.delete(id);
    const answer = this.view.state?.answers?.[id];
    if (answer) void this.save(id, answer);
  }
  private async save(id: string, answer: Answer) {
    const signal = this.display.signal;
    this.saving.add(id);
    const sent = now();
    try {
      const result = await this.api.save(id, answer, signal);
      if (!this.active() || signal.aborted) return;
      this.sample(result, sent);
      if (!this.authorized() || this.revisions.get(id) !== answer.revision) return;
      if (result.revision > answer.revision) {
        this.revisions.set(id, result.revision);
        this.mark(id, "failed");
        this.scheduleRead(now());
      } else this.mark(id, result.revision === answer.revision ? "saved" : "failed");
    } catch (error) {
      if (!this.active() || signal.aborted || this.invalid(error)) return;
      if (error instanceof Refusal && (error.status === 429 || error.status === 503)) {
        if (this.view.phase === "started") this.saveAfter.set(id, now() + retryDelay(error));
        return;
      }
      if (!this.authorized() || this.view.phase !== "started") return;
      if (error instanceof Refusal && error.status === 409) {
        this.show({ ...this.view, unavailable: true });
        this.scheduleRead(now());
      } else if (this.revisions.get(id) === answer.revision) this.mark(id, "failed");
    } finally {
      if (!signal.aborted) {
        this.saving.delete(id);
        if (this.saves.get(id) === "saving") this.sendLatest(id);
      }
    }
  }
  submit() {
    if (!this.authorized() || this.view.phase !== "started" || !this.view.state) return;
    if (this.view.unavailable && now() < this.deadline) return;
    clearTimeout(this.tick);
    clearTimeout(this.readTimer);
    const body = submitBody(this.view.state.answers ?? {});
    const sent = now();
    this.pending = { body, expires: Math.min(sent + GRACE, this.cutoff) };
    this.show({ phase: "pending" });
    this.clearEdits();
    this.saveAfter.clear();
    this.failures = 0;
    this.armPayloadExpiry();
    void this.dispatch();
  }
  private dropPayload() {
    this.pending = undefined;
    clearTimeout(this.payloadTimer);
  }
  private armPayloadExpiry() {
    if (!this.pending) return;
    clearTimeout(this.payloadTimer);
    if (now() >= this.pending.expires) this.dropPayload();
    else this.payloadTimer = setTimeout(() => this.dropPayload(), this.pending.expires - now());
  }
  private recover(delay: number) {
    this.operation?.abort();
    clearTimeout(this.responseTimer);
    clearTimeout(this.recoveryTimer);
    this.readAfter = Math.max(this.readAfter, now() + delay);
    this.recoveryTimer = setTimeout(() => void this.dispatch(true), this.readAfter - now());
  }
  private async dispatch(check = false) {
    if (!this.active() || this.view.phase !== "pending") return;
    this.armPayloadExpiry();
    if (now() < this.readAfter) {
      this.recover(this.readAfter - now());
      return;
    }
    if (!check && !this.pending) {
      this.recover(0);
      return;
    }
    const operation = new AbortController();
    this.operation = operation;
    const limit = check ? STATUS_LIMIT : SUBMIT_LIMIT;
    const sent = now();
    const valid = () => this.active() && !operation.signal.aborted && this.operation === operation;
    this.responseTimer = setTimeout(() => {
      if (valid()) this.recover(1000);
    }, limit);
    try {
      const result = check
        ? await this.api.status(operation.signal)
        : await this.api.submit(this.pending?.body ?? "", operation.signal);
      if (!valid()) return;
      this.armPayloadExpiry();
      if (now() - sent >= limit) {
        this.recover(1000);
        return;
      }
      this.sample(result, sent);
      if (this.terminal(result.status)) return;
      if (!check || result.status !== "started" || !this.pending || sent < this.readAfter) {
        this.recover(1000);
        return;
      }
      this.failures = 0;

      // A status read grants one dispatch. Recheck both bounds at the actual send.
      clearTimeout(this.responseTimer);
      this.recoveryTimer = setTimeout(() => {
        if (!valid()) return;
        this.armPayloadExpiry();
        if (!this.pending || sent < this.readAfter || now() - sent >= STATUS_LIMIT || now() >= cutoff(result, sent)) {
          this.recover(1000);
        } else void this.dispatch();
      }, 0);
    } catch (error) {
      // A late refusal constrains future dispatches without interrupting the current operation.
      if (this.active() && this.view.phase === "pending" && error instanceof Refusal && error.delay) {
        this.readAfter = Math.max(this.readAfter, now() + error.delay);
      }
      if (!valid()) return;
      this.armPayloadExpiry();
      if (now() - sent >= limit) {
        this.recover(Math.max(1000, retryDelay(error)));
        return;
      }
      if (this.invalid(error)) return;
      if (error instanceof Refusal && error.status === 409) this.dropPayload();
      this.recover(this.backoff(error));
    }
  }
}
