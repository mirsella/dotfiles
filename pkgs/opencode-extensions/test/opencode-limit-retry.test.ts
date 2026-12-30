import { afterAll, afterEach, beforeAll, beforeEach, expect, jest, setSystemTime, spyOn, test } from "bun:test";
import { Database } from "bun:sqlite";
import { spawn, type ChildProcess } from "node:child_process";
import { chmod, mkdir, mkdtemp, readdir, readFile, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { existsSync, readFileSync } from "node:fs";
import plugin from "../plugins/opencode-limit-retry";

const now = Date.parse("2026-12-10T13:00:00.000Z");
const realParent = process.ppid;
const realHome = process.env.HOME;
const realPath = process.env.PATH;
const sharedKey = Symbol.for("local.opencode-limit-retry.resume.v3");
let root: string;
// T3's data directory, holding its state database.
let base: string;
let state: string;
// Where the fake T3 CLI logs its calls and reads how to behave.
let fake: string;
// Stand in for `t3 serve` and the process launcher it runs, the parent of the OpenCode server T3 starts.
let t3: ChildProcess;
let launcher: number;
// Launchers that are not T3's: one run by `t3 serve` under another name, one run by a `serve` that is not T3,
// and one whose T3 server is gone.
let otherLauncher: number;
let impostor: ChildProcess;
let impostorLauncher: number;
let orphan: ChildProcess;

const setParent = (pid: number) => Object.defineProperty(process, "ppid", { value: pid, configurable: true });

async function processId(pid: number) {
  const stat = await readFile(`/proc/${pid}/stat`, "utf8");
  return `${pid}-${stat.slice(stat.lastIndexOf(")") + 2).split(" ")[19]}`;
}

// A `serve` process named `name` that runs one `__process-launcher` per entry of `launchers`, named by it.
// Detached, so afterAll can kill each process group, `sleep` included.
async function fakeServe(name: string, ...launchers: string[]) {
  const script = launchers.map((launcher) => `exec -a ${launcher} bash -c "sleep 600; :" __process-launcher & echo $!; `).join("");
  const serve = spawn("bash", ["-c", `${script}wait`, "serve", "--base-dir", base], { stdio: ["ignore", "pipe", "ignore"], argv0: name, detached: true });
  let out = "";
  for await (const chunk of serve.stdout!) if ((out += chunk).split("\n").length > launchers.length) break;
  return { serve, launchers: out.trim().split("\n").map(Number) };
}

beforeAll(async () => {
  root = await mkdtemp(join(tmpdir(), "limit-retry-"));
  base = join(root, "t3");
  const cli = join(root, "bin/t3");
  await mkdir(join(root, "bin"));
  await writeFile(
    cli,
    // Build sandboxes have no /usr/bin/env.
    `#!${Bun.which("bash")}
echo "$*" >> "$FAKE_T3/calls"
case "$2" in
  send)
    # Hangs once, with a child in its process group and one that left it, both holding its output open.
    if [ -e "$FAKE_T3/send-hang" ]; then
      sleep 600 & echo $! > "$FAKE_T3/grouped"
      set -m; sleep 600 & echo $! > "$FAKE_T3/escaped"; set +m
      rm "$FAKE_T3/send-hang"
      exec sleep 600
    fi
    [ ! -e "$FAKE_T3/send-loses-state" ] || rm -r "$XDG_STATE_HOME/opencode/limit-resume"
    exit "$(cat "$FAKE_T3/send-status" 2>/dev/null || echo 0)" ;;
esac
`,
  );
  await chmod(cli, 0o755);
  await writeFile(join(root, "bin/notify-send"), `#!${Bun.which("bash")}\nprintf '%s\\n' "$@" >> "$FAKE_T3/notified"\n`, { mode: 0o755 });
  process.env.PATH = `${join(root, "bin")}:${realPath}`;
  await mkdir(join(base, "userdata"), { recursive: true });
  const db = new Database(database());
  db.run("create table orchestration_v2_projection_provider_threads (provider_thread_id text primary key, thread_id text, payload_json text not null)");
  db.run("create table orchestration_v2_projection_threads (thread_id text primary key, archived_at text, deleted_at text, payload_json text not null)");
  db.run("create table orchestration_v2_projection_runs (run_id text primary key, thread_id text not null, ordinal integer not null, status text not null, payload_json text not null)");
  db.run("create table orchestration_v2_projection_runtime_requests (runtime_request_id text primary key, thread_id text not null, status text not null)");
  const row = db.query("insert into orchestration_v2_projection_provider_threads values (?, ?, ?)");
  // T3 can keep several provider threads for one session, all of the same thread.
  row.run("pt_1", "thread_1", JSON.stringify({ nativeThreadRef: { driver: "opencode", nativeId: "ses_1" } }));
  row.run("pt_2", "thread_1", JSON.stringify({ nativeThreadRef: { driver: "opencode", nativeId: "ses_1" } }));
  // Another driver's native id that happens to match.
  row.run("pt_codex", "thread_codex", JSON.stringify({ nativeThreadRef: { driver: "codex", nativeId: "ses_1" } }));
  row.run("pt_3", "thread_3", JSON.stringify({ nativeThreadRef: { driver: "opencode", nativeId: "ses_3" } }));
  for (const thread of ["thread_4a", "thread_4b"]) row.run(`pt_${thread}`, thread, JSON.stringify({ nativeThreadRef: { driver: "opencode", nativeId: "ses_4" } }));
  db.close();

  ({ serve: t3, launchers: [launcher, otherLauncher] } = await fakeServe(cli, cli, "bash"));
  ({ serve: impostor, launchers: [impostorLauncher] } = await fakeServe("bash", cli));
  orphan = spawn("bash", ["-c", "sleep 600; :", "__process-launcher"], { stdio: "ignore", argv0: cli, detached: true });
  await new Promise((resolve) => orphan.once("spawn", resolve));
});

afterAll(async () => {
  for (const group of [t3, impostor, orphan]) process.kill(-group.pid!);
  setParent(realParent);
  process.env.PATH = realPath;
  await rm(root, { recursive: true, force: true });
});

beforeEach(async () => {
  state = await mkdtemp(join(root, "state-"));
  fake = await mkdtemp(join(root, "fake-"));
  process.env.HOME = fake;
  process.env.XDG_STATE_HOME = state;
  process.env.FAKE_T3 = fake;
  thread();
  delete (globalThis as Record<symbol, unknown>)[sharedKey];
  setParent(launcher);
  jest.useFakeTimers({ now });
});

afterEach(() => {
  if (realHome === undefined) delete process.env.HOME;
  else process.env.HOME = realHome;
  jest.useRealTimers();
  setSystemTime();
  jest.restoreAllMocks();
});

const database = () => join(base, "userdata/statev2.sqlite");
type Run = { id: string; status: string; started?: boolean };
const limited: Run = { id: "run_1", status: "failed" };

// Sets what T3's database says of a thread, with its runs oldest first.
function thread({ runs = [limited], request = "resolved", archived = false, deleted = false, settled = false } = {}, id = "thread_1") {
  const db = new Database(database());
  db.transaction(() => {
    for (const table of ["threads", "runs", "runtime_requests"]) db.query(`delete from orchestration_v2_projection_${table} where thread_id = ?`).run(id);
    const at = new Date(now).toISOString();
    db.query("insert into orchestration_v2_projection_threads values (?, ?, ?, ?)").run(id, archived ? at : null, deleted ? at : null, JSON.stringify({ title: "Arena art", settledOverride: settled ? "settled" : null }));
    for (const [i, run] of runs.entries())
      db.query("insert into orchestration_v2_projection_runs values (?, ?, ?, ?, ?)").run(run.id, id, i + 1, run.status, JSON.stringify({ startedAt: run.started === false ? null : at }));
    db.query("insert into orchestration_v2_projection_runtime_requests values (?, ?, ?)").run(`request_${id}`, id, request);
  })();
  db.close();
}
const calls = async () => (await readFile(join(fake, "calls"), "utf8").catch(() => "")).split("\n").filter(Boolean);
const sends = async () => (await calls()).filter((call) => call.startsWith("thread send"));
const notified = async () => (await readFile(join(fake, "notified"), "utf8").catch(() => "")).split("\n").filter(Boolean);
const send = (thread = "thread_1") => `thread send ${thread} Continue where you left off. --base-dir ${base}`;

async function fixture(session: Record<string, any> = {}) {
  const events: any[] = [];
  let wake = () => {};
  const info = { id: "ses_1", title: "Session title", model: { providerID: "claude-agent", id: "opus" }, ...session };
  const ctx = {
    session: { hook: async () => {}, get: async () => info },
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
  const fail = async (message: string, created = Date.now(), error: Record<string, unknown> = {}) => {
    events.push({ type: "session.execution.failed", created, data: { sessionID: info.id, error: { type: "unknown", message, ...error } } });
    wake();
    await settle();
  };
  return { fail, dispose };
}

// The plugin's file I/O and T3 CLI calls are real, which fake timers do not advance.
async function settle() {
  for (let i = 0; i < 100; i++) await stat(state);
}

async function until(check: () => boolean | Promise<boolean>) {
  for (let i = 0; i < 2_000; i++) {
    if (await check()) return;
    await Bun.spawn(["true"]).exited;
  }
  throw new Error(`timed out; logs: ${logs().join("\n")}`);
}

const logFile = () => join(state, "opencode/limit-retry.log");
const logs = () => (existsSync(logFile()) ? readFileSync(logFile(), "utf8").split("\n") : []);
const logged = (pattern: RegExp) => until(() => logs().some((line) => pattern.test(line)));

async function advance(ms: number) {
  jest.advanceTimersByTime(ms);
  await settle();
}

const dir = () => join(state, "opencode/limit-resume");
const stateFile = (sessionID = "ses_1") => join(dir(), `${sessionID}.json`);
const pending = async (sessionID = "ses_1") => JSON.parse(await readFile(stateFile(sessionID), "utf8"));
const files = () => readdir(dir()).catch(() => []);
const exists = (file: string) => stat(file).then(
  () => true,
  () => false,
);
const entry = (fields: object = {}) => ({ thread: "thread_1", run: "run_1", baseDir: base, resetAt: now - 3_600_000, failedAt: now - 7_200_000, ...fields });

async function save(name: string, value: object) {
  await mkdir(dir(), { recursive: true });
  await writeFile(join(dir(), name), JSON.stringify(value));
}

const localeText = (iso: string) => new Date(iso).toLocaleString(undefined, { timeZoneName: "short" });
const message = "You've hit your 5-hour limit · resets 3:20pm (Europe/Paris) Resets at 12/10/2026, 3:20:00 PM GMT+1.";

test("a Claude usage limit makes T3 continue the thread a minute after the reset", async () => {
  const { fail, dispose } = await fixture();
  // 15:20 GMT+1 is 14:20Z, 80 minutes after now.
  await fail(message);
  await logged(/Will resume thread thread_1/);
  expect(await pending()).toEqual(entry({ resetAt: Date.parse("2026-12-10T14:20:00.000Z"), failedAt: now }));
  expect(await calls()).toEqual([]);

  await advance(80 * 60_000);
  expect(await sends()).toEqual([]);
  await advance(60_000);
  await logged(/Resumed thread thread_1/);
  expect(await sends()).toEqual([send()]);
  expect(await files()).toEqual([]);
  dispose();
});

test.each([true, false])("a bare CLIProxy 5h error uses the linked reset; manual resend: %s", async (manual) => {
  await mkdir(join(fake, ".cliproxy-rs"));
  await writeFile(join(fake, ".cliproxy-rs/gateway.json"), '{"predator":true}');
  const helper = join(fake, ".nix-profile/bin/host-tools");
  await mkdir(join(fake, ".nix-profile/bin"), { recursive: true });
  const resetAt = now + 3 * 3_600_000;
  await writeFile(helper, `#!${Bun.which("bash")}\n[[ "$*" == "cliproxy claude-reset" ]] && echo ${resetAt / 1000}\n`, { mode: 0o755 });
  const { fail, dispose } = await fixture();
  await fail("API Error: Request rejected (429) · 5-hour limit exceeded.");
  await logged(/Will resume thread thread_1/);
  expect((await pending()).resetAt).toBe(resetAt);
  if (manual) thread({ runs: [limited, { id: "run_2", status: "failed" }] });
  await advance(resetAt - now);
  expect(await sends()).toEqual([]);
  await advance(60_000);
  await logged(manual ? /Skipped resuming/ : /Resumed thread/);
  expect(await sends()).toEqual(manual ? [] : [send()]);
  dispose();
});

test("the reset comes from Claude's zoned text, then its locale-formatted one, and must be plausible", async () => {
  for (const [text, resetAt, clock] of [
    ["You've hit your weekly limit · resets Dec 14, 9pm (Europe/Paris)", "2026-12-14T20:00:00.000Z"],
    // A time-only reset already past today means tomorrow.
    ["You've hit your 5-hour limit · resets 9am (Europe/Paris)", "2026-12-11T08:00:00.000Z"],
    // One that passed within the hour means the limit outlasted it a little: try again in 15 minutes.
    ["You've hit your 5-hour limit · resets 1:30pm (Europe/Paris)", "2026-12-10T13:15:00.000Z"],
    // Also when it passed yesterday, just before midnight.
    ["You've hit your 5-hour limit · resets 11:30pm (Europe/Paris)", "2026-12-10T23:25:00.000Z", "2026-12-10T23:10:00.000Z"],
    // Day-first locales would otherwise read this as October 12.
    ["You've hit your 5-hour limit · resets 3:20pm (Europe/Paris) Resets at 10/12/2026 15:20:00.", "2026-12-10T14:20:00.000Z"],
    // Without the zoned text, the exact time counts only in this process's own format.
    [`Claude Code subscription limit reached. Resets at ${localeText("2026-12-10T14:20:00.000Z")}.`, "2026-12-10T14:20:00.000Z"],
    ["Claude Code subscription limit reached. Resets at 2026-12-10T14:20:00.000Z.", undefined],
    [`Claude Code subscription limit reached. Resets at ${localeText("2025-12-10T14:20:00.000Z")}.`, undefined],
  ] as [string, string | undefined, string?][]) {
    setSystemTime(new Date(clock ?? now));
    delete (globalThis as Record<symbol, unknown>)[sharedKey];
    await rm(logFile(), { force: true });
    await rm(stateFile(), { force: true });
    const { fail, dispose } = await fixture();
    await fail(text);
    await logged(/Will resume|No usable reset/);
    expect((await pending().catch(() => ({}))).resetAt).toBe(resetAt && Date.parse(resetAt));
    // Only a limit without a usable reset is never resumed.
    if (resetAt === undefined) await until(async () => (await notified()).includes("Thread not resumed: Arena art"));
    else expect(await notified()).toEqual([]);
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
    delete (globalThis as Record<symbol, unknown>)[sharedKey];
    await rm(logFile(), { force: true });
    const { fail, dispose } = await fixture();
    await fail(text, now, { type: "provider.quota", status: 429, ...(retryAfterMs && { retryAfterMs }) });
    await logged(/Will resume/);
    expect((await pending()).resetAt).toBe(resetAt);
    dispose();
  }
});

test("a resume due while the machine slept runs soon after it wakes", async () => {
  const { fail, dispose } = await fixture();
  await fail(message);
  await logged(/Will resume/);
  // Timers stop while suspended: the wall clock jumps past the reset while they barely move.
  setSystemTime(new Date(now + 3 * 3_600_000));
  await advance(60_000);
  await logged(/Resumed thread thread_1/);
  expect(await sends()).toEqual([send()]);
  dispose();
});

test("a thread continued, archived, deleted, settled or waiting on a question since its limit is not resumed", async () => {
  for (const state of [
    // Someone continued it, or T3 recovered it itself, and the new run is still going or done.
    { runs: [limited, { id: "run_2", status: "running" }] },
    { runs: [limited, { id: "run_2", status: "completed" }] },
    // The new run hit the limit again; its own failure schedules its own resume.
    { runs: [limited, { id: "run_2", status: "failed" }] },
    { archived: true },
    { deleted: true },
    { settled: true },
    // T3 would take the message as the answer.
    { request: "pending" },
  ]) {
    await rm(logFile(), { force: true });
    await save("ses_1.json", entry());
    const { dispose } = await fixture();
    thread(state);
    await advance(30_000);
    await logged(/Skipped resuming thread thread_1/);
    expect(await sends()).toEqual([]);
    expect(await files()).toEqual([]);
    dispose();
  }
});

test.each(["queued", "cancelled"])("a message queued behind the limit and %s when it resets does not stop the resume", async (status) => {
  const { fail, dispose } = await fixture();
  // T3 may still show the limited run as running when OpenCode reports its failure.
  thread({ runs: [{ id: "run_1", status: "running" }, { id: "run_2", status: "queued", started: false }] });
  await fail(message);
  await logged(/Will resume thread thread_1/);
  expect((await pending()).run).toBe("run_1");

  thread({ runs: [limited, { id: "run_2", status, started: false }] });
  await advance(81 * 60_000);
  await logged(/Resumed thread thread_1/);
  expect(await sends()).toEqual([send()]);
  dispose();
});

test("other failures, subagents, other providers and sessions no thread shows are ignored", async () => {
  for (const [session, text, error] of [
    [{}, "Provider returned 500", {}],
    // An empty balance is quota too, but it never resets.
    [{}, "Insufficient balance", { type: "provider.quota", status: 402, retryAfterMs: 60_000 }],
    [{ parentID: "ses_0" }, message, {}],
    [{ model: { providerID: "anthropic", id: "opus" } }, message, {}],
    [{ model: undefined }, message, {}],
    // T3 runs sessions of its own, such as for titles.
    [{ id: "ses_2" }, message, {}],
    // Which of two threads to continue is a guess.
    [{ id: "ses_4" }, message, {}],
  ] as const) {
    const { fail, dispose } = await fixture(session);
    await fail(text, Date.now(), error);
    expect(await files()).toEqual([]);
    expect(await calls()).toEqual([]);
    dispose();
  }
  // Two threads show ses_4, and none shows ses_2.
  expect(logs().filter(Boolean).map((line) => line.replace(/^\S+ /, ""))).toEqual(["ses_2", "ses_4"].map((id) => `No single T3 thread shows ${id}; not resuming it`));
  expect(await notified()).toEqual([]);
});

test("a failure seen by several OpenCode instances is resumed once", async () => {
  const a = await fixture();
  const b = await fixture();
  await Promise.all([a.fail(message, now), b.fail(message, now)]);
  await logged(/Will resume/);
  await advance(81 * 60_000);
  await logged(/Resumed thread thread_1/);
  await settle();
  expect(await calls()).toEqual([send()]);
  a.dispose();
  b.dispose();
});

test("another instance resumes a failure after the instance that saw it is disposed", async () => {
  const a = await fixture();
  const b = await fixture();
  await a.fail(message, now);
  await logged(/Will resume/);
  a.dispose();
  await advance(81 * 60_000);
  await logged(/Resumed thread thread_1/);
  expect(await sends()).toEqual([send()]);
  b.dispose();
});

test("a later OpenCode server resumes what earlier ones saved or left half done", async () => {
  // A dead server's claim goes back and is resumed; its partial write is removed.
  const dead = `${process.pid}-1`;
  thread({ runs: [{ id: "run_3", status: "failed" }] }, "thread_3");
  await save("ses_1.json", entry());
  await save(`ses_3.json.${dead}.0123abcd.claim`, entry({ thread: "thread_3", run: "run_3" }));
  await save(`ses_3.json.${dead}.0123abcd.tmp`, entry({ thread: "thread_3", run: "run_3" }));
  const a = await fixture();
  const b = await fixture();
  await advance(29_000);
  expect(await sends()).toEqual([]);
  await advance(1_000);
  // The fake CLI records a send before the plugin removes its claim, so wait for the plugin's own word.
  await until(async () => logs().filter((line) => /Resumed thread/.test(line)).length === 2);
  await settle();
  expect((await sends()).sort()).toEqual([send(), send("thread_3")]);
  expect(await files()).toEqual([]);
  a.dispose();
  b.dispose();
});

test("claims of a live OpenCode server are left to it", async () => {
  const live = await processId(launcher);
  await save(`ses_1.json.${live}.0123abcd.claim`, entry());
  const { dispose } = await fixture();
  await advance(60_000);
  expect(await calls()).toEqual([]);
  expect(await files()).toEqual([`ses_1.json.${live}.0123abcd.claim`]);
  dispose();
});

test("a failed T3 CLI call is retried, then dropped", async () => {
  await writeFile(join(fake, "send-status"), "1");
  await save("ses_1.json", entry());
  const { dispose } = await fixture();
  await advance(30_000);
  await logged(/Could not resume thread thread_1; retrying in 5 minutes/);
  expect((await pending()).attempts).toBe(1);
  expect(await notified()).toEqual([]);

  await writeFile(join(fake, "send-status"), "0");
  await advance(5 * 60_000);
  await logged(/Resumed thread thread_1/);
  expect(await files()).toEqual([]);
  dispose();

  await rm(logFile(), { force: true });
  await writeFile(join(fake, "send-status"), "1");
  await save("ses_1.json", entry({ attempts: 11 }));
  const again = await fixture();
  await advance(30_000);
  await logged(/Dropped the resume for thread thread_1 after 12 failed attempts/);
  expect(await files()).toEqual([]);
  await until(async () => (await notified()).includes("Thread not resumed: Arena art"));
  expect(await notified()).toContain("--expire-time=0");
  again.dispose();
});

test("a T3 CLI call that hangs is stopped with what it started, then retried", async () => {
  await writeFile(join(fake, "send-hang"), "");
  await save("ses_1.json", entry());
  const { dispose } = await fixture();
  await advance(30_000);
  // Hanging, with what it started running and the marker that makes it hang consumed.
  await until(async () => !(await exists(join(fake, "send-hang"))));
  await advance(60_000);
  await logged(/Could not resume thread thread_1; retrying in 5 minutes/);
  await advance(5 * 60_000);
  await logged(/Resumed thread thread_1/);
  expect(await sends()).toEqual([send(), send()]);
  const pid = async (name: string) => Number(await readFile(join(fake, name), "utf8"));
  const alive = (pid: number) => existsSync(`/proc/${pid}`) && !readFileSync(`/proc/${pid}/stat`, "utf8").includes(") Z ");
  // What stayed in the group is stopped; what left it no longer holds the call up.
  expect(alive(await pid("grouped"))).toBe(false);
  process.kill(await pid("escaped"), "SIGKILL");
  dispose();
});

test("a failed resume whose retry cannot be saved is reported", async () => {
  await writeFile(join(fake, "send-status"), "1");
  await writeFile(join(fake, "send-loses-state"), "");
  await save("ses_1.json", entry());
  const { dispose } = await fixture();
  await advance(30_000);
  await until(async () => (await notified()).includes("Thread not resumed: Arena art"));
  dispose();
});

test("finding the thread of a limited session is retried", async () => {
  spyOn(Database.prototype, "query").mockImplementationOnce(() => {
    throw new Error("database is locked");
  });
  const { fail, dispose } = await fixture();
  await fail(message);
  // The retry's timer starts once the failed read throws; step the clock until it has run.
  await until(() => {
    jest.advanceTimersByTime(1_000);
    return logs().some((line) => /Will resume thread thread_1/.test(line));
  });
  expect(Date.now() - now).toBeGreaterThanOrEqual(10_000);
  expect((await pending()).run).toBe("run_1");
  dispose();
});

test("a limited thread that cannot be found in T3's database is reported", async () => {
  // As when a T3 update changes the tables.
  spyOn(Database.prototype, "query").mockImplementation(() => {
    throw new Error("no such table");
  });
  const { fail, dispose } = await fixture();
  await fail(message);
  await until(async () => {
    jest.advanceTimersByTime(1_000);
    return (await notified()).includes("Thread not resumed: Session title");
  });
  expect(logs().join("\n")).toContain("Could not schedule a resume for ses_1: Error: no such table");
  dispose();
});

test("unreadable and long-overdue saved resumes are cleared", async () => {
  await mkdir(dir(), { recursive: true });
  await writeFile(stateFile(), "{");
  await save("ses_3.json", entry({ thread: "thread_3", baseDir: join(root, "gone-t3"), resetAt: now - 46 * 24 * 3_600_000 }));
  const { dispose } = await fixture();
  await logged(/Dropped the resume for thread thread_3: it was due long ago/);
  await logged(/Set aside .*ses_1\.json, which holds no resume/);
  await advance(60_000);
  expect(await calls()).toEqual([]);
  expect(await files()).toEqual(["ses_1.json.corrupt"]);
  dispose();
});

test("a resume replaced by a later failure waits for the later reset", async () => {
  const { fail, dispose } = await fixture();
  await fail(message);
  await logged(/Will resume/);
  // Another OpenCode server saw the thread hit its limit again, with a later reset.
  const later = Date.parse("2026-12-10T16:00:00.000Z");
  await save("ses_1.json", entry({ run: "run_2", resetAt: later, failedAt: now + 1 }));
  await advance(81 * 60_000);
  await settle();
  expect(await sends()).toEqual([]);
  expect((await pending()).resetAt).toBe(later);

  thread({ runs: [limited, { id: "run_2", status: "failed" }] });
  setSystemTime(new Date(later + 60_000));
  await advance(60_000);
  await logged(/Resumed thread thread_1/);
  expect(await sends()).toEqual([send()]);
  dispose();
});

test("resumes for another T3's threads are left to it", async () => {
  await save("ses_1.json", entry({ baseDir: join(root, "other-t3") }));
  const { dispose } = await fixture();
  await advance(60_000);
  await settle();
  expect(await calls()).toEqual([]);
  expect(await pending()).toEqual(entry({ baseDir: join(root, "other-t3") }));
  dispose();
});

test("an OpenCode server T3 does not run never resumes", async () => {
  // Started directly by another process, by a launcher that is not T3's, or left by a crashed T3 server.
  for (const parent of [process.pid, otherLauncher, impostorLauncher, orphan.pid!]) {
    setParent(parent);
    await save("ses_1.json", entry());
    const { fail, dispose } = await fixture();
    await fail(message);
    await advance(82 * 60_000);
    expect(await calls()).toEqual([]);
    expect(await pending()).toEqual(entry());
    expect(dispose).toBeUndefined();
  }
});

test("a server T3 stops running before the reset leaves the resume to the next one", async () => {
  const { fail, dispose } = await fixture();
  await fail(message);
  await logged(/Will resume/);
  setParent(orphan.pid!);
  await advance(81 * 60_000);
  await settle();
  expect(await sends()).toEqual([]);
  expect((await pending()).thread).toBe("thread_1");
  dispose();
});
