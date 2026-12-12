import { Plugin } from "@opencode/plugin";
import { mkdir, readdir, readFile, rename, rm, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { basename, join } from "node:path";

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
// the reset, so this plugin resumes it instead. An empty balance is quota too, answered with 402; it never resets.
const claudeUsageLimit = /You've hit your [^\n]*limit|Claude Code subscription limit reached/;
const resumeText = "Continue where you left off.";
const resumeGraceMs = 60_000;
// Give T3 time to attach to the session after OpenCode starts before an overdue resume runs.
const minimumDelayMs = 30_000;
// Timers run on a clock that stops while the machine sleeps, so a long wait is checked against the wall
// clock at least this often.
const checkMs = 60_000;
const months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

// Pending resumes live in one file per OpenCode server, named by its process identity. `t3` identifies
// the T3 server that started it.
type Pending = { resetAt: number; failedAt: number; t3: string };
type Arm = (sessionID: string, entry: Pending) => void;
type Shared = { claims: Map<string, symbol>; lock: Promise<unknown>; instances: Set<Arm> };
const sharedKey = Symbol.for("local.opencode-limit-retry.resume.v2");

// A PID with its start time, which a later process cannot reuse.
async function processInfo(pid: number) {
  try {
    const [stat, cmdline] = await Promise.all([readFile(`/proc/${pid}/stat`, "utf8"), readFile(`/proc/${pid}/cmdline`, "utf8")]);
    // Fields after the parenthesized command name start at field 3: PPid is field 4, start time field 22.
    const fields = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
    return { id: `${pid}-${fields[19]}`, parent: Number(fields[1]), args: cmdline.split("\0") };
  } catch {
    return undefined;
  }
}

// A separately started OpenCode shares this config, but T3 would not see turns it runs. Only a server whose
// parent is T3's `t3 __process-launcher`, itself run by a live `t3 serve`, resumes sessions. The launcher outlives a
// crashed T3 server, and the next T3 server stops the orphaned OpenCode without attaching to it.
async function t3Server() {
  const runsT3 = ({ args }: { args: string[] }, command: string) => basename(args[0]) === "t3" && args.includes(command);
  const launcher = await processInfo(process.ppid);
  if (launcher === undefined || !runsT3(launcher, "__process-launcher")) return undefined;
  const t3 = await processInfo(launcher.parent);
  return t3 !== undefined && runsT3(t3, "serve") ? t3.id : undefined;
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

    const t3 = await t3Server();
    const self = (await processInfo(process.pid))?.id;
    if (t3 === undefined || self === undefined) return;

    // A per-user directory: a shared one like /tmp would let another user plant the files written here.
    const dir = process.env.XDG_RUNTIME_DIR
      ? join(process.env.XDG_RUNTIME_DIR, "opencode-limit-resume")
      : join(process.env.XDG_STATE_HOME || join(homedir(), ".local/state"), "opencode/limit-resume");
    const file = join(dir, `${self}.json`);
    // OpenCode loads this plugin once per project instance, and every instance sees every session's events.
    const shared = ((globalThis as Record<symbol, Shared>)[sharedKey] ??= {
      claims: new Map(),
      lock: Promise.resolve(),
      instances: new Set(),
    });
    const token = Symbol("instance");
    const timers = new Map<string, ReturnType<typeof setTimeout>>();
    const controller = new AbortController();

    const read = async (path = file): Promise<Record<string, Pending>> => {
      try {
        return JSON.parse(await readFile(path, "utf8"));
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code === "ENOENT") return {};
        throw error;
      }
    };

    // Only this server writes its file; the lock orders its plugin instances. `change` reports whether it
    // changed anything, and the file is written only then.
    const update = (change: (all: Record<string, Pending>) => boolean) => {
      const run = shared.lock.then(async () => {
        const all = await read();
        if (!change(all)) return false;
        await mkdir(dir, { recursive: true });
        await writeFile(`${file}.tmp`, JSON.stringify(all, null, 2));
        await rename(`${file}.tmp`, file);
        return true;
      });
      shared.lock = run.catch(() => {});
      return run;
    };

    const resume = async (sessionID: string, entry: Pending) => {
      timers.delete(sessionID);
      // Every instance arms the entry; the first one to remove it does the resume.
      const owned = await update((all) => {
        // An instance disposed while it waited for the lock leaves the resume to a live one.
        if (controller.signal.aborted || all[sessionID]?.failedAt !== entry.failedAt) return false;
        delete all[sessionID];
        return true;
      });
      if (!owned) return;
      if ((await t3Server()) !== entry.t3) {
        console.warn(`[limit-retry] Skipped resuming ${sessionID}: T3 no longer runs this OpenCode server`);
        return;
      }
      // A prompt sent after the failure already cancelled the entry. The session's outcome is no signal:
      // OpenCode can run an empty, "succeeded" turn right after the failure.
      if ((await ctx.session.get({ sessionID }).catch(() => undefined)) === undefined) {
        console.warn(`[limit-retry] Skipped resuming ${sessionID}: it no longer exists`);
        return;
      }
      await ctx.session.prompt({ sessionID, text: resumeText });
      console.warn(`[limit-retry] Resumed ${sessionID} after its Claude usage limit reset`);
    };

    const arm: Arm = (sessionID, entry) => {
      clearTimeout(timers.get(sessionID));
      const due = Math.max(entry.resetAt + resumeGraceMs, Date.now() + minimumDelayMs);
      const wait = () => {
        const left = due - Date.now();
        if (left > 0) return void timers.set(sessionID, setTimeout(wait, Math.min(left, checkMs)));
        resume(sessionID, entry).catch((error) => console.error(`[limit-retry] Could not resume ${sessionID}`, error));
      };
      wait();
    };

    const track = async (sessionID: string, error: { message: string; retryAfterMs?: number }, failedAt: number) => {
      const claim = `${sessionID}:${failedAt}`;
      if (shared.claims.has(claim)) return;
      shared.claims.set(claim, token);
      const session = await ctx.session.get({ sessionID });
      // A subagent's failure belongs to its parent turn, which T3 resumes as a whole.
      if (session.parentID !== undefined) return;
      if (session.model?.providerID !== "claude-agent") return;
      const resetAt = claudeResetAt(error.message, failedAt, error.retryAfterMs, Date.now());
      if (resetAt === undefined) {
        console.warn(`[limit-retry] No usable reset time in Claude's usage-limit failure for ${sessionID}; not resuming it: ${error.message}`);
        return;
      }
      const entry = { resetAt, failedAt, t3 };
      await update((all) => {
        all[sessionID] = entry;
        return true;
      });
      // Any surviving instance can resume it if OpenCode disposes this one.
      for (const armIn of shared.instances) armIn(sessionID, entry);
      console.warn(`[limit-retry] Will resume ${sessionID} after ${new Date(resetAt).toISOString()}`);
    };

    shared.instances.add(arm);
    // A plugin reload keeps this server's resumes. A server that exited took T3's attachment with it.
    try {
      for (const [sessionID, entry] of Object.entries(await read())) arm(sessionID, entry);
    } catch (error) {
      console.error("[limit-retry] Could not read pending resumes", error);
    }
    // Under the lock, so only the first instance finds and reports each dead server's file.
    await (shared.lock = shared.lock.then(async () => {
      for (const name of await readdir(dir).catch(() => [])) {
        const id = /^(\d+-\d+)\.json(\.tmp)?$/.exec(name)?.[1];
        if (id === undefined || id === self || (await processInfo(Number(id.split("-")[0])))?.id === id) continue;
        const path = join(dir, name);
        try {
          if (!name.endsWith(".tmp")) {
            for (const sessionID of Object.keys(await read(path))) {
              console.warn(`[limit-retry] Dropped the resume for ${sessionID}: the OpenCode server that saw its usage limit exited`);
            }
          }
        } catch (error) {
          console.error(`[limit-retry] Could not read ${path}`, error);
        }
        await rm(path, { force: true });
      }
    }).catch((error) => console.error("[limit-retry] Could not remove dead servers' resumes", error)));

    // Older failures replayed by the subscription predate this plugin, or are already in the state file.
    const loadedAt = Date.now();
    void (async () => {
      for await (const event of ctx.event.subscribe({ signal: controller.signal })) {
        // Someone, or T3 itself, continued the session after the failure, so it needs no resume from here.
        if (event.type === "session.inbox.enqueued" && event.data.item.type === "user") {
          const { sessionID } = event.data;
          await update((all) => {
            if (!(all[sessionID]?.failedAt < event.created)) return false;
            delete all[sessionID];
            return true;
          }).catch((error) => console.error(`[limit-retry] Could not cancel the resume for ${sessionID}`, error));
          continue;
        }
        if (event.type !== "session.execution.failed" || event.created < loadedAt - minimumDelayMs) continue;
        const { error } = event.data;
        if (!(error.type === "provider.quota" && error.status !== 402) && !claudeUsageLimit.test(error.message)) continue;
        await track(event.data.sessionID, error, event.created).catch((error) =>
          console.error(`[limit-retry] Could not schedule a resume for ${event.data.sessionID}`, error),
        );
      }
    })().catch((error) => {
      if (!controller.signal.aborted) console.error("[limit-retry] Event subscription failed", error);
    });

    return () => {
      controller.abort();
      shared.instances.delete(arm);
      for (const timer of timers.values()) clearTimeout(timer);
      timers.clear();
      for (const [claim, owner] of shared.claims) if (owner === token) shared.claims.delete(claim);
    };
  },
});
