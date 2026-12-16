import { Plugin } from "@opencode/plugin";
import type { SessionContext } from "@opencode/plugin/promise/session";

// T3 tells agents to start a new delegate for every review re-check. Since T3 #17696 and #16002,
// a send to a finished child starts a tracked, cancellable task, so let re-checks keep the
// reviewer's context, as T3 #24560 allowed before #24850 shortened the rule.
const rule = "Every new delegate review or re-check is a new `delegate_task` (brief, findings, objections), never a `t3_thread_send`.";
const replacement = "Start a first review, or one with new scope, as a new `delegate_task` (brief, findings, objections). For a re-check, continue the same reviewer with `t3_thread_send` to its `childThreadId`: give what you fixed or disputed and the diff since its review. Its completion wakes you like a delegate's; don't wait on or poll it. Start a new reviewer instead, with the brief, findings and objections, if it seems anchored on its earlier view.";
let warned = false;

function rewrite(text: string) {
  if (text.includes(rule)) return text.replaceAll(rule, replacement);
  if (!warned && text.includes("## T3 Code orchestration")) {
    warned = true;
    console.warn("[t3-review-reuse] T3's review re-check rule changed; re-checks follow T3's new wording");
  }
  return text;
}

async function allowReviewerReuse(event: SessionContext) {
  event.system = event.system.map((part) => ({ ...part, text: rewrite(part.text) }));
  // Mid-session instruction updates are replayed as system messages.
  event.messages = event.messages.map((message) => message.role === "system"
    ? { ...message, content: message.content.map((part) => part.type === "text" ? { ...part, text: rewrite(part.text) } : part) }
    : message);
}

export default Plugin.define({
  id: "local.t3-review-reuse",
  async setup(ctx) {
    for (const kind of ["context", "generate", "compaction"] as const) {
      await ctx.session.hook(kind, allowReviewerReuse);
    }
  },
});
