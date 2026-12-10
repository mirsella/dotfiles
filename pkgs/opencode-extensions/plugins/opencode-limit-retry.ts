import { Plugin } from "@opencode/plugin";
import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

// Match the OpenCode TUI's upper bound for a plausible Retry-After.
const maxResetDelayMs = 45 * 24 * 60 * 60 * 1_000;
const resettableLimits = new Set([
  "provider.rate-limit",
  "provider.free-limit",
  "provider.go-limit",
  "provider.budget-limit",
  "provider.model-budget-limit",
]);

// The claude-agent driver fails the turn with Claude Code's own usage-limit text. T3 shows the failed
// turn as usage-limited but cannot read the locale-formatted reset, so this plugin resumes it instead.
const claudeUsageLimit = /You've hit your [^\n]*limit|Claude Code subscription limit reached/;
const resumeText = "Continue where you left off.";
const resumeGraceMs = 60_000;
// Give T3 time to attach to the session after OpenCode starts before an overdue resume runs.
const minimumDelayMs = 30_000;
const maxTimerMs = 2 ** 31 - 1;
const months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

// `server` is the OpenCode process that saw the failure, `launcher` its parent T3 process launcher,
// and `t3` the T3 server that owns that launcher.
type Pending = { resetAt: number; failedAt: number; server: number; launcher: number; t3: number };
type Shared = { claims: Map<string, symbol>; lock: Promise<unknown> };
const sharedKey = Symbol.for("local.opencode-limit-retry.resume");

// A separately started OpenCode shares this config and state file, but T3 would not see turns it runs,
// so only the server T3 started, whose parent is T3's process launcher, resumes sessions.
async function startedByT3(launcher: number) {
  if (process.env.T3CODE_HOME === undefined) return false;
  const args = await readFile(`/proc/${launcher}/cmdline`, "utf8").catch(() => "");
  return args.split("\0").includes("__process-launcher");
}

async function parentOf(pid: number) {
  const status = await readFile(`/proc/${pid}/status`, "utf8").catch(() => "");
  return Number(/^PPid:\s*(\d+)/m.exec(status)?.[1] ?? 0);
}

function alive(pid: number) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === "EPERM";
  }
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

// Claude Code writes "resets Dec 14, 9pm (Europe/Paris)" and usually, but not always, adds
// "Resets at <toLocaleString>." from the exact epoch.
function claudeResetAt(message: string, now: number) {
  const exact = /Resets at (.+?)\.?\s*$/.exec(message)?.[1];
  const parsed = exact === undefined ? NaN : Date.parse(exact);
  if (Number.isFinite(parsed)) return parsed;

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

    const launcher = process.ppid;
    if (!(await startedByT3(launcher))) return;

    const file = join(process.env.XDG_STATE_HOME || join(homedir(), ".local/state"), "opencode/limit-resume.json");
    // OpenCode loads this plugin once per project instance, and every instance sees every session's events.
    const shared = ((globalThis as Record<symbol, Shared>)[sharedKey] ??= { claims: new Map(), lock: Promise.resolve() });
    const token = Symbol("instance");
    const timers = new Map<string, ReturnType<typeof setTimeout>>();
    const controller = new AbortController();

    const read = async (): Promise<Record<string, Pending>> => {
      try {
        return JSON.parse(await readFile(file, "utf8"));
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code === "ENOENT") return {};
        throw error;
      }
    };

    // The state file is the source of truth; only one instance updates it at a time.
    const update = <T>(change: (all: Record<string, Pending>) => T) => {
      const run = shared.lock.then(async () => {
        const all = await read();
        const result = change(all);
        await mkdir(dirname(file), { recursive: true });
        await writeFile(`${file}.tmp`, JSON.stringify(all, null, 2));
        await rename(`${file}.tmp`, file);
        return result;
      });
      shared.lock = run.catch(() => {});
      return run;
    };

    const resume = async (sessionID: string, entry: Pending) => {
      timers.delete(sessionID);
      // Every instance that loaded the entry fires; the first one to remove it does the resume.
      const owned = await update((all) => {
        const current = all[sessionID];
        if (current?.failedAt !== entry.failedAt || current.server !== process.pid) return false;
        delete all[sessionID];
        return true;
      });
      if (!owned) return;
      // T3's process launcher outlives a crashed T3 server, and the next server stops the orphaned
      // OpenCode on startup without attaching to it, so the T3 server that saw the failure must still own it.
      if (process.ppid !== entry.launcher || (await parentOf(entry.launcher)) !== entry.t3) {
        console.warn(`[limit-retry] Skipped resuming ${sessionID}: T3 no longer runs this OpenCode server`);
        return;
      }
      const session = await ctx.session.get({ sessionID }).catch(() => undefined);
      // Someone already resumed it, or the session is gone.
      if (session === undefined || session.outcome !== "failed" || (session.time.busy ?? 0) > entry.failedAt) {
        console.warn(`[limit-retry] Skipped resuming ${sessionID}: it ran again or no longer exists`);
        return;
      }
      await ctx.session.prompt({ sessionID, text: resumeText });
      console.warn(`[limit-retry] Resumed ${sessionID} after its Claude usage limit reset`);
    };

    const arm = (sessionID: string, entry: Pending) => {
      clearTimeout(timers.get(sessionID));
      if (controller.signal.aborted) return;
      const wait = Math.max(entry.resetAt + resumeGraceMs - Date.now(), minimumDelayMs);
      timers.set(sessionID, setTimeout(() => {
        if (wait > maxTimerMs) return arm(sessionID, entry);
        resume(sessionID, entry).catch((error) => console.error(`[limit-retry] Could not resume ${sessionID}`, error));
      }, Math.min(wait, maxTimerMs)));
    };

    const track = async (sessionID: string, message: string, failedAt: number) => {
      const claim = `${sessionID}:${failedAt}`;
      if (shared.claims.has(claim)) return;
      shared.claims.set(claim, token);
      const session = await ctx.session.get({ sessionID });
      // A subagent's failure belongs to its parent turn, which T3 resumes as a whole.
      if (session.parentID !== undefined) return;
      if (session.model !== undefined && session.model.providerID !== "claude-agent") return;
      const resetAt = claudeResetAt(message, Date.now());
      if (resetAt === undefined) {
        console.warn(`[limit-retry] No reset time in Claude's usage-limit message for ${sessionID}; not resuming it: ${message}`);
        return;
      }
      const entry = { resetAt, failedAt, server: process.pid, launcher, t3: await parentOf(launcher) };
      await update((all) => void (all[sessionID] = entry));
      arm(sessionID, entry);
      console.warn(`[limit-retry] Will resume ${sessionID} after ${new Date(resetAt).toISOString()}`);
    };

    // A plugin reload keeps this server's resumes. A server that exited took T3's attachment with it.
    try {
      const gone = new Array<[string, Pending]>();
      for (const [sessionID, entry] of Object.entries(await read())) {
        if (entry.server === process.pid) arm(sessionID, entry);
        else if (!alive(entry.server)) gone.push([sessionID, entry]);
      }
      if (gone.length > 0) {
        await update((all) => {
          for (const [sessionID, entry] of gone) {
            if (all[sessionID]?.server !== entry.server || all[sessionID]?.failedAt !== entry.failedAt) continue;
            delete all[sessionID];
            console.warn(`[limit-retry] Dropped the resume for ${sessionID}: the OpenCode server that saw its usage limit exited`);
          }
        });
      }
    } catch (error) {
      console.error("[limit-retry] Could not read pending resumes", error);
    }

    // Older failures replayed by the subscription predate this plugin, or are already in the state file.
    const loadedAt = Date.now();
    void (async () => {
      for await (const event of ctx.event.subscribe({ signal: controller.signal })) {
        if (event.type !== "session.execution.failed" || event.created < loadedAt - minimumDelayMs) continue;
        if (!claudeUsageLimit.test(event.data.error.message)) continue;
        await track(event.data.sessionID, event.data.error.message, event.created).catch((error) =>
          console.error(`[limit-retry] Could not schedule a resume for ${event.data.sessionID}`, error),
        );
      }
    })().catch((error) => {
      if (!controller.signal.aborted) console.error("[limit-retry] Event subscription failed", error);
    });

    return () => {
      controller.abort();
      for (const timer of timers.values()) clearTimeout(timer);
      timers.clear();
      for (const [claim, owner] of shared.claims) if (owner === token) shared.claims.delete(claim);
    };
  },
});
