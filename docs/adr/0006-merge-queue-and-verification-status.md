---
status: proposed
---

# A merge queue for `main`: how the verification status reaches the merged result

Today a pull request must be up to date with `main` before it can merge. Every merge makes every other approved PR stale, and each stale PR needs a merge of `main`, a full local gate, a re-run of its journeys, new CI, a new verification status and a new human approval. A GitHub merge queue removes the "up to date" rule: GitHub builds a temporary commit for "the queue's base plus this PR", runs the required checks on it, and merges only if they pass.

The hard part is the required status `veytor/agent-verified`. It is posted on the exact PR head that was reviewed, graded and verified. In a queue the required checks are evaluated on the **merge-group commit**, a new SHA that nobody verified. Either the status is carried to that commit, or the queue never merges anything. Carrying it blindly would let unverified content merge.

This ADR decides whether to adopt the queue, how the status is carried, and what the queue changes in the verification model. It changes nothing live: the ruleset and the workflows stay as they are until the rollout below. Every claim in "Sandbox results" was run in a public sandbox repository with the same ruleset shape and stub CI jobs (sandbox runs on 2026-12-03).

## Decision

### 1. Adopt the queue, with one PR per merge group

- The `main` ruleset gets the `merge_queue` rule: merge method **squash**, minimum and maximum group size **1**, build concurrency **1**, grouping "all green", and a check timeout of **120 minutes** (it must exceed the slowest required job with margin; the sandbox used 3 minutes).
- One PR per group means a group commit maps to exactly one PR head. The queue squashes, so a group commit has exactly one parent, the queue's base. Both facts are checked by the carry job.
- The ruleset keeps its required approvals, the code-owner review, the dismissal of stale approvals and every required check. It drops only "require branches to be up to date".
- A person with the right to merge enqueues the PR (the "merge when ready" action in GitHub). The queue replaces auto-merge for `main`.
- Raising the concurrency or the group size is a later decision. It needs its own sandbox cases, because a group would then contain several PR heads.

### 2. Two statuses: the bot's attestation, and a gate only GitHub Actions can create

A ruleset can pin a required status context to a source (the GitHub Actions app, `integration_id` 15368). The sandbox showed that this works for commit statuses too: a status from any other source is refused with "was not set by the expected GitHub app". Without the pin, any holder of a token with the `statuses` permission can satisfy the requirement, also on a merge-group commit (cases 3 and 6). So:

| Context | Posted by | On | Required by the ruleset |
| :--- | :--- | :--- | :--- |
| `veytor/agent-verified` | the verification bot, after the review, the grading and green CI (unchanged) | the PR head | no (after the rollout) |
| `veytor/agent-verified-gate` | GitHub Actions only | the PR head (mirror workflow) and the merge-group commit (carry workflow) | **yes, pinned to the GitHub Actions app** |

- **Mirror workflow** (`status` event). It runs from the default branch's definition, so a PR cannot change the version that runs for it. When `veytor/agent-verified` becomes `success` on a commit, it reads the latest status of that context, checks that its creator is the bot account and its state is `success`, and posts `veytor/agent-verified-gate` on the same commit. The PR can then enter the queue.
- **Carry workflow** (`merge_group` event, section 3). It posts `veytor/agent-verified-gate` on the merge-group commit only after its checks pass.
- The gate has one meaning on both commits: "this commit is an attested head, or a clean mechanical merge of one".
- Tooling that reads "the required checks are green" before a head is attested must read the gate too. A head attested by the bot gets its gate within seconds, so the tooling waits for it, and it never treats a gate it did not see as success.

### 3. The carry workflow

It runs only on `merge_group`, with `contents: read` and `statuses: write`. It checks out no merge-group content and runs no script from it. It reads git objects only.

1. Read `merge_group.head_sha`, `base_sha` and `head_ref`; each must match its exact pattern (40 lowercase hex characters, `refs/heads/gh-readonly-queue/main/pr-<n>-<40 hex>`). Take the PR number from the ref.
2. Read the PR through the API. It is open, targets `main`, and its head is `H` (40 hex).
3. `H` carries `veytor/agent-verified` with state `success` as its **latest** status, and the creator of that status is the bot account.
4. Fetch `H` (through `refs/pull/<n>/head`, and check it still equals `H`), the group commit and the base. The group commit has exactly one parent, the base. `git merge-tree --write-tree <base> <H>` succeeds without conflict, and its tree equals the tree of the group commit.
5. Only then post the gate on the group commit. On any failed check, post nothing and fail.

The sandbox version is the reference implementation (the sandbox run also posted the old context on the group commit, which the final design does not need); the live one lands with the workflow change in the rollout. Its core:

```yaml
name: Carry verification
on:
  merge_group:
permissions:
  contents: read
  statuses: write
env:
  EXPECTED_CREATOR: talvoro-bot
  CONTEXT: veytor/agent-verified
jobs:
  carry:
    name: Carry agent-verified
    runs-on: ubuntu-latest
    steps:
      # No checkout of the merge group and no script from it: only git objects are read.
      - name: Carry the status when the merge group is a mechanical merge of an attested head
        env:
          GH_TOKEN: ${{ github.token }}
          REPO: ${{ github.repository }}
          GROUP_HEAD: ${{ github.event.merge_group.head_sha }}
          GROUP_BASE: ${{ github.event.merge_group.base_sha }}
          GROUP_REF: ${{ github.event.merge_group.head_ref }}
        run: |
          set -euo pipefail
          fail() { echo "carry refused: $*" >&2; exit 1; }
          [[ "$GROUP_HEAD" =~ ^[0-9a-f]{40}$ ]] || fail "bad group head"
          [[ "$GROUP_BASE" =~ ^[0-9a-f]{40}$ ]] || fail "bad group base"
          [[ "$GROUP_REF" =~ ^refs/heads/gh-readonly-queue/main/pr-([0-9]+)-[0-9a-f]{40}$ ]] || fail "unexpected group ref"
          PR="${BASH_REMATCH[1]}"
          read -r STATE BASEREF HEADSHA < <(gh api "repos/$REPO/pulls/$PR" --jq '[.state,.base.ref,.head.sha]|@tsv')
          [ "$STATE" = open ] || fail "PR #$PR is not open"
          [ "$BASEREF" = main ] || fail "PR #$PR does not target main"
          [[ "$HEADSHA" =~ ^[0-9a-f]{40}$ ]] || fail "bad PR head"
          # The latest status of the context on the PR head, and who created it.
          LINE=$(gh api --paginate "repos/$REPO/commits/$HEADSHA/statuses?per_page=100" \
            --jq "[.[] | select(.context == \"$CONTEXT\")] | .[0] | [.state, .creator.login, .created_at] | @tsv")
          [ -n "$LINE" ] || fail "head $HEADSHA has no $CONTEXT status"
          IFS=$'\t' read -r SSTATE SCREATOR SCREATED <<<"$LINE"
          [ "$SSTATE" = success ] || fail "latest status on $HEADSHA is $SSTATE"
          [ "$SCREATOR" = "$EXPECTED_CREATOR" ] || fail "status on $HEADSHA was created by $SCREATOR"
          # Mechanical merge: same tree as git merge-tree, one parent = the queue base.
          git init -q .
          git remote add origin "https://x-access-token:${GH_TOKEN}@github.com/${REPO}.git"
          git fetch -q --no-tags origin "$GROUP_HEAD" "$GROUP_BASE" "+refs/pull/$PR/head:refs/remotes/pr/head"
          [ "$(git rev-parse refs/remotes/pr/head)" = "$HEADSHA" ] || fail "PR head moved while the job ran"
          PARENTS=$(git rev-list --parents -n 1 "$GROUP_HEAD")
          [ "$PARENTS" = "$GROUP_HEAD $GROUP_BASE" ] || fail "group commit is not a single-parent commit on the queue base"
          EXPECTED_TREE=$(git merge-tree --write-tree "$GROUP_BASE" "$HEADSHA") || fail "merge-tree reports a conflict"
          ACTUAL_TREE=$(git rev-parse "$GROUP_HEAD^{tree}")
          [ "$EXPECTED_TREE" = "$ACTUAL_TREE" ] || fail "group tree $ACTUAL_TREE differs from merge-tree $EXPECTED_TREE"
          gh api "repos/$REPO/statuses/$GROUP_HEAD" -f state=success -f context=veytor/agent-verified-gate \
            -f description="Carried from PR #$PR head ${HEADSHA:0:12}" >/dev/null
          echo "carried the gate from $HEADSHA to $GROUP_HEAD"
```

### 4. What the queue changes in the verification model

Today a head that only brings in `main` gets a review of the incoming `main` delta for semantic conflicts, the author's full local gate, an independent re-run of the PR's journeys, CI and a new attestation. With the queue the **merged result is judged by CI alone**, on the merge-group commit. The Board accepted that on 2026-12-03, on one condition: the browser journeys run as a required CI check first (the Playwright job). This ADR keeps the condition: **the queue is not enabled until that job is a required check**, and the workflow change below lands after it, one `ci.yml` change at a time.

Not changed: the review, the grading and the attestation of the PR head. A head still needs the engineer's gate, the review, the grading and green CI, as before. Only the "merge `main` into the head and verify again" loop goes away.

### 5. Holding a head that is queued

- To stop a queued head, **dequeue** it: the `dequeuePullRequest` GraphQL mutation with the bot's token works at once (case 9). The token of a workflow (`GITHUB_TOKEN`) cannot call it, even with `pull-requests: write`, so the carry job cannot dequeue a PR it refuses. A refused PR waits in the queue until the check timeout (or until someone dequeues it) and, with concurrency 1, holds back the PRs behind it. A refusal means misuse (a forged status or a moved head), so it is rare, and the monitor that watches the PR dequeues it.
- The hold procedure for a head that already carries the status changes: "disarm auto-merge" becomes "dequeue the PR, then read back that the entry is gone". If the PR already merged, it is a missed hold, as today.
- A queued PR's branch refuses pushes ("a pull request for this branch has been added to a merge queue"). So a head cannot move while it is queued: the status, the approval and the group stay consistent, and a fix needs a dequeue first (case 11).

### 6. A known gap: a PR that changes the carry workflow

For a `merge_group` event GitHub runs the workflow definition of the merge-group commit, which contains the PR's own changes. A PR that rewrites the carry workflow runs its rewritten version for its own group, and it merged with no attestation in the sandbox (case 10). The mirror workflow is not exposed to this: it runs from the default branch.

The control that remains is the human one the repository already has: `.github/` is a `CODEOWNERS` path, so every such PR needs a code-owner approval, and the verification process names it for human review. The queue adds no new unreviewed path: the same PR could already carry a workflow that posts a status on its own head. A "required workflows" rule would close the gap by running the carry workflow from a pinned reference outside the PR. The repository-level ruleset refused it in the sandbox (HTTP 422), so it is not available to us now. If an organization-level ruleset offers it, a follow-up ADR can adopt it.

### 7. Rollout and rollback

The order is **workflows first, ruleset second**, one change at a time, each reviewed by a code owner (all are `.github/` or ruleset changes):

1. The Playwright job (ticket B) is merged and has been green for ten consecutive runs. It is added to the required checks and to the tooling's list of required checks.
2. A PR to `ci.yml` and `.github/workflows/`:
   - adds `merge_group:` to the `ci.yml` triggers, with a concurrency group that never cancels a merge-group run;
   - makes the `Detect code changes` job work on `merge_group` (it diffs `merge_group.base_sha..head_sha`; a docs-only group skips the four required jobs as a PR does, and a filter that fails still runs them);
   - adds the mirror and carry workflows.

   Nothing changes for PRs yet.
3. The tooling that reads the required checks learns the gate context (maintainers).
4. A repository admin changes the ruleset: add `veytor/agent-verified-gate` pinned to the GitHub Actions app next to `veytor/agent-verified`, and check on one PR that the mirror posts it.
5. A repository admin adds the `merge_queue` rule, removes "require branches to be up to date", and removes `veytor/agent-verified` from the required checks. Enqueue one low-risk PR and watch its group.
6. The process documents change: no sync of an approved PR with `main`, no carry-over loop, and the new hold procedure of section 5.

**Rollback:** remove the `merge_queue` rule, restore "require branches to be up to date" and the requirement of `veytor/agent-verified`, in that order. The workflows may stay: they do nothing without a queue (the mirror only adds a status).

## Sandbox results

All eleven cases ran in a public sandbox repository (`merge-queue-sandbox`). Its ruleset: squash, group size 1, concurrency 1, one required approval where a case needs it, stale approvals dismissed on push; two stub CI jobs. "PAT" is the bot's token. The unpinned runs used the single context `veytor/agent-verified`.

| # | Case | Result |
| :-- | :-- | :-- |
| 1 | Attested PR, clean merge, CI green on the group | The carry posted the status on the group commit and the PR merged (about 90 seconds). |
| 2 | Head not attested | The PR could not enter the queue: `Required status check "veytor/agent-verified" is expected`. |
| 3 | Status on the head posted by a workflow token | **Unpinned:** the PR entered the queue, because the context was satisfied by any source; the carry refused (`status … was created by github-actions[bot]`) and the entry waited for its timeout. **Pinned (section 2):** the same head is refused at enqueue unless the status comes from the app; a PR workflow can still post the gate itself, and the carry then refuses (no bot status on the head). |
| 4 | New commit pushed after attestation, then queued | The new head has no status; enqueue refused as in case 2. |
| 5 | PR conflicts with `main` | Enqueue refused: `Pull request has merge conflicts`. No group was built. |
| 6 | Status posted by hand on the group commit from another token | **Unpinned: it satisfied the requirement and the PR merged** although the carry had refused it. **Pinned to the GitHub Actions app: not accepted;** the entry stayed in `AWAITING_CHECKS`. This is why section 2 pins the gate. |
| 7 | CI red on the group (two files that break the build only together) | The group failed CI; the PR left the queue; `main` was unchanged. The carry passed: it checks provenance, CI checks behaviour. |
| 8 | Two attested PRs queued back to back | The second group was built on the first one's result (its base is the first squash commit), and each group ran its own carry against its own base. Both merged in order. |
| 9 | A hold while queued | `dequeuePullRequest` with the bot token removed the entry at once and the PR stayed open. `GITHUB_TOKEN` cannot dequeue (`Resource not accessible by integration`). Auto-merge is not the mechanism for a queue. |
| 10 | The carry workflow modified in a PR | The modified version ran for that PR's group and carried with no check; an unattested PR merged. The gap of section 6. |
| 11 | Stale-approval dismissal with the queue | An approval stays valid while the head is unchanged. A push after approval dismissed it (`REVIEW_REQUIRED`) and enqueue was refused. A queued branch refuses any push, so a head cannot change while queued. |

Not observed: GitHub removing an entry by itself when the check timeout passes (the sandbox entries were dequeued by hand; the timeout is documented behaviour). Not testable in the sandbox: our real CI durations, the Rust cache across merge-group refs, and the docs-only filter on `merge_group`. Step 2 of the rollout checks them on the first merge-group runs, before the ruleset changes.

## Consequences

- Positive: a merge to `main` no longer invalidates every other approved PR. The sync, the repeated gate and the repeated grading of a head that only brings in `main` disappear.
- The merged result is judged by CI alone. A semantic conflict that no required check catches reaches `main`. The Playwright required check narrows that gap for the UI; the Rust tests narrow it for the backend.
- The pin ties the gate to the GitHub Actions app. A change to how the repository runs workflows needs this ADR revisited.
- The carry workflow is part of the merge gate. It is a `CODEOWNERS` path and its changes need a human review (section 6).
- A refused carry can hold the queue until the timeout. Operations dequeue it.
