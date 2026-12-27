// Closes pull requests from external authors while they are paused (CONTRIBUTING.md).
// Run by .github/workflows/restrict-external-prs.yml; tests in close-external-prs.test.cjs.
// It only reads and writes through the GitHub API: no code of a pull request is checked out or run.

// The account behind the workflow's GITHUB_TOKEN.
const BOT = "github-actions[bot]";
// Hidden in the notice, so a later run knows that the author already has it.
const MARKER = "<!-- veytor:external-pr-notice -->";

const NOTICE = [
  "Thanks for your interest in **Veytor**!",
  "",
  "For now, external pull requests are temporarily paused, also after 1.0, so that contributors do not lose time on code that still changes.",
  "",
  "We would love to hear your feedback, bug reports, or Country Pack compliance suggestions in **GitHub Discussions**. `CONTRIBUTING.md` will say when external contributions (with CLA) open.",
  "",
  MARKER,
].join("\n");

async function isTrusted({ github, repo, pull }) {
  const author = pull.user.login;
  // Dependabot's update PRs are ours (.github/dependabot.yml), but the permission API reports it as
  // "none", and a closed update PR makes Dependabot skip that version, so its login is exempt.
  if (author === "dependabot[bot]") return true;
  // Authors GitHub already reports as trusted. Private organization members can be reported with a
  // weaker association, so repository permission decides for everyone else.
  if (["OWNER", "MEMBER", "COLLABORATOR"].includes(pull.author_association)) return true;
  try {
    const { data } = await github.rest.repos.getCollaboratorPermissionLevel({
      ...repo,
      username: author,
    });
    // `permission` is the base access level: maintain reports as write, triage as read.
    return ["admin", "write"].includes(data.permission);
  } catch (error) {
    if (error.status === 404) return false;
    throw error;
  }
}

// What earlier runs and people already did: the workflow acts once per pull request.
async function history({ github, repo, pull }) {
  const params = { ...repo, issue_number: pull.number, per_page: 100 };
  const comments = await github.paginate(github.rest.issues.listComments, params);
  const events = await github.paginate(github.rest.issues.listEvents, params);
  const notice = comments.find(
    (comment) => comment.user?.login === BOT && comment.body?.includes(MARKER),
  );
  const reopened = events.some(({ event, actor, created_at }) => {
    // Still open after the workflow closed it: a maintainer reopened it.
    if (event === "closed" && actor?.login === BOT) return true;
    // The same after a run that stopped before the close, and someone else closed or reopened it.
    return (
      notice !== undefined &&
      (event === "closed" || event === "reopened") &&
      actor?.login !== pull.user.login &&
      created_at >= notice.created_at
    );
  });
  return { noticed: notice !== undefined, reopened };
}

module.exports = async function closeExternalPullRequests({ github, context, core, dryRun }) {
  const repo = context.repo;
  const pulls = await github.paginate(github.rest.pulls.list, {
    ...repo,
    state: "open",
    per_page: 100,
  });
  const failed = [];

  for (const pull of pulls) {
    const label = `#${pull.number} by ${pull.user.login}`;
    try {
      if (await isTrusted({ github, repo, pull })) continue;
      const { noticed, reopened } = await history({ github, repo, pull });
      if (reopened) {
        core.info(`${label}: reopened; leaving it open.`);
        continue;
      }
      if (dryRun) {
        core.info(`${label}: would ${noticed ? "close" : "post the notice and close"} (dry run).`);
        continue;
      }
      if (!noticed) {
        await github.rest.issues.createComment({ ...repo, issue_number: pull.number, body: NOTICE });
      }
      await github.rest.pulls.update({ ...repo, pull_number: pull.number, state: "closed" });
      core.info(`${label}: closed.`);
    } catch (error) {
      // The other pull requests still get their turn; the run fails at the end.
      core.error(`${label}: ${error.message}`);
      failed.push(pull.number);
    }
  }

  core.info(`Checked ${pulls.length} open pull request(s).`);
  if (failed.length > 0) {
    core.setFailed(`Failed for pull request(s): ${failed.join(", ")}`);
  }
};
