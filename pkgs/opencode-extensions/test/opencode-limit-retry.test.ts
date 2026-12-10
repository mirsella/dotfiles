import { afterAll, afterEach, beforeAll, beforeEach, expect, jest, setSystemTime, test } from "bun:test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import plugin from "../plugins/opencode-limit-retry";

const now = Date.parse("2026-12-10T13:00:00.000Z");
const realParent = process.ppid;
let state: string;
// Stands in for T3's process launcher, the parent of the OpenCode server T3 starts.
let launcher: ChildProcess;

const setParent = (pid: number) => Object.defineProperty(process, "ppid", { value: pid, configurable: true });

beforeAll(async () => {
  launcher = spawn("bash", ["-c", "sleep 600; :", "__process-launcher"], { stdio: "ignore" });
  await new Promise((resolve) => launcher.once("spawn", resolve));
});

afterAll(() => {
  launcher.kill();
  setParent(realParent);
});

beforeEach(async () => {
  state = await mkdtemp(join(tmpdir(), "limit-retry-"));
  process.env.XDG_STATE_HOME = state;
  process.env.T3CODE_HOME = state;
  setParent(launcher.pid!);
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
    outcome: "failed",
    time: { busy: now - 60_000 },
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
  const fail = async (message: string, created = Date.now()) => {
    events.push({ type: "session.execution.failed", created, data: { sessionID: "ses_1", error: { type: "unknown", message } } });
    wake();
    await settle();
  };
  return { info, prompts, fail, dispose };
}

// The plugin's state writes are real file I/O, which fake timers do not advance.
async function settle() {
  for (let i = 0; i < 100; i++) await stat(state);
}

async function advance(ms: number) {
  jest.advanceTimersByTime(ms);
  await settle();
}

const pending = async () => JSON.parse(await readFile(join(state, "opencode/limit-resume.json"), "utf8"));

test("a Claude usage limit resumes the failed session a minute after the reset", async () => {
  const { prompts, fail, dispose } = await fixture();
  // 15:20 GMT+1 is 14:20Z, 80 minutes after now.
  await fail("You've hit your 5-hour limit · resets 3:20pm (Europe/Paris) Resets at 12/10/2026, 3:20:00 PM GMT+1.");
  expect(await pending()).toEqual({
    ses_1: { resetAt: Date.parse("2026-12-10T14:20:00.000Z"), failedAt: now, server: process.pid, launcher: launcher.pid, t3: process.pid },
  });

  await advance(80 * 60_000);
  expect(prompts).toEqual([]);
  await advance(60_000);
  expect(prompts).toEqual([{ sessionID: "ses_1", text: "Continue where you left off." }]);
  expect(await pending()).toEqual({});
  dispose();
});

test("the human reset text is used when the exact one is missing", async () => {
  const { fail, dispose } = await fixture();
  await fail("You've hit your weekly limit · resets Dec 14, 9pm (Europe/Paris)");
  expect((await pending()).ses_1.resetAt).toBe(Date.parse("2026-12-14T20:00:00.000Z"));
  dispose();
});

test("a time-only reset already past today means tomorrow", async () => {
  const { fail, dispose } = await fixture();
  await fail("You've hit your 5-hour limit · resets 9am (Europe/Paris)");
  expect((await pending()).ses_1.resetAt).toBe(Date.parse("2026-12-11T08:00:00.000Z"));
  dispose();
});

test("a session that ran again before the reset is not resumed", async () => {
  const { info, prompts, fail, dispose } = await fixture();
  await fail("You've hit your 5-hour limit · resets 3:20pm (Europe/Paris) Resets at 12/10/2026, 3:20:00 PM GMT+1.");
  info.time = { busy: now + 60_000 };
  await advance(82 * 60_000);
  expect(prompts).toEqual([]);
  dispose();
});

test("other failures, subagents and other providers are ignored", async () => {
  for (const [session, message] of [
    [{}, "Provider returned 500"],
    [{ parentID: "ses_0" }, "You've hit your 5-hour limit · resets 3:20pm (Europe/Paris)"],
    [{ model: { providerID: "anthropic", id: "opus" } }, "You've hit your 5-hour limit · resets 3:20pm (Europe/Paris)"],
  ] as const) {
    const { fail, dispose } = await fixture(session);
    await fail(message);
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

const message = "You've hit your 5-hour limit · resets 3:20pm (Europe/Paris) Resets at 12/10/2026, 3:20:00 PM GMT+1.";
const saved = (server: number, t3 = process.pid) => ({
  ses_1: { resetAt: now - 3_600_000, failedAt: now - 7_200_000, server, launcher: launcher.pid, t3 },
});

async function save(entries: object) {
  await mkdir(join(state, "opencode"), { recursive: true });
  await writeFile(join(state, "opencode/limit-resume.json"), JSON.stringify(entries));
}

test("pending resumes survive a plugin reload and run once across instances", async () => {
  await save(saved(process.pid));
  const a = await fixture({ time: { busy: now - 7_300_000 } });
  const b = await fixture({ time: { busy: now - 7_300_000 } });
  await advance(29_000);
  expect([...a.prompts, ...b.prompts]).toEqual([]);
  await advance(1_000);
  expect([...a.prompts, ...b.prompts]).toEqual([{ sessionID: "ses_1", text: "Continue where you left off." }]);
  expect(await pending()).toEqual({});
  a.dispose();
  b.dispose();
});

test("a resume from an OpenCode server that exited is dropped", async () => {
  await save(saved(2 ** 30));
  const { prompts, dispose } = await fixture({ time: { busy: now - 7_300_000 } });
  await advance(60_000);
  expect(prompts).toEqual([]);
  expect(await pending()).toEqual({});
  dispose();
});

test("a resume is dropped once the T3 server that saw the failure is gone", async () => {
  // The launcher survives a crashed T3 server, which the next T3 server replaces.
  await save(saved(process.pid, 2 ** 30));
  const { prompts, dispose } = await fixture({ time: { busy: now - 7_300_000 } });
  await advance(60_000);
  expect(prompts).toEqual([]);
  expect(await pending()).toEqual({});
  dispose();
});

test("a resume owned by another running OpenCode server is left to it", async () => {
  await save(saved(launcher.pid!));
  const { prompts, dispose } = await fixture({ time: { busy: now - 7_300_000 } });
  await advance(60_000);
  expect(prompts).toEqual([]);
  expect(await pending()).toEqual(saved(launcher.pid!));
  dispose();
});

test("an OpenCode server T3 did not start never resumes", async () => {
  for (const unmanaged of [() => delete process.env.T3CODE_HOME, () => setParent(process.pid)]) {
    unmanaged();
    await save(saved(process.pid));
    const { prompts, fail, dispose } = await fixture({ time: { busy: now - 7_300_000 } });
    await fail(message);
    await advance(82 * 60_000);
    expect(prompts).toEqual([]);
    expect(await pending()).toEqual(saved(process.pid));
    expect(dispose).toBeUndefined();
  }
});

test("a server T3 no longer runs does not resume", async () => {
  const { prompts, fail, dispose } = await fixture();
  await fail(message);
  setParent(1);
  await advance(81 * 60_000);
  expect(prompts).toEqual([]);
  dispose();
});
