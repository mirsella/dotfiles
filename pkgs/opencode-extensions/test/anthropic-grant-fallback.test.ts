import { afterEach, beforeEach, expect, setSystemTime, spyOn, test } from "bun:test";
import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import plugin from "../plugins/anthropic-grant-fallback";

const saved = { PATH: process.env.PATH, XDG_STATE_HOME: process.env.XDG_STATE_HOME };
let root: string;

// A notify-send that records each notification's summary and exits with NOTIFY_EXIT.
beforeEach(async () => {
  root = await mkdtemp(join(tmpdir(), "grant-fallback-"));
  await mkdir(join(root, "bin"));
  await writeFile(join(root, "bin/notify-send"), '#!/bin/sh\necho "$3|$4" >> "$NOTIFY_LOG"\nexit "${NOTIFY_EXIT:-0}"\n', { mode: 0o755 });
  process.env.PATH = `${join(root, "bin")}:${saved.PATH}`;
  process.env.XDG_STATE_HOME = join(root, "state");
  process.env.NOTIFY_LOG = join(root, "notifications");
});

afterEach(async () => {
  for (const [key, value] of Object.entries(saved)) {
    if (value === undefined) delete process.env[key];
    else process.env[key] = value;
  }
  delete process.env.NOTIFY_LOG;
  delete process.env.NOTIFY_EXIT;
  setSystemTime();
  await rm(root, { recursive: true, force: true });
});

const notifications = () =>
  readFile(join(root, "notifications"), "utf8").then(
    (text) => text.trim().split("\n"),
    () => [],
  );

// `decide` fails a request of a session pinned to the grant model, as T3 pins it before every turn.
// `retryAgain` fails a request built for `model` without pinning the session, as when another request of the
// step already moved it. `prompt` starts a turn on a session pinned to `model`.
async function fixture() {
  const hooks = new Map<string, (event: any) => Promise<void>>();
  let current: object | undefined;
  const switched: unknown[] = [];
  const hook = async (name: string, callback: (event: any) => Promise<void>, scope?: object) => {
    if (name === "retry") expect(scope).toEqual({ providerID: "anthropic-grant" });
    hooks.set(name, callback);
  };
  const get = async () => ({ model: current });
  const switchModel = async (input: { model: object }) => {
    switched.push(input);
    current = input.model;
  };
  await plugin.setup({ session: { hook, get, switchModel } } as any);
  expect([...hooks.keys()].sort()).toEqual(["prompt", "retry"]);
  const retryAgain = async (model: object, error: object, { attempt = 2, decision = { retry: false } as object } = {}) => {
    const event = { sessionID: "ses_1", agent: "build", model, error, attempt, decision };
    await hooks.get("retry")!(event);
    return event.decision;
  };
  const decide = (model: object, error: object, options?: { attempt?: number; decision?: object }) => {
    current = model;
    return retryAgain(model, error, options);
  };
  const prompt = async (model: object) => {
    current = model;
    await hooks.get("prompt")!({ sessionID: "ses_1", messageID: "msg_1", prompt: { text: "hi" }, delivery: "immediate" });
    return current;
  };
  return { decide, retryAgain, prompt, switched };
}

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
  const warn = spyOn(console, "warn").mockImplementation(() => {});
  const { decide, switched } = await fixture();
  expect(await decide({ providerID: "anthropic-grant", id: "claude-opus-5-5", variant: "xhigh" }, error)).toEqual({ retry: true, delay: 0 });
  expect(switched).toEqual([{ sessionID: "ses_1", model: { providerID: "claude-agent", id: "opus", variant: "xhigh" } }]);
  expect(warn).toHaveBeenCalledTimes(1);
  warn.mockRestore();
});

test("Haiku without effort keeps the subscription default", async () => {
  const warn = spyOn(console, "warn").mockImplementation(() => {});
  const { decide, switched } = await fixture();
  for (const variant of [undefined, "none"]) {
    await decide({ providerID: "anthropic-grant", id: "claude-haiku-5-5", ...(variant ? { variant } : {}) }, exhausted[0]);
  }
  expect(switched).toEqual([
    { sessionID: "ses_1", model: { providerID: "claude-agent", id: "haiku" } },
    { sessionID: "ses_1", model: { providerID: "claude-agent", id: "haiku" } },
  ]);
  warn.mockRestore();
});

test("other failures keep the grant's own retry decision", async () => {
  const { decide, switched } = await fixture();
  const opus = { providerID: "anthropic-grant", id: "claude-opus-5-5" };
  const backoff = { retry: true, delay: 2000 };
  expect(await decide(opus, { type: "provider.rate-limit", message: "Too many requests", status: 429 }, { decision: backoff })).toEqual(backoff);
  expect(await decide(opus, { type: "provider.invalid-request", message: "messages: field required", status: 400 })).toEqual({ retry: false });
  expect(switched).toEqual([]);
});

test("a spent grant model without a subscription match fails instead of retrying", async () => {
  const warn = spyOn(console, "warn").mockImplementation(() => {});
  const { decide, switched } = await fixture();
  const fable = { providerID: "anthropic-grant", id: "claude-fable-5-2" };
  expect(await decide(fable, exhausted[0], { decision: { retry: true, delay: 2000 } })).toEqual({ retry: false });
  expect(switched).toEqual([]);
  warn.mockRestore();
});

test("a request whose session another request moved retries once, then fails", async () => {
  const warn = spyOn(console, "warn").mockImplementation(() => {});
  const { decide, retryAgain, switched } = await fixture();
  const opus = { providerID: "anthropic-grant", id: "claude-opus-5-5", variant: "high" };
  // Background compaction moves the session; the step's own request then reloads it on its one retry.
  expect(await decide(opus, exhausted[0])).toEqual({ retry: true, delay: 0 });
  expect(await retryAgain(opus, exhausted[0])).toEqual({ retry: true, delay: 0 });
  // A compaction request keeps its grant model, so its next failure ends the loop.
  expect(await retryAgain(opus, exhausted[0], { attempt: 3, decision: { retry: true, delay: 0 } })).toEqual({ retry: false });
  expect(switched).toHaveLength(1);
  expect(warn).toHaveBeenCalledTimes(2);
  warn.mockRestore();
});

test("for an hour after the credit runs out, turns on the grant start on the subscription", async () => {
  const warn = spyOn(console, "warn").mockImplementation(() => {});
  const { decide, prompt, switched } = await fixture();
  const opus = { providerID: "anthropic-grant", id: "claude-opus-5-5", variant: "xhigh" };
  const astra = { providerID: "openai", id: "gpt-6.3-astra" };
  setSystemTime(new Date(2026, 11, 15, 9));
  expect(await prompt(opus)).toEqual(opus);
  await decide(opus, exhausted[1]);
  setSystemTime(new Date(2026, 11, 15, 9, 59));
  expect(await prompt(opus)).toEqual({ providerID: "claude-agent", id: "opus", variant: "xhigh" });
  expect(await prompt(astra)).toEqual(astra);
  setSystemTime(new Date(2026, 11, 15, 10));
  expect(await prompt(opus)).toEqual(opus);
  expect(switched).toHaveLength(2);
  await writeFile(join(root, "state/opencode/anthropic-grant-fallback/spent-at"), "garbled");
  expect(await prompt(opus)).toEqual(opus);
  warn.mockRestore();
});

test("every copy of the plugin sees a refusal, as each project directory and process loads its own", async () => {
  const warn = spyOn(console, "warn").mockImplementation(() => {});
  const [first, second] = [await fixture(), await fixture()];
  const haiku = { providerID: "anthropic-grant", id: "claude-haiku-5-5", variant: "low" };
  await first.decide(haiku, exhausted[0]);
  expect(await second.prompt(haiku)).toEqual({ providerID: "claude-agent", id: "haiku", variant: "low" });
  warn.mockRestore();
});

test("only the first move of each day shows a notification", async () => {
  const warn = spyOn(console, "warn").mockImplementation(() => {});
  const { decide } = await fixture();
  const opus = { providerID: "anthropic-grant", id: "claude-opus-5-5", variant: "xhigh" };
  setSystemTime(new Date(2026, 11, 15, 9));
  await decide(opus, exhausted[0]);
  await decide({ providerID: "anthropic-grant", id: "claude-haiku-5-5" }, exhausted[1]);
  expect(await notifications()).toEqual([
    "Anthropic grant out of credit|anthropic-grant/claude-opus-5-5 moved to claude-agent/opus. Grant sessions keep moving to the Claude subscription until the credit renews.",
  ]);
  setSystemTime(new Date(2026, 11, 16, 0, 5));
  await decide(opus, exhausted[0]);
  expect(await notifications()).toHaveLength(2);
  expect((await readdir(join(root, "state/opencode/anthropic-grant-fallback"))).sort()).toEqual(["notified-2026-12-16", "spent-at"]);
  warn.mockRestore();
});

test("a failed notification still moves the session and is tried again on the next move", async () => {
  const warn = spyOn(console, "warn").mockImplementation(() => {});
  const error = spyOn(console, "error").mockImplementation(() => {});
  const { decide, switched } = await fixture();
  const opus = { providerID: "anthropic-grant", id: "claude-opus-5-5" };
  process.env.NOTIFY_EXIT = "1";
  expect(await decide(opus, exhausted[0])).toEqual({ retry: true, delay: 0 });
  expect(switched).toHaveLength(1);
  expect(error).toHaveBeenCalledTimes(1);
  expect(String(error.mock.calls[0][0])).toContain("Could not show the daily out-of-credit notification");
  process.env.NOTIFY_EXIT = "0";
  await decide(opus, exhausted[0]);
  expect(await notifications()).toHaveLength(2);
  expect(error).toHaveBeenCalledTimes(1);
  warn.mockRestore();
  error.mockRestore();
});
