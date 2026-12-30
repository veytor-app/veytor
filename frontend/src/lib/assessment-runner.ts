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
const cutoff = (sample: Status, started: number) =>
  started + Date.parse(sample.deadline_at ?? "") - Date.parse(sample.server_now) + GRACE;
type Phase = "loading" | "invalid" | "invited" | "started" | "pending" | "submitted" | "timed_out";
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
    this.view = { phase: "loading" };
  }
  private clearEdits() {
    for (const timer of this.retries.values()) clearTimeout(timer);
    this.retries.clear();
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
  private async read(start = false) {
    if (!this.reading()) return;
    const seen = this.view.state?.notice;
    const signal = this.display.signal;
    const index = ++this.readNumber;
    const sent = now();
    if (start) this.show({ ...this.view, starting: true });
    try {
      const state = start && seen ? await this.api.start(seen, signal) : await this.api.read(signal);
      if (!this.active() || signal.aborted) return;
      if (this.terminal(state.status)) return;
      if (this.view.phase === "pending" || index < this.applied) return;
      if (this.authorizedUntil && !this.authorized()) return;
      if (now() >= sent + DISPLAY) {
        this.scheduleRead(now());
        return;
      }
      this.applied = index;
      this.failures = 0;
      this.authorizedUntil = sent + DISPLAY;
      clearTimeout(this.expiryTimer);
      this.expiryTimer = setTimeout(() => this.expire(), this.authorizedUntil - now());
      this.scheduleRead(sent + RECHECK);
      if (state.status === "invited") {
        this.show({ phase: "invited", state });
        return;
      }
      if (state.status !== "started") return;
      const answers = { ...state.answers };
      for (const [id, value] of Object.entries(this.view.state?.answers ?? {})) {
        if (value.revision > (answers[id]?.revision ?? 0)) answers[id] = value;
      }
      for (const [id, value] of Object.entries(answers)) {
        this.revisions.set(id, Math.max(value.revision, this.revisions.get(id) ?? 0));
      }
      this.cutoff = Math.min(this.cutoff, cutoff(state, sent));
      this.deadline = now() + Date.parse(state.deadline_at ?? "") - Date.parse(state.server_now);
      this.show({
        phase: "started",
        state: { ...state, answers },
        saves: Object.fromEntries(this.saves),
        seconds: this.view.seconds,
        announcement: this.view.announcement,
      });
      this.countdown();
    } catch (error) {
      if (
        !this.active() ||
        signal.aborted ||
        this.invalid(error) ||
        this.view.phase === "pending" ||
        index < this.applied
      )
        return;
      const delay = this.backoff(error);
      this.readAfter = now() + delay;
      if (start && error instanceof Refusal && error.notice && this.view.state && this.authorized()) {
        this.show({
          ...this.view,
          starting: false,
          noticeChanged: true,
          state: { ...this.view.state, notice: error.notice },
        });
      } else {
        this.show({ ...this.view, starting: false, unavailable: true });
      }
      this.scheduleRead(this.readAfter);
    }
  }
  start() {
    if (this.authorized() && this.view.phase === "invited" && !this.view.starting && !this.view.unavailable)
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
    return this.authorized() && this.view.phase === "started" && !this.view.unavailable && now() < this.deadline;
  }
  edit(id: string, value: AnswerValue) {
    if (!this.editable() || !this.view.state) return;
    const revision = (this.revisions.get(id) ?? 0) + 1;
    this.revisions.set(id, revision);
    const answer: Answer = { ...value, revision };
    const answers = { ...this.view.state.answers, [id]: answer };
    this.show({ ...this.view, state: { ...this.view.state, answers } });
    void this.save(id, answer);
  }
  retry(id: string) {
    const answer = this.view.state?.answers?.[id];
    if (answer && this.editable() && this.saves.get(id) === "failed") void this.save(id, answer);
  }
  private async save(id: string, answer: Answer) {
    clearTimeout(this.retries.get(id));
    this.retries.delete(id);
    const signal = this.display.signal;
    const current = () => !signal.aborted && this.editable() && this.revisions.get(id) === answer.revision;
    const mark = (status: Save) => {
      this.saves.set(id, status);
      this.show({ ...this.view, saves: Object.fromEntries(this.saves) });
    };
    mark("saving");
    try {
      const result = await this.api.save(id, answer, signal);
      if (!current()) return;
      if (result.revision > answer.revision) {
        this.revisions.set(id, result.revision);
        mark("failed");
        this.scheduleRead(now());
      } else mark(result.revision === answer.revision ? "saved" : "failed");
    } catch (error) {
      if (!this.active() || signal.aborted || this.invalid(error) || !current()) return;
      if (error instanceof Refusal && error.status === 409) {
        this.show({ ...this.view, unavailable: true });
        this.scheduleRead(now());
      } else if (error instanceof Refusal && (error.status === 429 || error.status === 503)) {
        this.retries.set(
          id,
          setTimeout(() => {
            if (current()) void this.save(id, answer);
          }, retryDelay(error)),
        );
      } else mark("failed");
    }
  }
  submit() {
    if (!this.authorized() || this.view.phase !== "started" || !this.view.state) return;
    clearTimeout(this.tick);
    clearTimeout(this.readTimer);
    const body = submitBody(this.view.state.answers ?? {});
    const sent = now();
    this.pending = { body, expires: Math.min(sent + GRACE, this.cutoff) };
    this.show({ phase: "pending" });
    this.clearEdits();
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
    this.recoveryTimer = setTimeout(() => void this.dispatch(true), delay);
  }
  private async dispatch(check = false) {
    if (!this.active() || this.view.phase !== "pending") return;
    this.armPayloadExpiry();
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
      if (this.terminal(result.status)) return;
      if (!check || result.status !== "started" || !this.pending) {
        this.recover(1000);
        return;
      }
      this.failures = 0;
      this.pending.expires = Math.min(this.pending.expires, cutoff(result, sent));
      this.armPayloadExpiry();
      // A status read grants one dispatch. Recheck both bounds at the actual send.
      clearTimeout(this.responseTimer);
      this.recoveryTimer = setTimeout(() => {
        if (!valid()) return;
        this.armPayloadExpiry();
        if (!this.pending || now() - sent >= STATUS_LIMIT || now() >= cutoff(result, sent)) this.recover(1000);
        else void this.dispatch();
      }, 0);
    } catch (error) {
      if (!valid()) return;
      this.armPayloadExpiry();
      if (now() - sent >= limit) {
        this.recover(1000);
        return;
      }
      if (this.invalid(error)) return;
      if (error instanceof Refusal && error.status === 409) this.dropPayload();
      this.recover(this.backoff(error));
    }
  }
}
