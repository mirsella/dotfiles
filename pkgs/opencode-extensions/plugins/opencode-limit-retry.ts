import { Plugin } from "@opencode/plugin";
import { Database } from "bun:sqlite";
import { execFile } from "node:child_process";
import { appendFileSync, existsSync, mkdirSync } from "node:fs";
import { link, mkdir, readdir, readFile, rename, rm, unlink, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { basename, join } from "node:path";
import { inspect, promisify } from "node:util";

const exec = promisify(execFile);
const stateDir = () => join(process.env.XDG_STATE_HOME || join(homedir(), ".local/state"), "opencode");

// T3 keeps nothing OpenCode prints. A limit adds only a few lines, so the file is never trimmed.
function log(message: string, error?: unknown) {
  const file = join(stateDir(), "limit-retry.log");
  try {
    mkdirSync(stateDir(), { recursive: true });
    appendFileSync(file, `${new Date().toISOString()} ${message}${error === undefined ? "" : `: ${inspect(error)}`}\n`);
  } catch (failure) {
    // A full disk must not stop a resume.
    console.error(`[limit-retry] Could not write ${file}`, failure, message, error);
  }
}

// Match the OpenCode TUI's upper bound for a plausible Retry-After.
const maxResetDelayMs = 45 * 24 * 60 * 60 * 1_000;
const resettableLimits = new Set([
  "provider.rate-limit",
  "provider.free-limit",
  "provider.go-limit",
  "provider.budget-limit",
  "provider.model-budget-limit",
]);

// The claude-agent driver fails a spent Claude plan as provider.quota, with the reset in retryAfterMs when Claude
// Code reported one, and Claude Code's own limit text. T3 shows the failed turn as usage-limited but cannot read
// the reset, so this plugin asks T3 to continue the thread then. An empty balance is quota too, answered with
// 402; it never resets.
const claudeUsageLimit = /You've hit your [^\n]*limit|Claude Code subscription limit reached/;
const sessionLimit = /\b(5[ -]?h(our)?s?|five[ -]?hours?|session)[ -]+(usage[ -]+)?limit\b/i;
const gatewayHome = () => process.env.HOME || homedir();
const gatewayEnabled = () => existsSync(join(gatewayHome(), ".cliproxy-rs/gateway.json"));

// CLIProxy may return just "Request rejected (429) · 5-hour limit exceeded."
// Keep the management key and the other accounts' data out of the plugin.
async function gatewayReset() {
  const child = Bun.spawn([join(gatewayHome(), ".nix-profile/bin/host-tools"), "cliproxy", "claude-reset"], {
    stdin: "ignore", stdout: "pipe", stderr: "pipe",
  });
  const [code, out, err] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
  const at = Number(out.trim()) * 1_000;
  const delay = at - Date.now();
  if (code !== 0 || !Number.isSafeInteger(at) || delay <= 0 || delay > 301 * 60_000) {
    throw new Error(`CLIProxy returned no current Claude session reset: ${(err || out).trim().slice(0, 500)}`);
  }
  log(`Missing Claude reset in the error; using CLIProxy's ${new Date(at).toISOString()}`);
  return at;
}
const resumeText = "Continue where you left off.";
const resumeGraceMs = 60_000;
// Give a T3 server that just started OpenCode time to settle before an overdue resume runs.
const minimumDelayMs = 30_000;
// Timers run on a clock that stops while the machine sleeps, so a long wait is checked against the wall
// clock at least this often.
const checkMs = 60_000;
// A resume that fails is retried this often, this many times, before it is dropped.
const retryMs = 5 * 60_000;
const maxAttempts = 12;
const cliTimeoutMs = 60_000;
// Finding the thread of a limited session is retried this many times, this often.
const lookupAttempts = 3;
const lookupRetryMs = 10_000;
// A reset Claude names that passed this recently means the limit outlasted it a little; it is retried in
// justPassedRetryMs rather than read as the same time tomorrow. Each retry that fails again is a failed turn
// in the thread, so they are spaced out.
const justPassedMs = 60 * 60_000;
const justPassedRetryMs = 15 * 60_000;
const months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

// One file per limited session, in a durable per-user directory, so a resume survives T3 and OpenCode
// restarts and reboots. `run` is the T3 run that hit the limit: the resume runs only while T3 still shows
// the thread failed on that run, so a thread continued any other way is never resumed twice.
type Pending = { thread: string; run: string; baseDir: string; resetAt: number; failedAt: number; attempts?: number };
type Arm = (sessionID: string, entry: Pending) => void;
// `queues` runs one session's tracking in order, so an older failure never overwrites a newer one.
type Shared = { tracked: Set<string>; instances: Set<Arm>; queues: Map<string, Promise<unknown>> };
const sharedKey = Symbol.for("local.opencode-limit-retry.resume.v3");
// An entry, or a claim or partial write of it by the OpenCode server `<pid>-<start time>`.
const sessionFile = /^(ses_\w+)\.json(?:\.(\d+-\d+)\.\w+\.(claim|tmp))?$/;

// A PID with its start time, which a later process cannot reuse.
async function processInfo(pid: number) {
  try {
    const [stat, cmdline] = await Promise.all([readFile(`/proc/${pid}/stat`, "utf8"), readFile(`/proc/${pid}/cmdline`, "utf8")]);
    // Fields after the parenthesized command name start at field 3: PPid is field 4, start time field 22.
    const fields = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
    return { id: `${pid}-${fields[19]}`, parent: Number(fields[1]), args: cmdline.split("\0").slice(0, -1) };
  } catch {
    return undefined;
  }
}

const isAlive = async (id: string) => (await processInfo(Number(id.split("-")[0])))?.id === id;

// A separately started OpenCode shares this config, but its sessions are not T3 threads. Only a server whose
// parent is T3's `t3 __process-launcher`, itself run by a live `t3 serve`, resumes threads, through that T3.
// The launcher outlives a crashed T3 server, and the next T3 server stops the orphaned OpenCode.
async function t3Server() {
  const runsT3 = ({ args }: { args: string[] }, command: string) => basename(args[0] ?? "") === "t3" && args.includes(command);
  const launcher = await processInfo(process.ppid);
  if (launcher === undefined || !runsT3(launcher, "__process-launcher")) return undefined;
  const t3 = await processInfo(launcher.parent);
  if (t3 === undefined || !runsT3(t3, "serve") || !t3.args[0].startsWith("/")) return undefined;
  // The CLI finds the server by its data directory: `--base-dir`, else T3CODE_HOME, else ~/.t3.
  const flag = t3.args.findIndex((arg) => arg === "--base-dir" || arg.startsWith("--base-dir="));
  const fromFlag = flag < 0 ? undefined : t3.args[flag].includes("=") ? t3.args[flag].slice("--base-dir=".length) : t3.args[flag + 1];
  const environ = fromFlag ? "" : await readFile(`/proc/${launcher.parent}/environ`, "utf8").catch(() => "");
  const baseDir = fromFlag || /(?:^|\0)T3CODE_HOME=([^\0]+)/.exec(environ)?.[1] || join(homedir(), ".t3");
  return { cli: t3.args[0], baseDir };
}

function readT3<T>(baseDir: string, read: (db: Database) => T) {
  const db = new Database(join(baseDir, "userdata/statev2.sqlite"), { readonly: true });
  try {
    // T3 writes the database meanwhile.
    db.run("PRAGMA busy_timeout = 5000");
    return read(db);
  } finally {
    db.close();
  }
}

// T3 keeps which OpenCode session backs which thread only in its own state database.
function threadOf(db: Database, sessionID: string) {
  const rows = db
    .query(
      "select distinct thread_id from orchestration_v2_projection_provider_threads where json_extract(payload_json, '$.nativeThreadRef.driver') = 'opencode' and json_extract(payload_json, '$.nativeThreadRef.nativeId') = ? and thread_id is not null",
    )
    .all(sessionID) as { thread_id: string }[];
  return rows.length === 1 ? rows[0].thread_id : undefined;
}

// `run` is the thread's active run, else its newest that started, and `status` that run's. A message queued behind a
// usage limit does not count: T3 starts it only once the limited thread is continued.
type ThreadState = { run: string | null; status: string | null; pending: number; archived: number; settled: number };

// Read from the database because `t3 thread show` pages through a failed thread's whole history to find its
// error: about 1,500 requests and a minute for a thread of 6,300 items.
function threadState(db: Database, thread: string) {
  const state = db
    .query(
      `select r.run_id as run, r.status as status,
        exists (select 1 from orchestration_v2_projection_runtime_requests q where q.thread_id = t.thread_id and q.status = 'pending') as pending,
        t.archived_at is not null or t.deleted_at is not null as archived,
        json_extract(t.payload_json, '$.settledOverride') is 'settled' as settled
      from orchestration_v2_projection_threads t
      left join orchestration_v2_projection_runs r on r.run_id = (
        select run_id from orchestration_v2_projection_runs
        where thread_id = t.thread_id
          and status <> 'queued'
          and not (status = 'cancelled' and json_extract(payload_json, '$.startedAt') is null)
        order by status in ('preparing', 'starting', 'running', 'waiting') desc, ordinal desc limit 1
      )
      where t.thread_id = ?`,
    )
    .get(thread) as ThreadState | null;
  if (state === null) throw new Error(`T3 has no thread ${thread}`);
  return state;
}

async function t3Cli(cli: string, baseDir: string, ...args: string[]) {
  // In its own process group, so a timeout also stops anything it started that would hold its output open.
  const child = Bun.spawn([cli, ...args, "--base-dir", baseDir], { env: process.env, stdin: "ignore", stdout: "pipe", stderr: "pipe", detached: true });
  // Something that left the group can still hold the output open, so the call gives up whether or not it ends.
  let timeout: Timer | undefined;
  const expired = new Promise<never>((_, reject) => {
    timeout = setTimeout(() => {
      try {
        process.kill(-child.pid, "SIGKILL");
      } catch {}
      reject(new Error(`t3 ${args.slice(0, 2).join(" ")} timed out after ${cliTimeoutMs} ms`));
    }, cliTimeoutMs);
  });
  const [out, err, code] = await Promise.race([
    Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]),
    expired,
  ]).finally(() => clearTimeout(timeout));
  if (code !== 0) throw new Error(`t3 ${args.slice(0, 2).join(" ")} exited with ${code}: ${(err || out).trim().slice(0, 500)}`);
  return out;
}

function validDelay(delay: number | undefined) {
  return delay !== undefined && delay > 0 && delay <= maxResetDelayMs ? delay : 0;
}

function zoneParts(zone: string, at: number) {
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone: zone,
    hourCycle: "h23",
    year: "numeric",
    month: "numeric",
    day: "numeric",
    hour: "numeric",
    minute: "numeric",
    second: "numeric",
  }).formatToParts(at);
  const part = (type: string) => Number(parts.find((entry) => entry.type === type)?.value);
  return { year: part("year"), month: part("month") - 1, day: part("day"), hour: part("hour"), minute: part("minute"), second: part("second") };
}

function zonedTime(zone: string, year: number, month: number, day: number, hour: number, minute: number) {
  const wall = Date.UTC(year, month, day, hour, minute);
  let at = wall;
  for (let i = 0; i < 2; i++) {
    const seen = zoneParts(zone, at);
    at = wall - (Date.UTC(seen.year, seen.month, seen.day, seen.hour, seen.minute, seen.second) - at);
  }
  return at;
}

function humanResetAt(message: string, now: number) {
  const human = /resets (?:([A-Za-z]{3})[a-z]* (\d{1,2}), )?(\d{1,2})(?::(\d\d))?\s*([ap]m) \(([^)]+)\)/i.exec(message);
  if (human === null) return undefined;
  const [, monthName, day, hour, minute, meridiem, zone] = human;
  try {
    const today = zoneParts(zone, now);
    const hour24 = (Number(hour) % 12) + (meridiem.toLowerCase() === "pm" ? 12 : 0);
    const month = monthName === undefined ? today.month : months.indexOf(monthName.toLowerCase());
    if (month < 0) return undefined;
    let at = zonedTime(zone, today.year, month, monthName === undefined ? today.day : Number(day), hour24, Number(minute ?? 0));
    // A time alone may name yesterday's reset when the limit outlasted it past midnight.
    const passed = monthName === undefined && at > now ? zonedTime(zone, today.year, month, today.day - 1, hour24, Number(minute ?? 0)) : at;
    if (passed <= now && now - passed < justPassedMs) return now + justPassedRetryMs;
    if (at <= now && monthName === undefined) at = zonedTime(zone, today.year, month, today.day + 1, hour24, Number(minute ?? 0));
    else if (at <= now) at = zonedTime(zone, today.year + 1, month, Number(day), hour24, Number(minute ?? 0));
    return at;
  } catch {
    return undefined;
  }
}

// The claude-agent driver runs in this process and writes "Resets at <toLocaleString>." in its locale and
// zone. Day and month order is ambiguous, so the parse counts only if it formats back to the same text.
function exactResetAt(message: string) {
  const text = /Resets at (.+?)\.?\s*$/.exec(message)?.[1];
  if (text === undefined) return undefined;
  const at = Date.parse(text);
  return new Date(at).toLocaleString(undefined, { timeZoneName: "short" }) === text ? at : undefined;
}

// The driver's retryAfterMs is exact. Without it, Claude Code's text writes "resets Dec 14, 9pm (Europe/Paris)"
// and usually adds the exact time as well.
function claudeResetAt(message: string, failedAt: number, retryAfterMs: number | undefined, now: number) {
  const at = validDelay(retryAfterMs) ? failedAt + retryAfterMs! : (humanResetAt(message, now) ?? exactResetAt(message));
  return at !== undefined && at > now && at <= now + maxResetDelayMs ? at : undefined;
}

export default Plugin.define({
  id: "local.opencode-limit-retry",
  async setup(ctx) {
    await ctx.session.hook("retry", (event) => {
      if (!resettableLimits.has(event.error.type)) return;
      // Console also sends an absolute reset in the error body, including in Google ErrorInfo.
      const resetsAt = /"resetsAt"\s*:\s*"([^"]+)"/.exec(event.error.response?.body ?? "")?.[1];
      const bodyDelay = resetsAt === undefined ? 0 : Date.parse(resetsAt) - Date.now();
      const delay = Math.max(validDelay(event.error.retryAfterMs), validDelay(bodyDelay));
      if (delay === 0) return;

      // Honor the reset time without shortening any backoff OpenCode already scheduled.
      event.decision = { retry: true, delay: Math.max(delay, event.decision.retry ? event.decision.delay : 0) };
    }, { providerID: "opencode" });

    const self = (await processInfo(process.pid))?.id;
    const home = await t3Server();
    if (home === undefined || self === undefined) return;

    const dir = join(stateDir(), "limit-resume");
    const path = (sessionID: string) => join(dir, `${sessionID}.json`);
    // OpenCode loads this plugin once per project instance, and every instance sees every session's events.
    const shared = ((globalThis as Record<symbol, Shared>)[sharedKey] ??= { tracked: new Set(), instances: new Set(), queues: new Map() });
    const timers = new Map<string, ReturnType<typeof setTimeout>>();
    const controller = new AbortController();
    const due = (entry: Pending) => entry.resetAt + resumeGraceMs <= Date.now();
    const unique = () => `${self}.${crypto.randomUUID().replaceAll("-", "")}`;

    // Written whole and renamed into place, so a reader never sees a partial entry.
    // Named after the entry, so the next server removes it if this one exits mid-write.
    const write = async (sessionID: string, file: string, entry: Pending) => {
      const temporary = `${path(sessionID)}.${unique()}.tmp`;
      await writeFile(temporary, JSON.stringify(entry, null, 2));
      await rename(temporary, file);
    };

    // Undefined once another instance took the file. A file no entry parses from is set aside once.
    const read = async (file: string) => {
      let text: string;
      try {
        text = await readFile(file, "utf8");
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code === "ENOENT") return undefined;
        throw error;
      }
      try {
        return JSON.parse(text) as Pending;
      } catch (error) {
        await rename(file, `${file}.corrupt`).then(
          () => log(`Set aside ${file}, which holds no resume`, error),
          (error) => {
            if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
          },
        );
        return undefined;
      }
    };

    const armAll = (sessionID: string, entry: Pending) => {
      for (const armIn of shared.instances) armIn(sessionID, entry);
    };

    // Puts a claimed entry back unless a newer failure has already saved one, and arms whichever is saved.
    const release = async (claim: string, sessionID: string) => {
      await link(claim, path(sessionID)).catch((error) => {
        if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error;
      });
      await unlink(claim);
      const entry = await read(path(sessionID));
      if (entry?.baseDir === home.baseDir) armAll(sessionID, entry);
    };

    const titleOf = async (sessionID: string) => {
      try {
        return readT3(home.baseDir, (db) => {
          const { title } = db
            .query("select json_extract(payload_json, '$.title') as title from orchestration_v2_projection_threads where thread_id = ?")
            .get(threadOf(db, sessionID) ?? null) as { title: string };
          return title;
        });
      } catch (error) {
        // The unreadable database can be why the resume was dropped. OpenCode's own title often differs from T3's.
        log(`Could not read T3's title for ${sessionID}; using OpenCode's`, error);
        return (await ctx.session.get({ sessionID })).title;
      }
    };

    // Nothing else will resume the thread, so the notification stays until it is closed.
    const drop = async (sessionID: string, message: string, error: unknown) => {
      log(message, error);
      try {
        const title = await titleOf(sessionID).catch((error) => {
          log(`Could not read OpenCode's title for ${sessionID}; using its ID`, error);
          return sessionID;
        });
        const reason = (error instanceof Error ? error.message : String(error)).split("\n")[0].slice(0, 200);
        await exec(
          "notify-send",
          [
            "--app-name=OpenCode",
            "--urgency=normal",
            // Plasma can minimize a resident notification with no timeout into its history.
            "--hint=boolean:resident:true",
            "--expire-time=0",
            `Thread not resumed: ${title}`,
            `It hit a Claude usage limit and will not continue by itself. Continue it in T3 Code. Details are in ${join(stateDir(), "limit-retry.log")}.\n${reason}`,
          ],
          { timeout: 5_000 },
        );
      } catch (error) {
        log(`Could not show a notification for ${sessionID}`, error);
      }
    };

    const resume = async (sessionID: string) => {
      timers.delete(sessionID);
      if (controller.signal.aborted) return;
      const t3 = await t3Server();
      const seen = await read(path(sessionID));
      // Another T3's entry, or any entry once T3 stopped running this server, stays as it is for its owner.
      if (seen === undefined || t3 === undefined || t3.baseDir !== seen.baseDir) return;
      // A newer failure replaced the entry this timer was armed for.
      if (!due(seen)) return arm(sessionID, seen);
      // Every instance of the server arms the entry; the one whose rename succeeds owns it.
      const claim = `${path(sessionID)}.${unique()}.claim`;
      try {
        await rename(path(sessionID), claim);
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code === "ENOENT") return;
        throw error;
      }
      const entry = await read(claim);
      if (entry === undefined) return;
      if (!due(entry) || entry.baseDir !== t3.baseDir) return release(claim, sessionID);
      let resumed: boolean;
      try {
        const thread = readT3(t3.baseDir, (db) => threadState(db, entry.thread));
        resumed =
          thread.status === "failed" &&
          thread.run === entry.run &&
          // T3 would take the message as the answer to a question the thread is waiting on.
          !thread.pending &&
          !thread.archived &&
          !thread.settled;
        // A send that timed out after T3 took it started a new run, so its retry finds the thread continued.
        if (resumed) await t3Cli(t3.cli, t3.baseDir, "thread", "send", entry.thread, resumeText);
      } catch (error) {
        const attempts = (entry.attempts ?? 0) + 1;
        if (attempts >= maxAttempts) {
          await unlink(claim);
          return drop(sessionID, `Dropped the resume for thread ${entry.thread} after ${attempts} failed attempts`, error);
        }
        try {
          // Retried as if the limit reset then.
          await write(sessionID, claim, { ...entry, attempts, resetAt: Math.max(entry.resetAt, Date.now() + retryMs - resumeGraceMs) });
          await release(claim, sessionID);
        } catch (failure) {
          // As on a full disk. Nothing tries again before OpenCode restarts.
          log(`Could not resume thread ${entry.thread}`, error);
          return drop(sessionID, `Could not save the next attempt for thread ${entry.thread}`, failure);
        }
        log(`Could not resume thread ${entry.thread}; retrying in ${retryMs / 60_000} minutes`, error);
        return;
      }
      await unlink(claim);
      log(
        resumed
          ? `Resumed thread ${entry.thread} after its Claude usage limit reset`
          : `Skipped resuming thread ${entry.thread}: it was continued, archived, settled or is waiting on a question`,
      );
    };

    const arm: Arm = (sessionID, entry) => {
      // A resume that awaited past this instance's dispose must not leave a timer behind.
      if (controller.signal.aborted) return;
      clearTimeout(timers.get(sessionID));
      const at = Math.max(entry.resetAt + resumeGraceMs, Date.now() + minimumDelayMs);
      const wait = () => {
        const left = at - Date.now();
        if (left > 0) return void timers.set(sessionID, setTimeout(wait, Math.min(left, checkMs)));
        resume(sessionID).catch((error) => log(`Could not resume ${sessionID}`, error));
      };
      wait();
    };

    // T3 may be busy writing its database; a lookup that keeps failing loses the resume.
    const lookup = async (baseDir: string, sessionID: string) => {
      for (let attempt = 1; ; attempt++) {
        try {
          return readT3(baseDir, (db) => {
            const thread = threadOf(db, sessionID);
            return thread === undefined ? undefined : { thread, run: threadState(db, thread).run };
          });
        } catch (error) {
          if (attempt === lookupAttempts) throw error;
          await new Promise((resolve) => setTimeout(resolve, lookupRetryMs));
        }
      }
    };

    const track = async (sessionID: string, error: { message: string; retryAfterMs?: number }, failedAt: number) => {
      const session = await ctx.session.get({ sessionID });
      // A subagent's failure belongs to its parent turn, which is resumed as a whole.
      if (session.parentID !== undefined) return;
      if (session.model?.providerID !== "claude-agent") return;
      const reported = claudeResetAt(error.message, failedAt, error.retryAfterMs, Date.now());
      const t3 = await t3Server();
      if (t3 === undefined) return;
      // T3 also runs OpenCode sessions of its own, such as for titles, that no thread shows.
      const found = await lookup(t3.baseDir, sessionID);
      if (found === undefined) return log(`No single T3 thread shows ${sessionID}; not resuming it`);
      if (reported === undefined && !(sessionLimit.test(error.message) && gatewayEnabled())) {
        throw new Error(`No usable reset time in Claude's usage-limit failure: ${error.message}`);
      }
      const { thread, run } = found;
      if (run === null) throw new Error(`thread ${thread} has no run`);
      const resetAt = reported ?? await gatewayReset();
      const entry = { thread, run, baseDir: t3.baseDir, resetAt, failedAt };
      await mkdir(dir, { recursive: true });
      await write(sessionID, path(sessionID), entry);
      // Any surviving instance can resume it if OpenCode disposes this one.
      armAll(sessionID, entry);
      log(`Will resume thread ${thread} after ${new Date(resetAt).toISOString()}`);
    };

    // Once per failure across instances, and one failure of a session at a time, so the newest is saved last.
    const trackOnce = (sessionID: string, error: { message: string; retryAfterMs?: number }, failedAt: number) => {
      const key = `${sessionID}:${failedAt}`;
      if (shared.tracked.has(key)) return;
      shared.tracked.add(key);
      const tracking = (shared.queues.get(sessionID) ?? Promise.resolve())
        .then(() => track(sessionID, error, failedAt))
        .catch((error) => drop(sessionID, `Could not schedule a resume for ${sessionID}`, error))
        .finally(() => {
          if (shared.queues.get(sessionID) === tracking) shared.queues.delete(sessionID);
        });
      shared.queues.set(sessionID, tracking);
    };

    shared.instances.add(arm);
    // Resumes saved before this load, by this or an earlier OpenCode server. Claims and partial writes of a
    // server that exited go back or away, and entries no T3 resumed within the longest reset expire.
    for (const name of await readdir(dir).catch(() => [])) {
      const [, sessionID, owner, kind] = sessionFile.exec(name) ?? [];
      if (sessionID === undefined) continue;
      const file = join(dir, name);
      try {
        if (owner !== undefined) {
          if (owner === self || (await isAlive(owner))) continue;
          if (kind === "claim") await release(file, sessionID);
          else await rm(file, { force: true });
          continue;
        }
        const entry = await read(file);
        if (entry === undefined) continue;
        if (entry.resetAt + maxResetDelayMs < Date.now()) {
          await rm(file, { force: true });
          log(`Dropped the resume for thread ${entry.thread}: it was due long ago`);
        } else if (entry.baseDir === home.baseDir) arm(sessionID, entry);
      } catch (error) {
        // Several instances clean up at once; the others find the file already gone.
        if ((error as NodeJS.ErrnoException).code !== "ENOENT") log(`Could not load ${name}`, error);
      }
    }

    // Older failures replayed by the subscription predate this plugin, or are already saved.
    const loadedAt = Date.now();
    void (async () => {
      for await (const event of ctx.event.subscribe({ signal: controller.signal })) {
        if (event.type !== "session.execution.failed" || event.created < loadedAt - minimumDelayMs) continue;
        const { error } = event.data;
        if (error.status === 402) continue;
        const gatewayLimit = (error.status === 429 || /\b429\b/.test(error.message)) && sessionLimit.test(error.message);
        if (error.type !== "provider.quota" && !claudeUsageLimit.test(error.message) && !gatewayLimit) continue;
        // Not awaited: a retried lookup would hold up every later event.
        trackOnce(event.data.sessionID, error, event.created);
      }
    })().catch((error) => {
      if (!controller.signal.aborted) log("Event subscription failed", error);
    });

    return () => {
      controller.abort();
      shared.instances.delete(arm);
      for (const timer of timers.values()) clearTimeout(timer);
      timers.clear();
    };
  },
});
