// An author's commits in a time window, across GitHub repos, from every branch.
// Usage: bun commits.ts AUTHOR SINCE UNTIL SCOPE...
//   SCOPE is a GitHub owner (every repo it owns that was pushed since SINCE) or OWNER/REPO.
// A repo cloned under ~/dev is fetched first, then read with git log --all, which also catches
// local branches and worktrees that were never pushed. A repo with no clone is read through the
// GitHub API, branch by branch. The window applies to the author date, and a commit copied by a
// rebase or cherry-pick is listed once. Prints "## OWNER/REPO (N) [source]" then
// "hash|Day HH:MM|subject", oldest first, and ends with the repos that had none and any fetch or API
// failure.
import { homedir } from "node:os";
import { exec, fail } from "./lib.ts";

const [author, since, until, ...scopes] = process.argv.slice(2);
if (!author || !since || !until || scopes.length === 0) {
  fail("usage: bun commits.ts AUTHOR SINCE UNTIL SCOPE...", 2);
}
const from = Date.parse(since);
const to = Date.parse(until);
if (Number.isNaN(from) || Number.isNaN(to)) {
  fail("SINCE and UNTIL must be dates");
}
const sinceUtc = new Date(from).toISOString();

const problems: Array<string> = [];
const stamp = new Intl.DateTimeFormat("en-GB", {
  weekday: "short",
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});
const day = (iso: string): string => {
  const parts = Object.fromEntries(stamp.formatToParts(new Date(iso)).map((p) => [p.type, p.value]));
  return `${parts.weekday} ${parts.hour}:${parts.minute}`;
};
const lines = (text: string): Array<string> => text.split("\n").filter(Boolean);

/** Lowercase OWNER/REPO of a GitHub remote URL, or "" for other hosts. */
const slugOf = (url: string): string =>
  /github\.com[:/](.+?)(?:\.git)?$/.exec(url.trim())?.[1]?.toLowerCase() ?? "";

async function clones(): Promise<Map<string, string>> {
  const home = homedir();
  const found = await exec(["find", `${home}/dev`, "-maxdepth", "3", "-name", ".git", "-type", "d"]);
  const dirs = lines(found.out).map((git) => git.replace(/\/\.git$/, ""));
  const remotes = await Promise.all(
    dirs.map((dir) => exec(["git", "-C", dir, "remote", "get-url", "origin"])),
  );
  const map = new Map<string, string>();
  dirs.forEach((dir, i) => {
    const slug = slugOf(remotes[i]?.out ?? "");
    if (slug && !map.has(slug)) {
      map.set(slug, dir);
    }
  });
  return map;
}

async function repos(): Promise<Array<string>> {
  const all: Array<string> = [];
  for (const scope of scopes) {
    if (scope.includes("/")) {
      all.push(scope);
      continue;
    }
    const listed = await exec([
      "gh",
      "repo",
      "list",
      scope,
      "--limit",
      "200",
      "--json",
      "nameWithOwner,pushedAt",
    ]);
    if (listed.code !== 0) {
      problems.push(`could not list ${scope} repos on GitHub: ${listed.err}`);
      continue;
    }
    const pushed: unknown = JSON.parse(listed.out);
    if (!Array.isArray(pushed)) {
      fail(`unexpected gh repo list output for ${scope}`);
    }
    for (const repo of pushed as Array<unknown>) {
      if (
        typeof repo === "object" &&
        repo !== null &&
        "nameWithOwner" in repo &&
        typeof repo.nameWithOwner === "string" &&
        "pushedAt" in repo &&
        typeof repo.pushedAt === "string" &&
        Date.parse(repo.pushedAt) >= from
      ) {
        all.push(repo.nameWithOwner);
      }
    }
  }
  return all;
}

async function fromClone(repo: string, dir: string): Promise<Array<string>> {
  const fetched = await exec(["git", "-C", dir, "fetch", "--all", "--prune", "--quiet"]);
  if (fetched.code !== 0) {
    problems.push(`fetch failed for ${repo}; the local copy may be behind`);
  }
  // --since filters on the commit date, which is never earlier than the author date.
  const log = await exec([
    "git",
    "-C",
    dir,
    "log",
    "--all",
    "--no-merges",
    `--author=${author}`,
    `--since=${sinceUtc}`,
    "--format=%h%x09%aI%x09%s",
  ]);
  if (log.code !== 0) {
    problems.push(`git log failed for ${repo}: ${log.err}`);
  }
  return lines(log.out);
}

async function fromApi(repo: string): Promise<Array<string>> {
  const branches = await exec(["gh", "api", `repos/${repo}/branches`, "--paginate", "-q", ".[].name"]);
  if (branches.code !== 0) {
    problems.push(`GitHub API failed for ${repo}: ${branches.err}`);
    return [];
  }
  const query = `.[] | select(.parents | length < 2) | [.sha[0:9], .commit.author.date, (.commit.message | split("\\n")[0])] | @tsv`;
  const perBranch = await Promise.all(
    lines(branches.out).map((branch) =>
      exec([
        "gh",
        "api",
        "--paginate",
        "-q",
        query,
        `repos/${repo}/commits?sha=${encodeURIComponent(branch)}&author=${author}&since=${sinceUtc}&per_page=100`,
      ]),
    ),
  );
  for (const result of perBranch) {
    if (result.code !== 0) {
      problems.push(`GitHub API failed for a ${repo} branch: ${result.err}`);
    }
  }
  return perBranch.flatMap((result) => lines(result.out));
}

/** In-window commits from "hash<TAB>author date<TAB>subject" lines, one per (date, subject), oldest first. */
function inWindow(entries: Array<string>): Array<string> {
  const unique = new Map<string, { sha: string; time: number; date: string; subject: string }>();
  for (const entry of entries) {
    const [sha = "", date = "", subject = ""] = entry.split("\t");
    const time = Date.parse(date);
    if (time >= from && time <= to) {
      unique.set(`${time}\t${subject}`, { sha, time, date, subject });
    }
  }
  return [...unique.values()]
    .toSorted((a, b) => a.time - b.time)
    .map((c) => `${c.sha}|${day(c.date)}|${c.subject}`);
}

const [cloned, targets] = await Promise.all([clones(), repos()]);
const results = await Promise.all(
  targets.map(async (repo) => {
    const dir = cloned.get(repo.toLowerCase());
    const commits = inWindow(dir ? await fromClone(repo, dir) : await fromApi(repo));
    return { repo, commits, source: dir ? `clone ${dir.replace(homedir(), "~")}` : "GitHub, not cloned" };
  }),
);
const quiet: Array<string> = [];
for (const { repo, commits, source } of results) {
  if (commits.length === 0) {
    quiet.push(repo);
  } else {
    console.log(`## ${repo} (${commits.length}) [${source}]\n${commits.join("\n")}\n`);
  }
}
if (quiet.length > 0) {
  console.log(`no commits: ${quiet.join(" ")}`);
}
for (const problem of problems) {
  console.log(`WARNING: ${problem}`);
}
