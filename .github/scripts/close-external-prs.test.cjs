// Run: node --test .github/scripts/close-external-prs.test.cjs
const assert = require("node:assert/strict");
const { readFileSync, readdirSync } = require("node:fs");
const { join } = require("node:path");
const { test } = require("node:test");
const closeExternalPullRequests = require("./close-external-prs.cjs");

const BOT = "github-actions[bot]";

const httpError = (status) => Object.assign(new Error(`HTTP ${status}`), { status });

const pull = (number, login = "outsider", extra = {}) => ({
  number,
  user: { login },
  author_association: "NONE",
  state: "open",
  comments: [],
  events: [],
  ...extra,
});

// A stubbed GitHub client that keeps state, so a second run sees what the first one wrote.
function fakeGitHub(pulls, { permissions = {}, failClose = false } = {}) {
  let clock = 0;
  const now = () => `2027-01-01T00:00:${String(clock++).padStart(2, "0")}Z`;
  const find = (number) => pulls.find((candidate) => candidate.number === number);
  const writes = [];
  const page = (items, { per_page = 30, page: index = 1 }) => ({
    data: items.slice((index - 1) * per_page, index * per_page),
  });
  const api = { failClose };
  const rest = {
    pulls: {
      list: async (params) =>
        page(
          pulls.filter((candidate) => candidate.state === "open"),
          params,
        ),
      update: async ({ pull_number, state }) => {
        if (api.failClose) throw httpError(502);
        writes.push(["close", pull_number]);
        find(pull_number).state = state;
        find(pull_number).events.push({ event: "closed", actor: { login: BOT }, created_at: now() });
      },
    },
    issues: {
      listComments: async (params) => page(find(params.issue_number).comments, params),
      listEvents: async (params) => page(find(params.issue_number).events, params),
      createComment: async ({ issue_number, body }) => {
        writes.push(["comment", issue_number]);
        find(issue_number).comments.push({ user: { login: BOT }, body, created_at: now() });
      },
    },
    repos: {
      getCollaboratorPermissionLevel: async ({ username }) => {
        const permission = permissions[username] ?? 404;
        if (typeof permission === "number") throw httpError(permission);
        return { data: { permission } };
      },
    },
  };
  const paginate = async (method, params) => {
    const all = [];
    for (let index = 1; ; index++) {
      const { data } = await method({ ...params, page: index });
      all.push(...data);
      if (data.length < params.per_page) return all;
    }
  };
  const reopen = (number, login) => {
    find(number).state = "open";
    find(number).events.push({ event: "reopened", actor: { login }, created_at: now() });
  };
  return Object.assign(api, { rest, paginate, writes, reopen, find, now });
}

async function run(github, { dryRun = false } = {}) {
  const log = [];
  let failure;
  const core = {
    info: (message) => log.push(message),
    error: (message) => log.push(message),
    setFailed: (message) => {
      failure = message;
    },
  };
  const context = { repo: { owner: "veytor-app", repo: "veytor" } };
  await closeExternalPullRequests({ github, context, core, dryRun });
  return { log, failure };
}

const notices = (github, number) => github.find(number).comments.length;

test("an external author gets one notice and is closed", async () => {
  const github = fakeGitHub([pull(1)], { permissions: { outsider: "read" } });
  await run(github);
  await run(github);
  assert.deepEqual(github.writes, [
    ["comment", 1],
    ["close", 1],
  ]);
  assert.match(github.find(1).comments[0].body, /external pull requests are temporarily paused/);
});

test("admin, write, trusted associations and Dependabot are kept", async () => {
  const github = fakeGitHub(
    [
      pull(1, "boss"),
      pull(2, "dev"),
      pull(3, "dependabot[bot]"),
      pull(4, "private-member", { author_association: "MEMBER" }),
    ],
    { permissions: { boss: "admin", dev: "write" } },
  );
  const { failure } = await run(github);
  assert.deepEqual(github.writes, []);
  assert.equal(failure, undefined);
});

test("a reopened pull request is left alone", async () => {
  const github = fakeGitHub([pull(1)]);
  await run(github);
  github.reopen(1, "maintainer");
  await run(github);
  assert.equal(github.find(1).state, "open");
  assert.equal(notices(github, 1), 1);
});

test("a run that stopped after the notice is finished without a second notice", async () => {
  const github = fakeGitHub([pull(1)]);
  github.failClose = true;
  const first = await run(github);
  assert.match(first.failure, /1/);
  github.failClose = false;
  await run(github);
  assert.equal(github.find(1).state, "closed");
  assert.equal(notices(github, 1), 1);
});

test("after a stopped run, an author's own close and reopen does not keep it open", async () => {
  const github = fakeGitHub([pull(1)]);
  github.failClose = true;
  await run(github);
  github.failClose = false;
  github.reopen(1, "outsider");
  await run(github);
  assert.equal(github.find(1).state, "closed");
});

test("after a stopped run, a maintainer's reopen keeps it open", async () => {
  const github = fakeGitHub([pull(1)]);
  github.failClose = true;
  await run(github);
  github.failClose = false;
  github.reopen(1, "maintainer");
  await run(github);
  assert.equal(github.find(1).state, "open");
});

test("a notice text copied by the author does not count as the notice", async () => {
  const github = fakeGitHub([pull(1)]);
  github.find(1).comments.push({
    user: { login: "outsider" },
    body: "<!-- veytor:external-pr-notice -->",
    created_at: github.now(),
  });
  await run(github);
  assert.deepEqual(github.writes, [
    ["comment", 1],
    ["close", 1],
  ]);
});

test("an API error other than 404 closes nothing for that author and fails the run", async () => {
  const github = fakeGitHub([pull(1, "unknown"), pull(2)], { permissions: { unknown: 500 } });
  const { failure } = await run(github);
  assert.deepEqual(github.writes, [
    ["comment", 2],
    ["close", 2],
  ]);
  assert.match(failure, /: 1$/);
});

test("every page of pull requests is handled", async () => {
  const github = fakeGitHub(Array.from({ length: 205 }, (_, index) => pull(index + 1)));
  await run(github);
  assert.equal(github.writes.filter(([kind]) => kind === "close").length, 205);
});

test("a dry run lists what it would close and writes nothing", async () => {
  const github = fakeGitHub([pull(7)]);
  const { log } = await run(github, { dryRun: true });
  assert.deepEqual(github.writes, []);
  assert.ok(log.some((line) => line.startsWith("#7 by outsider: would")));
});

test("no workflow uses pull_request_target", () => {
  const directory = join(__dirname, "..", "workflows");
  for (const file of readdirSync(directory)) {
    const source = readFileSync(join(directory, file), "utf8");
    assert.doesNotMatch(source, /^[^#\n]*pull_request_target/m, file);
  }
});
