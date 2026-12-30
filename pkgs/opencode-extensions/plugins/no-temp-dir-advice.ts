import { Plugin } from "@opencode/plugin";
import type { SessionContext } from "@opencode/plugin/promise/session";

type Metadata = { experimental?: { instructions?: ReadonlyArray<{ key: string; text: string }> } };

// OpenCode tells every agent to prefer /tmp/opencode, which is in RAM and contradicts AGENTS.md.
// Remove this plugin once OpenCode keeps that folder on disk,
// https://github.com/anomalyco/opencode/issues/55006.
const key = "core/temp-dir";

export default Plugin.define({
  id: "local.no-temp-dir-advice",
  async setup(ctx) {
    const remove = async (event: SessionContext) => {
      event.system = event.system.map((part) => {
        const metadata = part.metadata as Metadata | undefined;
        const instructions = metadata?.experimental?.instructions;
        const advice = instructions?.find((source) => source.key === key)?.text;
        if (!instructions || !advice) return part;
        const without = (text: string) => text.replace(`${advice}\n\n`, "").replace(advice, "");
        // Claude chats don't send `text`. OpenCode 2.6 sends this option, set before plugins run;
        // 2.7 sends the instructions in the metadata.
        const claude = event.options.claudeCodeInstructions;
        if (typeof claude === "string") event.options.claudeCodeInstructions = without(claude);
        return {
          ...part,
          text: without(part.text),
          metadata: {
            ...metadata,
            experimental: { ...metadata.experimental, instructions: instructions.filter((source) => source.key !== key) },
          },
        };
      });
    };
    // Compaction and side requests share the chat's prompt cache, so they need the same text.
    for (const kind of ["context", "generate", "compaction"] as const) await ctx.session.hook(kind, remove);
  },
});
