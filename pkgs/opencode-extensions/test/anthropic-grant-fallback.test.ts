import { afterEach, beforeEach, expect, type Mock, setSystemTime, spyOn, test } from "bun:test";
import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import plugin from "../plugins/anthropic-grant-fallback";

const saved = { PATH: process.env.PATH, XDG_STATE_HOME: process.env.XDG_STATE_HOME, HOME: process.env.HOME };
const sharedKey = Symbol.for("local.anthropic-grant-fallback.v1");
let root: string;
let warn: Mock<typeof console.warn>;
let error: Mock<typeof console.error>;
const stops: (() => Promise<void>)[] = [];

// A notify-send that records each notification's summary and body, and exits with NOTIFY_EXIT. A CodexBar
// that prints CODEXBAR_OUT and exits with CODEXBAR_EXIT; with no output written, it fails without a reason.
// While it reads, it stores CODEXBAR_RACE as another process's balance read.
beforeEach(async () => {
  root = await mkdtemp(join(tmpdir(), "grant-fallback-"));
  await mkdir(join(root, "bin"));
  await mkdir(join(root, "home/.local/bin"), { recursive: true });
  await writeFile(join(root, "bin/notify-send"), '#!/bin/sh\necho "$3|$4" >> "$NOTIFY_LOG"\nexit "${NOTIFY_EXIT:-0}"\n', { mode: 0o755 });
  await writeFile(
    join(root, "home/.local/bin/codexbar"),
    '#!/bin/sh\n[ -z "$CODEXBAR_RACE" ] || cp "$CODEXBAR_RACE" "$XDG_STATE_HOME/opencode/anthropic-grant-fallback/credit.json"\ncat "$CODEXBAR_OUT" || exit\nexit "${CODEXBAR_EXIT:-0}"\n',
    { mode: 0o755 },
  );
  process.env.PATH = `${join(root, "bin")}:${saved.PATH}`;
  process.env.HOME = join(root, "home");
  process.env.XDG_STATE_HOME = join(root, "state");
  process.env.NOTIFY_LOG = join(root, "notifications");
  process.env.CODEXBAR_OUT = join(root, "codexbar.json");
  delete (globalThis as any)[sharedKey];
  warn = spyOn(console, "warn").mockImplementation(() => {});
  error = spyOn(console, "error").mockImplementation(() => {});
});

afterEach(async () => {
  await refreshed();
  for (const stop of stops.splice(0)) await stop();
  warn.mockRestore();
  error.mockRestore();
  for (const [key, value] of Object.entries(saved)) {
    if (value === undefined) delete process.env[key];
    else process.env[key] = value;
  }
  delete process.env.NOTIFY_LOG;
  delete process.env.NOTIFY_EXIT;
  delete process.env.CODEXBAR_OUT;
  delete process.env.CODEXBAR_EXIT;
  delete process.env.CODEXBAR_RACE;
  setSystemTime();
  await rm(root, { recursive: true, force: true });
});

// The plugin reads the balance in the background; this waits for a read in flight.
const refreshed = () => (globalThis as any)[sharedKey]?.refresh;

const notifications = () =>
  readFile(join(root, "notifications"), "utf8").then(
    (text) => text.trim().split("\n"),
    () => [],
  );

const stateDir = () => join(root, "state/opencode/anthropic-grant-fallback");
const readState = async (name: string) => JSON.parse(await readFile(join(stateDir(), name), "utf8"));
async function writeState(name: string, value: unknown) {
  await mkdir(stateDir(), { recursive: true });
  await writeFile(join(stateDir(), name), JSON.stringify(value));
}
const turnRecords = async () => (await readdir(stateDir())).filter((name) => name.startsWith("turn-")).length;
const runningTurns = async () => {
  const names = (await readdir(stateDir())).filter((name) => name.startsWith("turn-"));
  return (await Promise.all(names.map(readState))).filter((record) => "startedAt" in record);
};
const finishedSpends = async () => {
  const names = (await readdir(stateDir())).filter((name) => name.startsWith("turn-"));
  const records = await Promise.all(names.map(readState));
  return records.filter((record) => "finishedAt" in record).map((record) => record.spent).sort((a, b) => a - b);
};

const codexbar = (resetDescription: string | undefined) =>
  writeFile(
    join(root, "codexbar.json"),
    JSON.stringify([
      {
        provider: "claudeplatform",
        source: "web",
        usage: {
          ...(resetDescription === undefined ? { primary: null } : { primary: { resetDescription, usedPercent: 20 } }),
          providerCost: { balance: 158.81, used: 158.81, limit: 0, period: "Prepaid credits", currencyCode: "USD" },
        },
      },
    ]),
  );

// As CodexBar fails when the Claude Console session has expired.
async function codexbarFails(message: string) {
  process.env.CODEXBAR_EXIT = "1";
  await writeFile(
    join(root, "codexbar.json"),
    JSON.stringify([{ provider: "claudeplatform", source: "auto", error: { message, code: 1, kind: "runtime" } }]),
  );
}

// `decide` fails a request of a session pinned to the grant model, as T3 pins it before every turn.
// `retryAgain` fails a request built for `model` without pinning the session, as when another request of the
// step already moved it. `pin` sets a session's model, and `prompt` starts a turn on a session pinned to
// `model`, unless OpenCode rejects it, and returns the model it starts on. `run` starts an execution without
// a new prompt, and `start` also delivers its event. `idle` ends the session's turn at `cost`, `announce` delivers the event for that, and
// `finish` does both. After `breakSessions`, reading a session fails.
async function fixture() {
  const hooks = new Map<string, (event: any) => Promise<void>>();
  type Session = { model?: object; cost: number; outcome?: string; time: { busy?: number; idle?: number } };
  const sessions = new Map<string, Session>();
  const session = (id: string) => sessions.get(id) ?? sessions.set(id, { cost: 0, time: {} }).get(id)!;
  const switched: unknown[] = [];
  const hook = async (name: string, callback: (event: any) => Promise<void>, scope?: object) => {
    if (name === "retry") expect(scope).toEqual({ providerID: "anthropic-grant" });
    hooks.set(name, callback);
  };
  let broken = false;
  const get = async ({ sessionID }: { sessionID: string }) => {
    if (broken) throw new Error("session store unavailable");
    return structuredClone(session(sessionID));
  };
  const switchModel = async (input: { sessionID: string; model: object }) => {
    switched.push(input);
    session(input.sessionID).model = input.model;
  };
  // Each event resolves once the plugin asks for the next one, that is, once it has handled it.
  let deliver: ((event: unknown) => void) | undefined;
  let handled: (() => void) | undefined;
  async function* subscribe({ signal }: { signal: AbortSignal }) {
    while (true) {
      handled?.();
      const event = await new Promise((resolve) => {
        deliver = resolve;
        signal.addEventListener("abort", () => resolve(undefined), { once: true });
      });
      if (event === undefined) return;
      yield event;
    }
  }
  const stop = await plugin.setup({ session: { hook, get, switchModel }, event: { subscribe } } as any);
  stops.push(stop as () => Promise<void>);
  expect([...hooks.keys()].sort()).toEqual(["prompt", "retry"]);
  const retryAgain = async (model: object, error: object, { attempt = 2, decision = { retry: false } as object } = {}) => {
    const event = { sessionID: "ses_1", agent: "build", model, error, attempt, decision };
    await hooks.get("retry")!(event);
    return event.decision;
  };
  const pin = (model: object, sessionID = "ses_1") => {
    session(sessionID).model = model;
  };
  const decide = (model: object, error: object, options?: { attempt?: number; decision?: object }) => {
    pin(model);
    return retryAgain(model, error, options);
  };
  const prompt = async (model: object, sessionID = "ses_1", { runs = true } = {}) => {
    pin(model, sessionID);
    await hooks.get("prompt")!({ sessionID, messageID: "msg_1", prompt: { text: "hi" }, delivery: "queue" });
    if (runs) session(sessionID).time.busy = Date.now();
    return session(sessionID).model;
  };
  const idle = (cost: number, { outcome = "succeeded", sessionID = "ses_1" } = {}) => {
    Object.assign(session(sessionID), { cost, outcome });
    session(sessionID).time.idle = Date.now();
  };
  const emit = (type: string, sessionID: string, created: number) =>
    new Promise<void>((resolve) => {
      handled = resolve;
      deliver!({ type: `session.execution.${type}`, created, data: { sessionID } });
    });
  const run = (sessionID = "ses_1") => {
    session(sessionID).time.busy = Date.now();
  };
  // `created` older than now delivers the event of an earlier execution while a new one runs.
  const start = (sessionID = "ses_1", { created = Date.now() } = {}) => {
    run(sessionID);
    return emit("started", sessionID, created);
  };
  const announce = ({ outcome = "succeeded", sessionID = "ses_1", created = Date.now() } = {}) => emit(outcome, sessionID, created);
  const finish = (cost: number, options: { outcome?: string; sessionID?: string } = {}) => {
    idle(cost, options);
    return announce(options);
  };
  const breakSessions = () => {
    broken = true;
  };
  return { pin, decide, retryAgain, prompt, run, start, idle, announce, finish, breakSessions, switched, stop: stop as () => Promise<void> };
}

// Shares the credit through Predator, with `script` as the host-tools that reaches it.
async function predator(script: string) {
  const home = process.env.HOME!;
  await mkdir(join(home, ".cliproxy-rs"));
  await writeFile(join(home, ".cliproxy-rs/gateway.json"), '{"predator":true}');
  await mkdir(join(home, ".nix-profile/bin"), { recursive: true });
  await writeFile(join(home, ".nix-profile/bin/host-tools"), `#!/bin/sh\n${script}\n`, { mode: 0o755 });
}

const opus = { providerID: "anthropic-grant", id: "claude-opus-5-6", variant: "xhigh" };
const haiku = { providerID: "anthropic-grant", id: "claude-haiku-5-5", variant: "low" };
const sonnet = { providerID: "anthropic-grant", id: "claude-sonnet-5-6" };
const movedOpus = { providerID: "claude-agent", id: "opus", variant: "xhigh" };
test("Predator reserves an opaque ticket, settles actual cost and refuses a competing turn", async () => {
  await predator(`echo "$@" >> "$HOME/claims"
if [ "$3" = settle ]; then echo '{"settled":true}'
elif [ -e "$HOME/taken" ]; then echo '{"hold":"credit reserved on laptop"}'
else touch "$HOME/taken"; echo '{"reserve":2}'; fi`);
  await writeState("credit.json", { checkedAt: Date.now(), left: 5, total: 200 });
  const { prompt, finish } = await fixture();
  expect(await prompt(opus)).toEqual(opus);
  expect(await prompt(opus, "ses_2")).toEqual(movedOpus);
  await finish(1.25);
  const [a, b, c] = (await readFile(join(process.env.HOME!, "claims"), "utf8")).trim().split("\n");
  expect(a).toMatch(/^cliproxy grant reserve [a-f0-9]{32} 2$/);
  expect(b).not.toBe(a);
  expect(c).toBe(`cliproxy grant settle ${a.split(" ")[3]} 1.25`);
});
const exhausted = [
  { type: "provider.quota", message: "Your credit balance is too low", status: 402 },
  {
    type: "provider.invalid-request",
    message: "Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits.",
    status: 400,
  },
  {
    type: "provider.invalid-request",
    message: "Bad request",
    status: 400,
    response: { body: '{"type":"error","error":{"type":"invalid_request_error","message":"You have reached your specified API usage limits."}}' },
  },
];

test.each(exhausted)("a spent grant continues on the subscription model with the same effort: %p", async (error) => {
  const { decide, switched } = await fixture();
  expect(await decide(opus, error)).toEqual({ retry: true, delay: 0 });
  expect(switched).toEqual([{ sessionID: "ses_1", model: movedOpus }]);
  expect(warn).toHaveBeenCalledTimes(1);
});

test("Haiku without effort keeps the subscription default", async () => {
  const { decide, switched } = await fixture();
  for (const variant of [undefined, "none"]) {
    await decide({ providerID: "anthropic-grant", id: "claude-haiku-5-5", ...(variant ? { variant } : {}) }, exhausted[0]);
  }
  expect(switched).toEqual([
    { sessionID: "ses_1", model: { providerID: "claude-agent", id: "haiku" } },
    { sessionID: "ses_1", model: { providerID: "claude-agent", id: "haiku" } },
  ]);
});

test("other failures keep the grant's own retry decision", async () => {
  const { decide, switched } = await fixture();
  const backoff = { retry: true, delay: 2000 };
  expect(await decide(opus, { type: "provider.rate-limit", message: "Too many requests", status: 429 }, { decision: backoff })).toEqual(backoff);
  expect(await decide(opus, { type: "provider.invalid-request", message: "messages: field required", status: 400 })).toEqual({ retry: false });
  expect(switched).toEqual([]);
});

test("a spent grant model without a subscription match fails instead of retrying", async () => {
  const { decide, switched } = await fixture();
  const fable = { providerID: "anthropic-grant", id: "claude-fable-5-2" };
  expect(await decide(fable, exhausted[0], { decision: { retry: true, delay: 2000 } })).toEqual({ retry: false });
  expect(switched).toEqual([]);
});

test("a request whose session another request moved retries once, then fails", async () => {
  const { decide, retryAgain, switched } = await fixture();
  // Background compaction moves the session; the step's own request then reloads it on its one retry.
  expect(await decide(opus, exhausted[0])).toEqual({ retry: true, delay: 0 });
  expect(await retryAgain(opus, exhausted[0])).toEqual({ retry: true, delay: 0 });
  // A compaction request keeps its grant model, so its next failure ends the loop.
  expect(await retryAgain(opus, exhausted[0], { attempt: 3, decision: { retry: true, delay: 0 } })).toEqual({ retry: false });
  expect(switched).toHaveLength(1);
  expect(warn).toHaveBeenCalledTimes(2);
});

test("turns start on the subscription once the credit left can't cover their model's fixed reserve", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  const { prompt, finish } = await fixture();
  await writeState("credit.json", { left: 2, total: 200, checkedAt: Date.now() });
  expect(await prompt(opus)).toEqual(opus);
  await finish(0);
  await writeState("credit.json", { left: 1.99, total: 200, checkedAt: Date.now() });
  expect(await prompt(opus)).toEqual(movedOpus);
  expect(await prompt(haiku, "ses_2")).toEqual(haiku);
  expect(await prompt(sonnet, "ses_3")).toEqual(sonnet);
  await writeState("credit.json", { left: 0.99, total: 200, checkedAt: Date.now() });
  expect(await prompt(sonnet, "ses_4")).toEqual({ providerID: "claude-agent", id: "sonnet" });
  expect(await notifications()).toEqual([
    "Anthropic grant credit low|anthropic-grant/claude-opus-5-6 can spend $1.99 more, but a turn reserves $2.00, so its turns start on claude-agent/opus until the credit renews.",
  ]);
});

test("Predator's shared balance decides when it is newer than the local read", async () => {
  const { prompt } = await fixture();
  const now = Date.now();
  await writeState("credit.json", { left: 20, total: 200, checkedAt: now - 1000 });
  await writeState("shared.json", { credit: { left: 1, total: 200, checkedAt: now }, at: Math.floor(now / 1000) });
  expect(await prompt(opus)).toEqual(movedOpus);
  await writeState("credit.json", { left: 9, total: 200, checkedAt: now + 1 });
  setSystemTime(now + 2);
  expect(await prompt(opus, "ses_2")).toEqual(opus);
});

test("turns in progress reserve credit, and finished ones count what they spent until the next balance read", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  await writeState("credit.json", { left: 5, total: 200, checkedAt: Date.now() });
  const { prompt, finish } = await fixture();
  // $5 covers two $2 turns, however many start together.
  const sessions = Array.from({ length: 10 }, (_, index) => `ses_${index}`);
  const started = await Promise.all(sessions.map((session) => prompt(opus, session)));
  const [running, done] = sessions.filter((_, index) => started[index] === opus);
  expect(started.filter((model) => model === opus)).toHaveLength(2);
  expect(await notifications()).toHaveLength(1);
  // A finished turn that spent $3 leaves nothing beside the other's reserve.
  await finish(3, { sessionID: done });
  expect(await prompt(opus, "ses_d")).toEqual(movedOpus);
  // A later read includes what it spent, so its record goes.
  setSystemTime(new Date(2026, 11, 15, 9, 10));
  await writeState("credit.json", { left: 6, total: 200, checkedAt: Date.now() });
  expect(await prompt(opus, "ses_e")).toEqual(opus);
  expect(await turnRecords()).toBe(2);
  // A running turn whose process stopped stops reserving after three hours; finishing it counts its cost.
  setSystemTime(new Date(2026, 11, 15, 12, 5));
  await writeState("credit.json", { left: 3, total: 200, checkedAt: Date.now() });
  expect(await prompt(opus, "ses_f")).toEqual(movedOpus);
  setSystemTime(new Date(2026, 11, 15, 12, 10));
  expect(await prompt(opus, "ses_g")).toEqual(opus);
  await finish(1, { sessionID: running });
  expect(await prompt(opus, "ses_h")).toEqual(movedOpus);
});

test("only a balance read showing more credit than before a refusal, as when it renews, ends the hold early", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  const { decide, prompt } = await fixture();
  await writeState("credit.json", { left: 150, total: 200, checkedAt: Date.now() - 60_000 });
  // A spend limit refuses requests while credit is left.
  await decide(opus, exhausted[2]);
  expect(await prompt(opus)).toEqual(movedOpus);
  setSystemTime(new Date(2026, 11, 15, 9, 10));
  await writeState("credit.json", { left: 150, total: 200, checkedAt: Date.now() });
  expect(await prompt(opus, "ses_2")).toEqual(movedOpus);
  setSystemTime(new Date(2026, 11, 15, 9, 20));
  await writeState("credit.json", { left: 200, total: 200, checkedAt: Date.now() });
  expect(await prompt(opus, "ses_3")).toEqual(opus);
});

test("a turn whose prompt never ran, or whose end arrived late, gives way to the next turn's credit check", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  await writeState("credit.json", { left: 150, total: 200, checkedAt: Date.now() });
  const { prompt, idle, announce, finish } = await fixture();
  // OpenCode rejects this prompt after the hook, so no event ends its turn.
  expect(await prompt(haiku, "ses_1", { runs: false })).toEqual(haiku);
  await writeState("credit.json", { left: 0, total: 200, checkedAt: Date.now() });
  expect(await prompt(haiku)).toEqual({ providerID: "claude-agent", id: "haiku", variant: "low" });
  // A prompt during a turn joins it.
  await writeState("credit.json", { left: 150, total: 200, checkedAt: Date.now() });
  expect(await prompt(haiku, "ses_2")).toEqual(haiku);
  expect(await prompt(haiku, "ses_2")).toEqual(haiku);
  expect(await turnRecords()).toBe(2);
  // The next prompt comes after the turn ended but before its event.
  setSystemTime(new Date(2026, 11, 15, 9, 1));
  idle(0.25, { sessionID: "ses_2" });
  setSystemTime(new Date(2026, 11, 15, 9, 2));
  await prompt(haiku, "ses_2");
  await announce({ sessionID: "ses_2", created: new Date(2026, 11, 15, 9, 1).getTime() });
  setSystemTime(new Date(2026, 11, 15, 9, 3));
  await finish(0.75, { sessionID: "ses_2" });
  // A prompt that joined a turn finishes its own record at nothing.
  expect(await finishedSpends()).toEqual([0, 0.25, 0.5]);
});

test("a reloaded plugin's turns count their reserve until the next balance read", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  await writeState("credit.json", { left: 3, total: 200, checkedAt: Date.now() });
  const first = await fixture();
  expect(await first.prompt(opus)).toEqual(opus);
  await first.stop();
  expect(await first.prompt(opus, "ses_2")).toEqual(movedOpus);
  setSystemTime(new Date(2026, 11, 15, 9, 1));
  await writeState("credit.json", { left: 3, total: 200, checkedAt: Date.now() });
  expect(await (await fixture()).prompt(opus, "ses_3")).toEqual(opus);
});

test("an execution that starts without a new prompt, as one waiting through an interrupt, starts a turn of its own", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  await writeState("credit.json", { left: 10, total: 200, checkedAt: Date.now() });
  const { prompt, start, finish, pin, switched } = await fixture();
  expect(await prompt(opus)).toEqual(opus);
  await start();
  // This prompt joins the turn, then waits through the interrupt and runs in a new execution.
  expect(await prompt(opus)).toEqual(opus);
  expect(await turnRecords()).toBe(1);
  setSystemTime(new Date(2026, 11, 15, 9, 1));
  await finish(0.5, { outcome: "interrupted" });
  setSystemTime(new Date(2026, 11, 15, 9, 2));
  await start();
  expect(await runningTurns()).toEqual([{ startedAt: Date.now(), reserve: 2 }]);
  setSystemTime(new Date(2026, 11, 15, 9, 3));
  await finish(2.5);
  expect(await finishedSpends()).toEqual([0.5, 2]);
  // Once the credit can't cover one, such a turn moves too.
  // OpenCode may start the next execution in the millisecond the last one ended.
  await writeState("credit.json", { left: 1, total: 200, checkedAt: Date.now() });
  pin(opus);
  await start();
  expect(switched).toEqual([{ sessionID: "ses_1", model: movedOpus }]);
});

test("a started event read after its execution ended or gave way to another starts no turn", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  await writeState("credit.json", { left: 10, total: 200, checkedAt: Date.now() });
  const { pin, run, idle, announce, start } = await fixture();
  pin(opus);
  run();
  const created = Date.now();
  setSystemTime(new Date(2026, 11, 15, 9, 1));
  idle(0.5);
  await announce({ outcome: "started", created });
  setSystemTime(new Date(2026, 11, 15, 9, 2));
  await start("ses_1", { created });
  expect(await turnRecords()).toBe(0);
});

test("prompts that reach a session together start one turn", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  await writeState("credit.json", { left: 100, total: 200, checkedAt: Date.now() });
  const { prompt, finish } = await fixture();
  expect(await Promise.all([prompt(opus), prompt(opus)])).toEqual([opus, opus]);
  expect(await runningTurns()).toEqual([{ startedAt: Date.now(), reserve: 2 }]);
  await finish(2);
  expect(await runningTurns()).toEqual([]);
  expect(await finishedSpends()).toEqual([0, 2]);
});

test("a turn claimed while the plugin unloads counts its reserve until the next balance read", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  await writeState("credit.json", { left: 100, total: 200, checkedAt: Date.now() });
  // Another session's claim holds this process's queue.
  let release!: () => void;
  (globalThis as any)[sharedKey] = { attemptedAt: Date.now(), claims: new Promise<void>((resolve) => (release = resolve)) };
  const { prompt, stop } = await fixture();
  const started = prompt(opus);
  await stop();
  release();
  expect(await started).toEqual(opus);
  expect(await runningTurns()).toEqual([]);
  const [name] = (await readdir(stateDir())).filter((file) => file.startsWith("turn-"));
  expect(await readState(name)).toEqual({ finishedAt: Date.now(), spent: 2 });
});

test("a prompt the plugin can't check still runs on its own model", async () => {
  const { prompt, start, breakSessions } = await fixture();
  breakSessions();
  expect(await prompt(opus)).toEqual(opus);
  await start();
  expect(error.mock.calls.map(([message]) => message)).toEqual([
    "[grant-fallback] Could not check a prompt of ses_1 against the grant's credit; it runs on its current model",
    "[grant-fallback] Could not check an execution of ses_1 against the grant's credit",
  ]);
});

test("a refusal the plugin can't act on keeps OpenCode's own retry decision", async () => {
  const { decide, breakSessions, switched } = await fixture();
  breakSessions();
  const backoff = { retry: true, delay: 2000 };
  expect(await decide(opus, exhausted[0], { decision: backoff })).toEqual(backoff);
  expect(switched).toEqual([]);
  expect(error.mock.calls.map(([message]) => message)).toEqual([
    "[grant-fallback] Could not move ses_1 to claude-agent/opus; OpenCode's own retry decision stands",
  ]);
});

test("a grant model with nowhere to move stays on the grant and reserves the Opus amount", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  const fable = { providerID: "anthropic-grant", id: "claude-fable-5-2" };
  await writeState("credit.json", { left: 1, total: 200, checkedAt: Date.now() });
  const { prompt } = await fixture();
  expect(await prompt(fable)).toEqual(fable);
  expect(await runningTurns()).toEqual([{ startedAt: Date.now(), reserve: 2 }]);
  expect(warn).toHaveBeenCalledWith(
    "[grant-fallback] anthropic-grant/claude-fable-5-2 can spend $1.00 more, but a turn reserves $2.00; it has no subscription model, so the turn stays on the grant",
  );
});

test("without a balance read since the refusal, grant turns start on the subscription for an hour", async () => {
  const { decide, prompt, switched } = await fixture();
  const astra = { providerID: "openai", id: "gpt-6.3-astra" };
  setSystemTime(new Date(2026, 11, 15, 9));
  await decide(opus, exhausted[1]);
  setSystemTime(new Date(2026, 11, 15, 9, 59));
  expect(await prompt(opus, "ses_2")).toEqual(movedOpus);
  expect(await prompt(astra, "ses_3")).toEqual(astra);
  setSystemTime(new Date(2026, 11, 15, 10));
  expect(await prompt(opus, "ses_4")).toEqual(opus);
  expect(switched).toHaveLength(2);
  await writeFile(join(stateDir(), "refused.json"), "garbled");
  expect(await prompt(opus, "ses_5")).toEqual(opus);
  await refreshed();
  expect(warn.mock.calls.some(([message]) => String(message).includes("Could not read the grant's credit through CodexBar"))).toBe(true);
});

test("every copy of the plugin sees a refusal, as each project directory and process loads its own", async () => {
  const [first, second] = [await fixture(), await fixture()];
  await first.decide(haiku, exhausted[0]);
  expect(await second.prompt(haiku)).toEqual({ providerID: "claude-agent", id: "haiku", variant: "low" });
});

test("a stale balance is read again in the background, and an old one decides nothing", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  const { prompt } = await fixture();
  await codexbar("$150.00 of $200.00 left · Expires Jan 3, 2027 (UTC)");
  await writeState("credit.json", { left: 0, total: 200, checkedAt: Date.now() - 7 * 60 * 60_000 });
  expect(await prompt(opus)).toEqual(opus);
  await refreshed();
  expect(await readState("credit.json")).toEqual({ left: 150, total: 200, checkedAt: Date.now() });
  // Under six hours old it still decides, and a read within five minutes is not repeated.
  await codexbar("$0.00 of $200.00 left · Expires Jan 3, 2027 (UTC)");
  await writeState("credit.json", { left: 0, total: 200, checkedAt: Date.now() - 6 * 60_000 });
  expect(await prompt(opus, "ses_2")).toEqual(movedOpus);
  expect(refreshed()).toBeUndefined();
  setSystemTime(new Date(2026, 11, 15, 9, 5));
  await prompt(opus, "ses_3");
  await refreshed();
  expect((await readState("credit.json")).checkedAt).toBe(Date.now());
});

test("a slow balance read doesn't replace a newer one from another process", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  const newer = { left: 120, total: 200, checkedAt: Date.now() + 1 };
  await writeFile(join(root, "newer.json"), JSON.stringify(newer));
  process.env.CODEXBAR_RACE = join(root, "newer.json");
  await codexbar("$150.00 of $200.00 left · Expires Jan 3, 2027 (UTC)");
  await writeState("credit.json", { left: 150, total: 200, checkedAt: Date.now() - 10 * 60_000 });
  await (await fixture()).prompt(haiku);
  await refreshed();
  expect(await readState("credit.json")).toEqual(newer);
});

test.each([
  ["$1,234.50 of $2,000.00 left · Expires Jan 3, 2027 (UTC)", { left: 1234.5, total: 2000 }, undefined],
  [undefined, { left: 0, total: 0 }, "CodexBar reports no active promotional credit"],
  ["Prepaid balance $158.81", undefined, "Could not read the grant's credit through CodexBar"],
])("CodexBar's promotional tranche %p is read as %p", async (description, credit, warning) => {
  setSystemTime(new Date(2026, 11, 15, 9));
  const { prompt } = await fixture();
  await codexbar(description);
  await prompt(haiku);
  await refreshed();
  if (credit === undefined) expect(await readFile(join(stateDir(), "credit.json"), "utf8").catch(() => undefined)).toBeUndefined();
  else expect(await readState("credit.json")).toEqual({ ...credit, checkedAt: Date.now() });
  if (warning === undefined) expect(warn).not.toHaveBeenCalled();
  else expect(String(warn.mock.calls[0][0])).toContain(warning);
});

test("running out of credit notifies once, and again only after the credit renews", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  const { decide, prompt } = await fixture();
  await writeState("credit.json", { left: 1, total: 200, checkedAt: Date.now() });
  await prompt(opus);
  expect(await notifications()).toHaveLength(1);
  // Haiku still fits, which renews nothing.
  expect(await prompt(haiku, "ses_2")).toEqual(haiku);
  await decide(opus, exhausted[0]);
  for (const day of [16, 17, 18]) {
    setSystemTime(new Date(2026, 11, day, 9));
    await writeState("credit.json", { left: 0, total: 0, checkedAt: Date.now() });
    expect(await prompt(opus)).toEqual(movedOpus);
  }
  expect(await notifications()).toHaveLength(1);
  setSystemTime(new Date(2027, 0, 3, 9));
  await writeState("credit.json", { left: 200, total: 200, checkedAt: Date.now() });
  expect(await prompt(opus, "ses_3")).toEqual(opus);
  await writeState("credit.json", { left: 0, total: 200, checkedAt: Date.now() });
  expect(await prompt(opus, "ses_4")).toEqual(movedOpus);
  expect(await notifications()).toEqual([
    "Anthropic grant credit low|anthropic-grant/claude-opus-5-6 can spend $1.00 more, but a turn reserves $2.00, so its turns start on claude-agent/opus until the credit renews.",
    "Anthropic grant credit low|anthropic-grant/claude-opus-5-6 has no credit left, so its turns start on claude-agent/opus until the credit renews.",
  ]);
});

test("a refusal while the balance on file is still high doesn't hide the next time the credit runs out", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  await writeState("credit.json", { left: 200, total: 200, checkedAt: Date.now() });
  const { decide, prompt } = await fixture();
  await decide(opus, exhausted[0]);
  for (const [day, left, count] of [[16, 0, 1], [17, 200, 1], [18, 0, 2]]) {
    setSystemTime(new Date(2026, 11, day, 9));
    await writeState("credit.json", { left, total: 200, checkedAt: Date.now() });
    await prompt(opus, `ses_${day}`);
    expect(await notifications()).toHaveLength(count);
  }
});

test("a failed shared reservation notifies daily, but not while the grant is known to be empty", async () => {
  await predator("exit 1");
  const { prompt } = await fixture();
  for (const day of [15, 16]) {
    setSystemTime(new Date(2026, 11, day, 9));
    await writeState("credit.json", { left: 100, total: 200, checkedAt: Date.now() });
    for (const session of ["ses_1", "ses_2"]) expect(await prompt(opus, session)).toEqual(movedOpus);
  }
  const unavailable =
    "Anthropic grant unavailable|anthropic-grant/claude-opus-5-6 could not reserve shared credit, so this turn starts on claude-agent/opus.";
  expect(await notifications()).toEqual([unavailable, unavailable]);
  await writeState("credit.json", { left: 0, total: 0, checkedAt: Date.now() });
  await prompt(opus);
  // After a night asleep the balance is too old to decide, so the turn tries to reserve.
  setSystemTime(new Date(2026, 11, 17, 9));
  expect(await prompt(opus)).toEqual(movedOpus);
  await refreshed();
  expect((await notifications()).filter((line) => !line.includes("unreadable"))).toHaveLength(3);
});

test("a stale balance on Predator doesn't use up the notification for running out of credit", async () => {
  await predator(`echo '{"hold":"no current promotional balance"}'`);
  setSystemTime(new Date(2026, 11, 15, 9));
  await codexbar("$150.00 of $200.00 left · Expires Jan 3, 2027 (UTC)");
  await writeState("credit.json", { left: 150, total: 200, checkedAt: Date.now() - 8 * 60 * 60_000 });
  const { prompt } = await fixture();
  expect(await prompt(opus)).toEqual(movedOpus);
  await refreshed();
  await writeState("credit.json", { left: 0, total: 200, checkedAt: Date.now() });
  expect(await prompt(opus, "ses_2")).toEqual(movedOpus);
  expect((await notifications()).map((line) => line.split("|")[0])).toEqual(["Anthropic grant unavailable", "Anthropic grant credit low"]);
});

test("a balance CodexBar can't read shows a daily notification once no balance decides turns", async () => {
  setSystemTime(new Date(2026, 11, 15, 9));
  await codexbarFails("Claude Console session expired");
  await writeState("credit.json", { left: 150, total: 200, checkedAt: Date.now() - 5 * 60 * 60_000 });
  const { prompt, decide } = await fixture();
  // A five-hour-old balance still decides, so a failed read only logs why.
  expect(await prompt(opus)).toEqual(opus);
  await refreshed();
  expect(String(warn.mock.calls[0][1])).toBe("Error: Claude Console session expired");
  expect(await notifications()).toEqual([]);
  setSystemTime(new Date(2026, 11, 15, 10, 5));
  await prompt(opus, "ses_2");
  await refreshed();
  setSystemTime(new Date(2026, 11, 15, 10, 10));
  await prompt(opus, "ses_3");
  await refreshed();
  // A move the same day still shows its own notification.
  await decide(opus, exhausted[0]);
  expect(await notifications()).toEqual([
    "Anthropic grant credit unreadable|CodexBar hasn't read the Claude Platform credit for 6 hours: Claude Console session expired. Until it can, grant turns move to the Claude subscription only after the grant refuses one.",
    "Anthropic grant out of credit|anthropic-grant/claude-opus-5-6 moved to claude-agent/opus. Grant sessions keep moving to the Claude subscription until the credit renews.",
  ]);
});

test("a failed notification still moves the session and is tried again on the next move", async () => {
  const { decide, switched } = await fixture();
  process.env.NOTIFY_EXIT = "1";
  expect(await decide(opus, exhausted[0])).toEqual({ retry: true, delay: 0 });
  expect(switched).toHaveLength(1);
  expect(error).toHaveBeenCalledTimes(1);
  expect(String(error.mock.calls[0][0])).toContain("Could not show a notification");
  process.env.NOTIFY_EXIT = "0";
  await decide(opus, exhausted[0]);
  expect(await notifications()).toHaveLength(2);
  expect(error).toHaveBeenCalledTimes(1);
});
