# Vendored: underway 0.2.0

This directory is the published crates.io package of [Underway](https://github.com/maxcountryman/underway), with the changes listed below. Its `LICENSE-MIT` and `LICENSE-APACHE` files are kept. The root `Cargo.toml` points Cargo at this copy through `[patch.crates-io]`; our crates still depend on `underway = "0.2"`.

| | |
| :--- | :--- |
| Upstream version | `underway` 0.2.0 |
| Source | `https://static.crates.io/crates/underway/underway-0.2.0.crate` |
| SHA-256 of the `.crate` (matches the crates.io index `cksum`) | `23fb5ddbfb7aa972b046337c7392bd6c6f6571381bb57fb60632a1bd5573bb03` |
| Upstream commit (`.cargo_vcs_info.json`) | `207999d3fd1d28bcf06b9222ef1659fa34cf4cef` |

## Local changes

One line in `Cargo.toml`, in `[dependencies.sqlx]`:

```diff
-    "runtime-tokio-rustls",
+    "runtime-tokio",
```

Two return type annotations make the borrow from `&self` explicit and resolve Rust's `mismatched_lifetime_syntaxes` warnings:

- `src/queue.rs` returns `Cow<'_, str>` from `InProgressTask::lock_key`.
- `src/scheduler.rs` returns `ZonedScheduleIterator<'_>` from `ZonedSchedule::iter`.

These annotations preserve the existing lifetime inference. The crate is excluded from the workspace, so `cargo fmt --all` and `cargo clippy --workspace` do not check it as a workspace member.

`src/job.rs` adds `Job::with_priority`, and `Job`'s `Task` implementation returns that priority (default `0`, as before). The webhook dispatch queue enqueues its delayed tasks behind the others with it.

`src/worker.rs` exposes `current_task_id()` through a Tokio task-local scoped to the execution future. The scheduler reuses its serialized job ID across firings. Privacy sweeps need the queue row ID to persist one cutoff per firing across retries without changing payloads.

`src/worker.rs` also holds the heartbeat of `Worker::process_next_task` in a guard that aborts it on drop. Upstream aborts it only on the straight path, so after a database error, a panic in the handler, or a drop of the processing future the heartbeat went on, and the task was not dequeued again while the process lived. `crates/ats-workers/tests/abandoned_tasks.rs` covers it. Keep this change until an upstream release stops the heartbeat on every exit.

`src/worker.rs` also stops retrying at once after an error. Upstream retries the processing loop and both `run_every` listeners (now one, see below) without a pause, so an error that comes back immediately spins: on a closed pool, which never yields, it takes the whole thread. Now a closed pool ends the worker (`run_every` lets running tasks finish and returns the error), and any other error pauses one second, doubling to thirty, until a success or a shutdown.

`src/worker.rs` listens for the shutdown and for task changes on one connection in `run_every` and tells them apart by channel. Upstream opens a listener for each, so every worker holds two idle connections, and 24 workers took the API process past PostgreSQL's usual `max_connections`. `crates/ats-workers/tests/shared_listener.rs` and `tests/connections.rs` cover it.

`src/scheduler.rs` also enqueues once when a run starts, holds the lock and finds a tick after the queue's last enqueue: upstream computes ticks from the current time, so a tick between two runs was lost. It also closes the lock's connection, instead of returning it to the pool, when a run ends or is dropped while it holds the lock. `crates/ats-workers/tests/scheduler_catch_up.rs` and `supervision.rs` cover both.

`InProgressTask::retry_after` (in `src/queue.rs`) stores the task's age plus the backoff in `delay`, by the database's `clock_timestamp()` and in seconds. Upstream stores the backoff alone, but `dequeue` counts `delay` from `created_at`, so a task older than its backoff was retried with no pause. The statement is a runtime `sqlx::query`, and its `.sqlx` file is gone. `crates/ats-workers/tests/retry_backoff.rs` covers it. The crate's own test of `retry_after`, which CI does not run, still expects the backoff alone.

`src/worker.rs` also joins finished processing tasks while `run_every` runs. Upstream joins them only at shutdown, so they stayed in memory until then, and a panic was logged only then, with its message. A task that panicked or was cancelled is now logged at once with a fixed text and the queue name, never the `JoinError`, which can hold personal data. `crates/ats-workers/tests/worker_tasks.rs` covers it.

`src/scheduler.rs` also keeps waiting for the same tick after an error of its shutdown listener (upstream goes on with the next one), and pauses before it reads the listener again, with the worker's backoff, reset by the next enqueued tick. When it takes over, a tick at most two seconds after the last enqueue counts as enqueued, so that a holder with a fast clock does not cause a second run. `crates/ats-workers/tests/scheduler_listener.rs` and `scheduler_catch_up.rs` cover them.

`Queue::enqueue_if_absent` (in `src/queue.rs`) and `Job::enqueue_if_absent_using` (in `src/job.rs`) enqueue under a per-call concurrency key and write nothing when a pending or running task holds it (ADR 0011 section 5). The upstream enqueue takes the key from the task and fails on a duplicate, which aborts the caller's transaction.

`Queue::enqueue_if_absent_multi` and `Job::enqueue_if_absent_multi_using` do the same for many tasks in one statement, each under its own key and job ID. The upstream `enqueue_multi` writes one key for all rows. `crates/ats-workers/tests/batch_enqueue.rs` covers it.

`Queue::enqueue_unless_unstarted_multi` and `Job::enqueue_unless_unstarted_multi_using` are that batch, and they also skip a task while a task of the queue that was never started (`pending`, `last_attempt_at` null) has the same key up to the first `:` (ADR 0011 section 5). The lookup needs our index `veytor_task_unstarted_key_idx` (`crates/ats-core/src/db.rs`), and compares its expression alone: a separate condition on the queue or the state would let PostgreSQL serve the probe from another index and walk the queue for each row. Its subquery ends with `offset 0`, which keeps PostgreSQL from turning it into a join: with stale statistics the join read every waiting task of the queue for each batch. Keep it. The batch statement runs unnamed (`persistent(false)`): a cached one can keep a general plan made while the table had a page or two, which reads the grown table for each row. Keep that too. `crates/ats-api/tests/job_match_settings/rescore_absorb.rs` covers what is written and skipped, and `crates/ats-workers/tests/batch_enqueue.rs` what is read.

`src/listener.rs` adds `SharedListener`, one connection that listens for the shutdown and for task changes for every worker and scheduler of a process. `Worker::set_shared_listener` and `Scheduler::set_shared_listener` attach to it; without it, both listen on their own connections as described above. A task change wakes only the workers of its queue. Each worker gets a counter, never a buffer, and starts one processing task for each change, up to its concurrency limit. After an error the listener reconnects with the worker's backoff and then wakes every worker once, because what was sent meanwhile is lost. It stops when the pool closes, which ends the workers, or when its last clone is dropped. `crates/ats-workers/tests/process_listener.rs` and `connections.rs` cover it.

## Why

`runtime-tokio-rustls` turns on SQLx's `tls-rustls-ring`, which uses the bundled `webpki-roots` certificate store. Cargo features only add up, so our crates cannot turn it off. With both that store and our `tls-rustls-ring-native-roots` on, SQLx trusts the bundled store as well as the operating system's roots. Veytor trusts only the operating system's roots, so TLS must come only from the SQLx features in the root `Cargo.toml`. This change also keeps `webpki-roots` (`CDLA-Permissive-2.0`) out of the dependency tree.

## Removal

Migrate the privacy workers to an equivalent per-task ID first, and check that the release counts a retry's backoff from the end of the failed attempt, stops the heartbeat on every exit, pauses after errors, ends on a closed pool, joins finished tasks while it runs and logs a failed one without its message, keeps a scheduled tick through a listener error, lets all workers and schedulers of a process share one listener that wakes only the worker of the changed queue, tolerates a clock skew at a takeover, and can enqueue without failing while a pending or running task holds the concurrency key (the use of `enqueue_if_absent` and, in one statement, `enqueue_if_absent_multi` and `enqueue_unless_unstarted_multi`). Delete this directory and the `[patch.crates-io]` entry when an Underway release lets the caller choose the SQLx TLS backend (for example, by not turning on a TLS feature itself). Check with `cargo tree -i webpki-roots --all-features`, which must find nothing.

## Updating

Do not edit files here by hand. To move to a new version, unpack the new `.crate`, check its SHA-256 against the crates.io index, reapply the changes above if the new release still needs them, and update the table and change list.
