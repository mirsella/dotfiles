import { Plugin } from "@opencode/plugin";
import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync } from "node:fs";
import { mkdir, readdir, readFile, rename, rm, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";

// The anthropic-grant provider spends the Claude Platform promotional credit. When the credit can't cover a
// turn, the session moves to the matching Claude subscription model. The subscription only serves Claude
// Code, so the fallback is OpenCode's claude-agent driver; grant requests must never pass as Claude Code.
//
// Reserve the 90th percentile of recent turn costs, or the median when Predator predicts expiring credit. The
// credit left is CodexBar's last Claude Console balance minus what grant turns spent since that read and a
// reserve for each turn in progress, so turns that start together don't count on the same credit. A turn
// that still runs out is refused, moves, and retries its step on the subscription. A retried step reloads
// the session, but a compaction request keeps the model it was built with, so turns move before their
// first request whenever the plugin already knows the credit is gone.
//
// OpenCode loads a separate copy of this plugin for each project directory, and T3 and the TUI run separate
// processes, so the state lives in files they all share.
const grant = "anthropic-grant";
const subscription = "claude-agent";
const subscriptionModels: Record<string, string> = {
  "claude-opus-5-5": "opus",
  "claude-sonnet-5-5": "sonnet",
  "claude-haiku-5-5": "haiku",
};
// claude-agent offers these efforts on every model. The grant's Haiku adds `none`, which has no
// subscription equivalent, so it falls back to the model's default.
const subscriptionVariants = new Set(["low", "medium", "high", "xhigh", "max"]);
// The retry hook first runs for a request's second attempt.
const firstRetry = 2;
// Read the balance at most this often per process, and only while grant turns start.
const creditRefreshMs = 5 * 60_000;
// An older balance, such as one from before the machine slept, decides nothing.
const creditTrustMs = 6 * 60 * 60_000;
// Turns skip the grant for this long after a refusal, unless a later balance read shows more credit, as when
// it renews. A spend limit refuses requests while credit is left, and a few cents can't cover a request.
const refusalHoldMs = 60 * 60_000;
// A turn starts on the grant only while the credit left covers this percentage of its model's recent turns.
const coveredPercent = 90;
const keptTurnCosts = 25;
// A turn whose OpenCode process stopped never finishes; its reserve lapses after this long.
const abandonedTurnMs = 3 * 60 * 60_000;

// Anthropic answers an empty credit balance with 402 billing_error, which OpenCode reports as quota. Older
// accounts and spend limits get a 400 invalid_request_error instead, such as "Your credit balance is too low
// to access the Anthropic API" or "You have reached your specified API usage limits".
const spentCredit = /credit balance|billing|API usage limit/i;

// CodexBar's primary window is the active promotional tranche, such as "$158.80 of $200.00 left · Expires
// Jan 3, 2027 (UTC)". Its prepaid balance also counts purchased credit, which the grant must never spend.
const tranche = /^\$([\d,]+(?:\.\d+)?) of \$([\d,]+(?:\.\d+)?) left/;

type ProviderError = { type: string; message: string; status?: number; response?: { body?: string } };
type Credit = { left: number; total: number; checkedAt: number };
// A grant turn in a `turn-*.json` file until a balance read includes it: one in progress reserves its
// model's usual cost, a finished one counts what it spent.
type TurnRecord = { startedAt: number; reserve: number } | { finishedAt: number; spent: number };
// When any OpenCode process last saw the grant refuse a request for lack of credit, and the credit left
// at the balance read before it.
type Refusal = { at: number; left?: number };
type Hold = { summary: string; reason: string };

function creditSpent(error: ProviderError) {
  if (error.type === "provider.quota") return true;
  return error.type === "provider.invalid-request" && spentCredit.test(`${error.message}\n${error.response?.body ?? ""}`);
}

function subscriptionModel(model: { id: string; variant?: string }) {
  const id = subscriptionModels[model.id];
  if (id === undefined) return undefined;
  const variant = model.variant !== undefined && subscriptionVariants.has(model.variant) ? model.variant : undefined;
  return { providerID: subscription, id, ...(variant === undefined ? {} : { variant }) };
}

const run = promisify(execFile);
const home = () => process.env.HOME || homedir();
const gateway = () => existsSync(join(home(), ".cliproxy-rs/gateway.json"));

// Keep the device bearer in host-tools. Only opaque turn IDs and costs leave this process.
async function coordinate(action: string, id: string, ...amounts: number[]) {
  const { stdout } = await run(join(home(), ".nix-profile/bin/host-tools"), ["cliproxy", "grant", action, id, ...amounts.map(String)], {
    timeout: 4000,
  });
  return JSON.parse(stdout);
}

const stateDir = () => join(process.env.XDG_STATE_HOME || join(homedir(), ".local/state"), "opencode/anthropic-grant-fallback");

const missing = (error: unknown) => (error as NodeJS.ErrnoException).code === "ENOENT";

async function readState(name: string) {
  try {
    return await readFile(join(stateDir(), name), "utf8");
  } catch (error) {
    if (missing(error)) return undefined;
    throw error;
  }
}

// Other processes read these files at any moment, so each write replaces the whole file.
async function writeState(name: string, text: string) {
  await mkdir(stateDir(), { recursive: true });
  const partial = join(stateDir(), `.${name}.${randomUUID()}`);
  await writeFile(partial, text);
  await rename(partial, join(stateDir(), name));
}

// The next write replaces a garbled file.
async function readJSON(name: string): Promise<any> {
  const text = await readState(name);
  if (text === undefined) return undefined;
  try {
    return JSON.parse(text);
  } catch {
    console.warn(`[grant-fallback] Ignoring unreadable ${join(stateDir(), name)}`);
    return undefined;
  }
}

async function balances() {
  const [local, shared] = await Promise.all([readJSON("credit.json"), readJSON("shared.json")]);
  const [credit] = [local, shared?.credit]
    .filter((c): c is Credit => [c?.left, c?.total, c?.checkedAt].every(Number.isFinite) && c.checkedAt <= Date.now() + 30_000)
    .sort((a, b) => b.checkedAt - a.checkedAt);
  return { credit, shared };
}

async function storedCredit(): Promise<Credit | undefined> {
  return (await balances()).credit;
}

async function lastRefusal(): Promise<Refusal | undefined> {
  const refusal = await readJSON("refused.json");
  return Number.isFinite(refusal?.at) ? refusal : undefined;
}

// Each model's latest turn costs on the grant.
async function turnCosts(): Promise<Record<string, number[]>> {
  const costs = await readJSON("costs.json");
  if (costs === null || typeof costs !== "object" || Array.isArray(costs)) return {};
  return Object.fromEntries(Object.entries(costs).filter((entry): entry is [string, number[]] => Array.isArray(entry[1])));
}

async function recordTurnCost(modelID: string, cost: number) {
  const costs = await turnCosts();
  costs[modelID] = [...(costs[modelID] ?? []), cost].slice(-keptTurnCosts);
  await writeState("costs.json", JSON.stringify(costs));
}

// The nearest-rank percentile: the smallest value that at least `percent` of the values stay within.
function percentile(sorted: number[], percent: number) {
  return sorted.length === 0 ? 0 : sorted[Math.ceil((percent * sorted.length) / 100) - 1];
}

// What grant turns spent after `since` or reserve while in progress. Records that no longer count are
// removed; a finished turn rewrites a record removed as abandoned.
async function pendingSpend(since: number, now: number) {
  const names = await readdir(stateDir()).catch((error) => {
    if (missing(error)) return [];
    throw error;
  });
  const amounts = await Promise.all(
    names
      .filter((name) => name.startsWith("turn-"))
      .map(async (name) => {
        const turn = await readJSON(name);
        const amount = turn?.finishedAt >= since ? turn.spent : now - turn?.startedAt < abandonedTurnMs ? turn.reserve : undefined;
        if (Number.isFinite(amount)) return amount as number;
        await rm(join(stateDir(), name), { force: true });
        return 0;
      }),
  );
  return amounts.reduce((sum, amount) => sum + amount, 0);
}

async function readCredit(): Promise<Credit> {
  // Taken before the read, so a refusal or a finished turn during it still counts as newer than the balance.
  const checkedAt = Date.now();
  // Keep the native balance probe available offline or between shared readings.
  const codexbar = join(process.env.HOME || homedir(), ".local/bin/codexbar");
  // A failed read exits 1 and gives the reason in the JSON output.
  const stdout = await run(codexbar, ["usage", "--provider", "claudeplatform", "--format", "json"], { timeout: 30_000 }).then(
    (result) => result.stdout,
    (error) => {
      if (!error.stdout?.trim()) throw error;
      return error.stdout as string;
    },
  );
  const records: unknown = JSON.parse(stdout);
  const record = Array.isArray(records) ? records.find((record) => record?.provider === "claudeplatform") : undefined;
  if (record?.error) throw new Error(String(record.error.message));
  const usage = record?.usage;
  if (!usage) throw new Error(`CodexBar returned no Claude Platform usage: ${stdout.slice(0, 200)}`);
  // CodexBar leaves the window out when no promotional credit is active.
  if (!usage.primary) return { left: 0, total: 0, checkedAt };
  const match = tranche.exec(String(usage.primary.resetDescription));
  if (!match) throw new Error(`CodexBar reported promotional credit in an unknown form: ${usage.primary.resetDescription}`);
  const [left, total] = [match[1], match[2]].map((amount) => Number(amount.replaceAll(",", "")));
  return { left, total, checkedAt };
}

// Every copy of the plugin in a process shares one balance read and one queue of turn claims.
const shared = (): { attemptedAt: number; refresh?: Promise<void>; claims: Promise<unknown> } =>
  ((globalThis as any)[Symbol.for("local.anthropic-grant-fallback.v1")] ??= {
    attemptedAt: Number.NEGATIVE_INFINITY,
    claims: Promise.resolve(),
  });

function refreshCredit() {
  const state = shared();
  state.attemptedAt = Date.now();
  state.refresh ??= readCredit()
    .then(async (credit) => {
      if (credit.total === 0) console.warn("[grant-fallback] CodexBar reports no active promotional credit; grant turns start on the subscription");
      // Another process may have stored a newer read meanwhile, and pruned turn records against it.
      if (((await storedCredit())?.checkedAt ?? Number.NEGATIVE_INFINITY) > credit.checkedAt) return;
      await writeState("credit.json", JSON.stringify(credit));
    })
    .catch(async (error) => {
      console.warn("[grant-fallback] Could not read the grant's credit through CodexBar", error);
      await notifyUnreadable(error);
    })
    .catch(notifyFailed)
    .finally(() => {
      state.refresh = undefined;
    });
}

// A failed read only matters once no balance decides turns, because from then on a turn moves only after the
// grant refuses it.
async function notifyUnreadable(error: unknown) {
  const credit = await storedCredit();
  const age = credit === undefined ? undefined : Date.now() - credit.checkedAt;
  if (age !== undefined && age < creditTrustMs) return;
  const reason = (error instanceof Error ? error.message : String(error)).split("\n")[0].slice(0, 200);
  const failure =
    age === undefined
      ? "CodexBar can't read the Claude Platform credit"
      : `CodexBar hasn't read the Claude Platform credit for ${Math.floor(age / 3_600_000)} hours`;
  await notifyOncePerDay(
    "unreadable",
    "Anthropic grant credit unreadable",
    `${failure}: ${reason}. Until it can, grant turns move to the Claude subscription only after the grant refuses one.`,
  );
}

// Starts a turn on this grant model by writing its record with the model's reserve, unless it should start
// on the subscription; then also returns why. A process claims one turn at a time, so turns that start
// together see each other's reserve. A model with nowhere to move starts on the grant regardless.
type Claim = { reserve: number; hold?: Hold; ticket?: string };
function claimTurn(record: string, modelID: string, now: number, movable: boolean): Promise<Claim> {
  const state = shared();
  const claim = state.claims.then(async () => {
    const [{ credit, shared }, refusal, costs] = await Promise.all([balances(), lastRefusal(), turnCosts()]);
    const checkedAt = credit?.checkedAt ?? Number.NEGATIVE_INFINITY;
    const refusedAt = refusal?.at ?? Number.NEGATIVE_INFINITY;
    if (now - state.attemptedAt >= creditRefreshMs && (now - checkedAt >= creditRefreshMs || refusedAt > checkedAt)) refreshCredit();
    // Also prunes records that no longer count, even while no balance decides.
    const pending = await pendingSpend(Math.max(checkedAt, now - creditTrustMs), now);
    // Only the other workstation's sample is shared. Never persist it in
    // costs.json, which goes back to Predator on the next timer tick.
    const peer = shared?.peer?.[modelID];
    const recent = now - shared?.at * 1000 < creditTrustMs && Array.isArray(peer) ? peer : [];
    const samples = [...(costs[modelID] ?? []), ...recent].filter(Number.isFinite).sort((a, b) => a - b);
    let reserve = percentile(samples, coveredPercent);
    const median = percentile(samples, 50);
    const central = movable && gateway();
    const current = credit && checkedAt > refusedAt && now - checkedAt < creditTrustMs;
    const free = current ? credit.left - pending : Infinity;
    const renewed = credit !== undefined && checkedAt > refusedAt && credit.left > (refusal?.left ?? 0);
    let hold: Hold | undefined;
    if (now - refusedAt < refusalHoldMs && !renewed)
      hold = { summary: "Anthropic grant out of credit", reason: `ran out of credit ${Math.round((now - refusedAt) / 60_000)} min ago` };
    // A balance from before the last refusal decides nothing.
    else if (current) {
      // Predator may choose the median for expiring credit. The local balance
      // still protects against a newer refusal or spending not yet synced.
      if (free <= 0 || free < (central ? median : reserve))
        hold = {
          summary: "Anthropic grant credit low",
          reason:
            credit.left <= 0
              ? "has no credit left"
              : `can spend $${Math.max(free, 0).toFixed(2)} more, but ${coveredPercent}% of its recent turns cost up to $${reserve.toFixed(2)}`,
        };
    }
    if (hold !== undefined && movable) return { reserve, hold };
    if (hold !== undefined)
      console.warn(`[grant-fallback] ${grant}/${modelID} ${hold.reason}; it has no subscription model, so the turn stays on the grant`);
    let ticket: string | undefined;
    if (central) {
      const id = randomUUID().replaceAll("-", "");
      try {
        const reply = await coordinate("reserve", id, reserve, median);
        if (typeof reply.hold === "string") return { reserve, hold: { summary: "Anthropic grant unavailable", reason: reply.hold } };
        if (!Number.isFinite(reply.reserve) || reply.reserve <= 0) throw new Error("Invalid Predator reservation");
        reserve = reply.reserve;
        ticket = id;
        if (free < reserve) {
          await coordinate("settle", id, 0);
          return { reserve, hold: { summary: "Anthropic grant credit low", reason: "has too little local credit left" } };
        }
      } catch (error) {
        console.warn("[grant-fallback] Could not reserve shared credit, using the matching subscription", error);
        return { reserve, hold: { summary: "Anthropic grant unavailable", reason: "could not reserve shared credit" } };
      }
    }
    await writeState(record, JSON.stringify({ startedAt: now, reserve } satisfies TurnRecord)).catch((error) => {
      if (!ticket) throw error;
      console.error("[grant-fallback] Reservation is tracked only on Predator", error);
    });
    return { reserve, ticket };
  });
  state.claims = claim.catch(() => {});
  return claim;
}

// The first notification of each kind each local day shows on the desktop. Every OpenCode process races to
// create that day's marker, so only one of them shows it.
async function notifyOncePerDay(kind: "move" | "unreadable", summary: string, body: string) {
  const dir = stateDir();
  const now = new Date();
  const day = [now.getFullYear(), now.getMonth() + 1, now.getDate()].map((part) => String(part).padStart(2, "0")).join("-");
  const prefix = `notified-${kind}-`;
  const name = `${prefix}${day}`;
  await mkdir(dir, { recursive: true });
  try {
    await writeFile(join(dir, name), "", { flag: "wx" });
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "EEXIST") return;
    throw error;
  }
  for (const old of await readdir(dir)) if (old.startsWith(prefix) && old !== name) await rm(join(dir, old), { force: true });
  try {
    await run("notify-send", ["--app-name=OpenCode", "--urgency=normal", summary, body], { timeout: 5_000 });
  } catch (error) {
    // Let the next move try again.
    await rm(join(dir, name), { force: true });
    throw error;
  }
}

const notifyFailed = (error: unknown) => console.error("[grant-fallback] Could not show the daily notification", error);

// OpenCode 2.5 marks a running session busy after its last idle; the plugin types don't list `busy` yet.
const running = (time: object) => {
  const { busy, idle } = time as { busy?: number; idle?: number };
  return busy !== undefined && busy > (idle ?? -1);
};

async function finishRecord(record: string, spent: number, ticket?: string) {
  await writeState(record, JSON.stringify({ finishedAt: Date.now(), spent } satisfies TurnRecord)).catch((error) =>
    console.error(`[grant-fallback] Could not finish ${join(stateDir(), record)}`, error),
  );
  if (ticket)
    await coordinate("settle", ticket, spent).catch((error) =>
      console.warn("[grant-fallback] Shared reservation will expire automatically; settlement failed", error),
    );
}

export default Plugin.define({
  id: "local.anthropic-grant-fallback",
  async setup(ctx) {
    // Grant turns in progress by session: each one's record and reserve, and the session's model and cost
    // when it started.
    type Turn = { record: string; reserve: number; ticket?: string; model: string; cost: number; startedAt: number };
    const turns = new Map<string, Turn>();
    let disposed = false;

    // Ends a turn. Its record counts what it spent until the next balance read, or its reserve when the
    // session can't be read. Only a turn that succeeded on the grant model it started on joins the model's
    // costs: one that moved shows only part of its cost, and a failed or interrupted one may have stopped
    // early. Without `succeeded`, the session's last outcome says.
    async function end(sessionID: string, turn: Turn, succeeded?: boolean) {
      turns.delete(sessionID);
      let spent = turn.reserve;
      try {
        const info = await ctx.session.get({ sessionID });
        spent = Math.max(info.cost - turn.cost, 0);
        if ((succeeded ?? info.outcome === "succeeded") && info.model?.providerID === grant && info.model.id === turn.model && spent > 0)
          await recordTurnCost(turn.model, spent);
      } catch (error) {
        console.error(`[grant-fallback] Could not record the cost of a ${grant}/${turn.model} turn`, error);
      }
      await finishRecord(turn.record, spent, turn.ticket);
    }

    // Starts a turn for a session on a grant model, or moves the session to the subscription when the credit
    // can't cover one.
    async function begin(sessionID: string, current: { providerID: string; id: string; variant?: string }, cost: number, startedAt: number) {
      const model = subscriptionModel(current);
      const record = `turn-${startedAt}-${sessionID}-${randomUUID().slice(0, 8)}.json`;
      const { reserve, hold, ticket } = await claimTurn(record, current.id, startedAt, model !== undefined).catch((error): Claim => {
        console.error("[grant-fallback] Could not check the grant's credit", error);
        return { reserve: 0, hold: gateway() && model ? { summary: "Anthropic grant unavailable", reason: "could not check credit" } : undefined };
      });
      // Another prompt of the session started its turn meanwhile, and this one joins it.
      const joined = turns.has(sessionID);
      if (hold === undefined || model === undefined) {
        // An unloaded plugin can't follow the turn, so it counts its reserve until the next balance read.
        if (joined || disposed) await finishRecord(record, joined ? 0 : reserve, ticket);
        else turns.set(sessionID, { record, reserve, ticket, model: current.id, cost, startedAt });
        return;
      }
      if (joined) return;
      await ctx.session.switchModel({ sessionID, model: model as typeof current });
      console.warn(`[grant-fallback] ${grant}/${current.id} ${hold.reason}; ${sessionID} starts this turn on ${subscription}/${model.id}`);
      await notifyOncePerDay(
        "move",
        hold.summary,
        `${grant}/${current.id} ${hold.reason}, so its turns start on ${subscription}/${model.id} until the credit renews.`,
      ).catch(notifyFailed);
    }

    await ctx.session.hook("prompt", async (event) => {
      try {
        const { model: current, cost, time } = await ctx.session.get({ sessionID: event.sessionID });
        const turn = turns.get(event.sessionID);
        if (turn !== undefined) {
          // A prompt that arrives during a turn joins it. If the turn then stops with this prompt still
          // waiting, its new execution starts a turn of its own.
          if (running(time)) return;
          // The turn ended before its event arrived, or OpenCode rejected its prompt before running it.
          await end(event.sessionID, turn);
        }
        if (current?.providerID === grant) await begin(event.sessionID, current, cost, Date.now());
      } catch (error) {
        // Failing the hook would fail the user's prompt.
        console.error(
          `[grant-fallback] Could not check a prompt of ${event.sessionID} against the grant's credit; it runs on its current model`,
          error,
        );
      }
    });

    await ctx.session.hook(
      "retry",
      async (event) => {
        if (!creditSpent(event.error)) return;
        await storedCredit()
          .then((credit) => writeState("refused.json", JSON.stringify({ at: Date.now(), left: credit?.left } satisfies Refusal)))
          .catch((error) => console.error("[grant-fallback] Could not record that the grant ran out of credit", error));
        const model = subscriptionModel(event.model);
        if (model === undefined) {
          console.warn(`[grant-fallback] ${grant}/${event.model.id} ran out of credit and has no subscription model; failing ${event.sessionID}`);
          event.decision = { retry: false };
          return;
        }
        try {
          const { model: current } = await ctx.session.get({ sessionID: event.sessionID });
          if (current?.providerID === subscription) {
            // Another request of this step, such as background compaction, moved the session first. A
            // step's own request reloads the session when retried, so one retry reaches the subscription. A
            // request that fails again kept its grant model, as compaction does, and only fails again. The
            // attempt count covers every retry of the step, so a step request that already retried for
            // another reason, such as an overload, also fails here; that needs the move to land in between.
            if (event.attempt <= firstRetry) {
              event.decision = { retry: true, delay: 0 };
              return;
            }
            console.warn(
              `[grant-fallback] A request of ${event.sessionID} still runs on ${grant}/${event.model.id} after the move to ${subscription}/${current.id}; failing it`,
            );
            event.decision = { retry: false };
            return;
          }
          await ctx.session.switchModel({ sessionID: event.sessionID, model: model as typeof event.model });
        } catch (error) {
          // A rejected hook would fail the step with the plugin's error instead of the grant's refusal.
          console.error(
            `[grant-fallback] Could not move ${event.sessionID} to ${subscription}/${model.id}; OpenCode's own retry decision stands`,
            error,
          );
          return;
        }
        event.decision = { retry: true, delay: 0 };
        const effort = model.variant === undefined ? "" : ` at ${model.variant}`;
        console.warn(
          `[grant-fallback] ${grant}/${event.model.id} has no credit left (${event.error.message}); ${event.sessionID} continues on ${subscription}/${model.id}${effort}`,
        );
        await notifyOncePerDay(
          "move",
          "Anthropic grant out of credit",
          `${grant}/${event.model.id} moved to ${subscription}/${model.id}. Grant sessions keep moving to the Claude subscription until the credit renews.`,
        ).catch(notifyFailed);
      },
      { providerID: grant },
    );

    const controller = new AbortController();
    void (async () => {
      for await (const event of ctx.event.subscribe({ signal: controller.signal })) {
        if (event.type === "session.execution.started") {
          // An execution that starts without a new prompt, such as a waiting prompt after an interrupt or a
          // subagent's report waking its parent, starts a turn too. Its first request may already be on its
          // way; a refusal still moves it.
          const { sessionID } = event.data;
          if (turns.has(sessionID)) continue;
          await ctx.session
            .get({ sessionID })
            .then(({ model, cost, time }) => {
              // OpenCode stores an execution's start as busy, and its end moves idle past it. An event read
              // after its execution ended, or gave way to another, starts nothing.
              const { busy, idle } = time as { busy?: number; idle?: number };
              const current = busy === event.created && !(idle !== undefined && idle > busy);
              return model?.providerID === grant && current ? begin(sessionID, model, cost, event.created) : undefined;
            })
            .catch((error) => console.error(`[grant-fallback] Could not check an execution of ${sessionID} against the grant's credit`, error));
          continue;
        }
        if (
          event.type !== "session.execution.succeeded" &&
          event.type !== "session.execution.failed" &&
          event.type !== "session.execution.interrupted"
        )
          continue;
        const turn = turns.get(event.data.sessionID);
        // An event from before the turn started belongs to an earlier turn that a prompt already ended.
        if (turn === undefined || event.created < turn.startedAt) continue;
        await end(event.data.sessionID, turn, event.type === "session.execution.succeeded");
      }
    })().catch((error) => {
      if (!controller.signal.aborted) console.error("[grant-fallback] Event subscription failed", error);
    });

    // A reloaded plugin loses its turns, so each one counts its reserve until the next balance read.
    return async () => {
      disposed = true;
      controller.abort();
      const lost = [...turns.values()];
      turns.clear();
      await Promise.all(lost.map((turn) => finishRecord(turn.record, turn.reserve, turn.ticket)));
    };
  },
});
