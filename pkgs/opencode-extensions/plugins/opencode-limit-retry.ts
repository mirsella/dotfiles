import { Plugin } from "@opencode/plugin";

// Match the OpenCode TUI's upper bound for a plausible Retry-After.
const maxResetDelayMs = 45 * 24 * 60 * 60 * 1_000;
const resettableLimits = new Set([
  "provider.rate-limit",
  "provider.free-limit",
  "provider.go-limit",
  "provider.budget-limit",
  "provider.model-budget-limit",
]);

function validDelay(delay: number | undefined) {
  return delay !== undefined && delay > 0 && delay <= maxResetDelayMs ? delay : 0;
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
  },
});
