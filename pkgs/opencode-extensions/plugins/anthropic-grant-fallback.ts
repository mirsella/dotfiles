import { Plugin } from "@opencode/plugin";
import { execFile } from "node:child_process";
import { mkdir, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";

// The anthropic-grant provider spends the monthly Claude Platform promotional credit. Once it runs out, a
// session moves to the matching Claude subscription model and retries the failed step there. The
// subscription only serves Claude Code, so the fallback is OpenCode's claude-agent driver; the grant's
// requests must never be passed off as Claude Code.
//
// A retried step reloads the session and runs on its new model, but a compaction request keeps the model
// it was built with. So after a spent-credit error, turns that start on the grant also move before their
// first request, for an hour; the first turn after that tries the grant again. OpenCode loads a separate
// copy of this plugin for each project directory, and T3 and the TUI run separate processes, so the last
// refusal lives in a state file that they all share.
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
const skipGrantMs = 60 * 60_000;
// The retry hook first runs for a request's second attempt.
const firstRetry = 2;

// Anthropic answers an empty credit balance with 402 billing_error, which OpenCode reports as quota. Older
// accounts and spend limits get a 400 invalid_request_error instead, such as "Your credit balance is too low
// to access the Anthropic API" or "You have reached your specified API usage limits".
const spentCredit = /credit balance|billing|API usage limit/i;

type ProviderError = { type: string; message: string; status?: number; response?: { body?: string } };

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

const stateDir = () => join(process.env.XDG_STATE_HOME || join(homedir(), ".local/state"), "opencode/anthropic-grant-fallback");

async function markSpent() {
  await mkdir(stateDir(), { recursive: true });
  await writeFile(join(stateDir(), "spent-at"), String(Date.now()));
}

// Milliseconds since any OpenCode process last saw the grant refuse a request for lack of credit.
async function sinceSpent() {
  try {
    return Date.now() - Number(await readFile(join(stateDir(), "spent-at"), "utf8"));
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return Number.POSITIVE_INFINITY;
    throw error;
  }
}

// The first move of each local day shows a desktop notification. Every OpenCode process races to create
// that day's marker, so only one of them shows it.
async function notifyOncePerDay(from: string, to: string) {
  const dir = stateDir();
  const now = new Date();
  const day = [now.getFullYear(), now.getMonth() + 1, now.getDate()].map((part) => String(part).padStart(2, "0")).join("-");
  const name = `notified-${day}`;
  await mkdir(dir, { recursive: true });
  try {
    await writeFile(join(dir, name), "", { flag: "wx" });
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "EEXIST") return;
    throw error;
  }
  for (const old of await readdir(dir)) if (old.startsWith("notified-") && old !== name) await rm(join(dir, old), { force: true });
  const body = `${from} moved to ${to}. Grant sessions keep moving to the Claude subscription until the credit renews.`;
  try {
    await run("notify-send", ["--app-name=OpenCode", "--urgency=normal", "Anthropic grant out of credit", body], { timeout: 5_000 });
  } catch (error) {
    // Let the next move try again.
    await rm(join(dir, name), { force: true });
    throw error;
  }
}

export default Plugin.define({
  id: "local.anthropic-grant-fallback",
  async setup(ctx) {
    await ctx.session.hook("prompt", async (event) => {
      const since = await sinceSpent().catch((error) => {
        console.error("[grant-fallback] Could not read when the grant last ran out of credit", error);
        return Number.POSITIVE_INFINITY;
      });
      // Also skips an unreadable timestamp, which reads as NaN.
      if (!(since < skipGrantMs)) return;
      const { model: current } = await ctx.session.get({ sessionID: event.sessionID });
      if (current?.providerID !== grant) return;
      const model = subscriptionModel(current);
      if (model === undefined) return;
      await ctx.session.switchModel({ sessionID: event.sessionID, model: model as typeof current });
      console.warn(
        `[grant-fallback] ${grant} ran out of credit ${Math.round(since / 60_000)} min ago; ${event.sessionID} starts this turn on ${subscription}/${model.id}`,
      );
    });

    await ctx.session.hook(
      "retry",
      async (event) => {
        if (!creditSpent(event.error)) return;
        await markSpent().catch((error) => console.error("[grant-fallback] Could not record that the grant ran out of credit", error));
        const model = subscriptionModel(event.model);
        if (model === undefined) {
          console.warn(`[grant-fallback] ${grant}/${event.model.id} ran out of credit and has no subscription model; failing ${event.sessionID}`);
          event.decision = { retry: false };
          return;
        }
        const { model: current } = await ctx.session.get({ sessionID: event.sessionID });
        if (current?.providerID === subscription) {
          // Another request of this step, such as background compaction, moved the session first. A step's
          // own request reloads the session when retried, so one retry reaches the subscription. A request
          // that fails again kept its grant model, as compaction does, and only fails again. The attempt
          // count covers every retry of the step, so a step request that already retried for another
          // reason, such as an overload, also fails here; that needs the move to land in between.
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
        event.decision = { retry: true, delay: 0 };
        const effort = model.variant === undefined ? "" : ` at ${model.variant}`;
        console.warn(
          `[grant-fallback] ${grant}/${event.model.id} has no credit left (${event.error.message}); ${event.sessionID} continues on ${subscription}/${model.id}${effort}`,
        );
        await notifyOncePerDay(`${grant}/${event.model.id}`, `${subscription}/${model.id}`).catch((error) =>
          console.error("[grant-fallback] Could not show the daily out-of-credit notification", error),
        );
      },
      { providerID: grant },
    );
  },
});
