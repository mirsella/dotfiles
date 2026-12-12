import { afterAll, afterEach, beforeAll, beforeEach, expect, jest, setSystemTime, test } from "bun:test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import plugin from "../plugins/opencode-limit-retry";

const now = Date.parse("2026-12-10T13:00:00.000Z");
const realParent = process.ppid;
let state: string;
// Stand in for `t3 serve` and the process launcher it runs, the parent of the OpenCode server T3 starts.
let t3: ChildProcess;
let launcher: number;
// Launchers that are not T3's: one run by `t3 serve` under another name, one run by a `serve` that is not T3,
// and one whose T3 server is gone.
let otherLauncher: number;
let impostor: ChildProcess;
let impostorLauncher: number;
let orphan: ChildProcess;
let self: string;
let t3Id: string;

const setParent = (pid: number) => Object.defineProperty(process, "ppid", { value: pid, configurable: true });

async function processId(pid: number) {
  const stat = await readFile(`/proc/${pid}/stat`, "utf8");
  return `${pid}-${stat.slice(stat.lastIndexOf(")") + 2).split(" ")[19]}`;
}

// A `serve` process named `name` that runs one `__process-launcher` per entry of `launchers`, named by it.
// Detached, so afterAll can kill each process group, `sleep` included.
async function fakeServe(name: string, ...launchers: string[]) {
  const script = launchers.map((launcher) => `exec -a ${launcher} bash -c "sleep 600; :" __process-launcher & echo $!; `).join("");
  const serve = spawn("bash", ["-c", `${script}wait`, "serve"], { stdio: ["ignore", "pipe", "ignore"], argv0: name, detached: true });
  let out = "";
  for await (const chunk of serve.stdout!) if ((out += chunk).split("\n").length > launchers.length) break;
  return { serve, launchers: out.trim().split("\n").map(Number) };
}

beforeAll(async () => {
  ({ serve: t3, launchers: [launcher, otherLauncher] } = await fakeServe("t3", "t3", "bash"));
  ({ serve: impostor, launchers: [impostorLauncher] } = await fakeServe("bash", "t3"));
  orphan = spawn("bash", ["-c", "sleep 600; :", "__process-launcher"], { stdio: "ignore", argv0: "t3", detached: true });
  await new Promise((resolve) => orphan.once("spawn", resolve));
  self = await processId(process.pid);
  t3Id = await processId(t3.pid!);
});

afterAll(() => {
  for (const group of [t3, impostor, orphan]) process.kill(-group.pid!);
  setParent(realParent);
});

beforeEach(async () => {
  state = await mkdtemp(join(tmpdir(), "limit-retry-"));
  process.env.XDG_RUNTIME_DIR = state;
  // T3 does not always pass its home to OpenCode; the process tree alone identifies its servers.
  delete process.env.T3CODE_HOME;
  setParent(launcher);
  jest.useFakeTimers({ now });
});

afterEach(async () => {
  jest.useRealTimers();
  setSystemTime();
  await rm(state, { recursive: true, force: true });
});

async function fixture(session: Record<string, any> = {}) {
  const events: any[] = [];
  let wake = () => {};
  const prompts: any[] = [];
  const info = {
    id: "ses_1",
    model: { providerID: "claude-agent", id: "opus" },
    ...session,
  };
  const ctx = {
    session: {
      hook: async () => {},
      get: async () => info,
      prompt: async (input: any) => void prompts.push(input),
    },
    event: {
      async *subscribe({ signal }: { signal: AbortSignal }) {
        while (!signal.aborted) {
          const event = events.shift();
          if (event !== undefined) yield event;
          else await new Promise<void>((resolve) => (wake = resolve));
        }
      },
    },
  };
  const dispose = (await plugin.setup(ctx as any)) as () => void;
  const emit = async (event: Record<string, any>) => {
    events.push(event);
    wake();
    await settle();
  };
  const fail = (message: string, created = Date.now(), error: Record<string, unknown> = {}) =>
    emit({ type: "session.execution.failed", created, data: { sessionID: "ses_1", error: { type: "unknown", message, ...error } } });
  const enqueue = (type: "user" | "synthetic", created = Date.now()) =>
    emit({ type: "session.inbox.enqueued", created, data: { sessionID: "ses_1", inboxID: "msg_1", item: { type, payload: { text: "hi" } } } });
  return { info, prompts, fail, enqueue, dispose };
}

// The plugin's state writes are real file I/O, which fake timers do not advance.
async function settle() {
  for (let i = 0; i < 100; i++) await stat(state);
}

async function advance(ms: number) {
  jest.advanceTimersByTime(ms);
  await settle();
}

const stateFile = (server = self) => join(state, "opencode-limit-resume", `${server}.json`);
const pending = async (server = self) => JSON.parse(await readFile(stateFile(server), "utf8"));
const localeText = (iso: string) => new Date(iso).toLocaleString(undefined, { timeZoneName: "short" });
const message = "You've hit your 5-hour limit · resets 3:20pm (Europe/Paris) Resets at 12/10/2026, 3:20:00 PM GMT+1.";

test("a Claude usage limit resumes the failed session a minute after the reset", async () => {
  const { prompts, fail, dispose } = await fixture();
  // 15:20 GMT+1 is 14:20Z, 80 minutes after now.
  await fail(message);
  expect(await pending()).toEqual({ ses_1: { resetAt: Date.parse("2026-12-10T14:20:00.000Z"), failedAt: now, t3: t3Id } });

  await advance(80 * 60_000);
  expect(prompts).toEqual([]);
  await advance(60_000);
  expect(prompts).toEqual([{ sessionID: "ses_1", text: "Continue where you left off." }]);
  expect(await pending()).toEqual({});
  dispose();
});

test("the reset comes from Claude's zoned text, then its locale-formatted one, and must be plausible", async () => {
  for (const [text, resetAt] of [
    ["You've hit your weekly limit · resets Dec 14, 9pm (Europe/Paris)", "2026-12-14T20:00:00.000Z"],
    // A time-only reset already past today means tomorrow.
    ["You've hit your 5-hour limit · resets 9am (Europe/Paris)", "2026-12-11T08:00:00.000Z"],
    // Day-first locales would otherwise read this as October 12.
    ["You've hit your 5-hour limit · resets 3:20pm (Europe/Paris) Resets at 10/12/2026 15:20:00.", "2026-12-10T14:20:00.000Z"],
    // Without the zoned text, the exact time counts only in this process's own format.
    [`Claude Code subscription limit reached. Resets at ${localeText("2026-12-10T14:20:00.000Z")}.`, "2026-12-10T14:20:00.000Z"],
    ["Claude Code subscription limit reached. Resets at 2026-12-10T14:20:00.000Z.", undefined],
    [`Claude Code subscription limit reached. Resets at ${localeText("2025-12-10T14:20:00.000Z")}.`, undefined],
  ] as const) {
    await rm(stateFile(), { force: true });
    const { fail, dispose } = await fixture();
    await fail(text);
    expect((await pending().catch(() => ({}))).ses_1?.resetAt).toBe(resetAt && Date.parse(resetAt));
    dispose();
  }
});

test("a typed quota failure resumes at its retryAfterMs, whatever its text says", async () => {
  for (const [text, retryAfterMs, resetAt] of [
    ["Claude changed its wording", 2 * 3_600_000, now + 2 * 3_600_000],
    // The driver's exact reset wins over the minute-rounded text.
    [message, 80 * 60_000 + 30_000, now + 80 * 60_000 + 30_000],
    // Without it, the text still gives the reset.
    [message, undefined, Date.parse("2026-12-10T14:20:00.000Z")],
  ] as const) {
    await rm(stateFile(), { force: true });
    const { fail, dispose } = await fixture();
    await fail(text, now, { type: "provider.quota", status: 429, ...(retryAfterMs && { retryAfterMs }) });
    expect((await pending()).ses_1.resetAt).toBe(resetAt);
    dispose();
  }
});

test("a resume due while the machine slept runs soon after it wakes", async () => {
  const { prompts, fail, dispose } = await fixture();
  await fail(message);
  // Timers stop while suspended: the wall clock jumps past the reset while they barely move.
  setSystemTime(new Date(now + 3 * 3_600_000));
  await advance(60_000);
  expect(prompts).toEqual([{ sessionID: "ses_1", text: "Continue where you left off." }]);
  dispose();
});

test("a prompt sent after the failure cancels the resume", async () => {
  const { prompts, fail, enqueue, dispose } = await fixture();
  await fail(message);
  // Neither an earlier prompt nor OpenCode's own synthetic items count as someone continuing it.
  await enqueue("user", now - 1);
  await enqueue("synthetic", now + 1);
  expect(Object.keys(await pending())).toEqual(["ses_1"]);
  await enqueue("user", now + 1);
  expect(await pending()).toEqual({});
  await advance(82 * 60_000);
  expect(prompts).toEqual([]);
  dispose();
});

test("an empty turn OpenCode runs right after the failure does not cancel the resume", async () => {
  const { info, prompts, fail, dispose } = await fixture();
  await fail(message);
  Object.assign(info, { outcome: "succeeded", time: { busy: now + 5, idle: now + 7 } });
  await advance(81 * 60_000);
  expect(prompts).toEqual([{ sessionID: "ses_1", text: "Continue where you left off." }]);
  dispose();
});

test("other failures, subagents and other providers are ignored", async () => {
  for (const [session, text, error] of [
    [{}, "Provider returned 500", {}],
    // An empty balance is quota too, but it never resets.
    [{}, "Insufficient balance", { type: "provider.quota", status: 402, retryAfterMs: 60_000 }],
    [{ parentID: "ses_0" }, message, {}],
    [{ model: { providerID: "anthropic", id: "opus" } }, message, {}],
    [{ model: undefined }, message, {}],
  ] as const) {
    const { fail, dispose } = await fixture(session);
    await fail(text, Date.now(), error);
    await expect(pending()).rejects.toThrow();
    dispose();
  }
});

test("a failure seen by several OpenCode instances is resumed once", async () => {
  const a = await fixture();
  const b = await fixture();
  await Promise.all([a.fail(message, now), b.fail(message, now)]);
  await advance(81 * 60_000);
  expect([...a.prompts, ...b.prompts]).toEqual([{ sessionID: "ses_1", text: "Continue where you left off." }]);
  a.dispose();
  b.dispose();
});

test("another instance resumes a failure after the instance that saw it is disposed", async () => {
  const a = await fixture();
  const b = await fixture();
  await a.fail(message, now);
  a.dispose();
  await advance(81 * 60_000);
  expect(b.prompts).toEqual([{ sessionID: "ses_1", text: "Continue where you left off." }]);
  b.dispose();
});

const saved = (t3 = t3Id) => ({ ses_1: { resetAt: now - 3_600_000, failedAt: now - 7_200_000, t3 } });

async function save(entries: object, server = self) {
  await mkdir(join(state, "opencode-limit-resume"), { recursive: true });
  await writeFile(stateFile(server), JSON.stringify(entries));
}

test("pending resumes survive a plugin reload and run once across instances", async () => {
  await save(saved());
  const a = await fixture();
  const b = await fixture();
  await advance(29_000);
  expect([...a.prompts, ...b.prompts]).toEqual([]);
  await advance(1_000);
  expect([...a.prompts, ...b.prompts]).toEqual([{ sessionID: "ses_1", text: "Continue where you left off." }]);
  expect(await pending()).toEqual({});
  a.dispose();
  b.dispose();
});

test("resumes from an OpenCode server that exited are dropped", async () => {
  // The PID is live but started at another time, as after PID reuse.
  await save(saved(), `${process.pid}-1`);
  await writeFile(`${stateFile(`${process.pid}-1`)}.tmp`, "{");
  const { prompts, dispose } = await fixture();
  await advance(60_000);
  expect(prompts).toEqual([]);
  await expect(pending(`${process.pid}-1`)).rejects.toThrow();
  await expect(stat(`${stateFile(`${process.pid}-1`)}.tmp`)).rejects.toThrow();
  dispose();
});

test("resumes owned by another running OpenCode server are left to it", async () => {
  const other = await processId(launcher);
  await save(saved(), other);
  const { prompts, dispose } = await fixture();
  await advance(60_000);
  expect(prompts).toEqual([]);
  expect(await pending(other)).toEqual(saved());
  dispose();
});

test("a resume is dropped once the T3 server that saw the failure is gone", async () => {
  await save(saved(`${t3.pid}-1`));
  const { prompts, dispose } = await fixture();
  await advance(60_000);
  expect(prompts).toEqual([]);
  expect(await pending()).toEqual({});
  dispose();
});

test("an OpenCode server T3 does not run never resumes", async () => {
  // Started directly by another process, by a launcher that is not T3's, or left by a crashed T3 server.
  for (const parent of [process.pid, otherLauncher, impostorLauncher, orphan.pid!]) {
    setParent(parent);
    await save(saved());
    const { prompts, fail, dispose } = await fixture();
    await fail(message);
    await advance(82 * 60_000);
    expect(prompts).toEqual([]);
    expect(await pending()).toEqual(saved());
    expect(dispose).toBeUndefined();
  }
});

test("a server T3 stops running before the reset does not resume", async () => {
  const { prompts, fail, dispose } = await fixture();
  await fail(message);
  setParent(orphan.pid!);
  await advance(81 * 60_000);
  expect(prompts).toEqual([]);
  dispose();
});
