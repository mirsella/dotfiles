import { Plugin } from "@opencode/plugin";
import type { SessionContext } from "@opencode/plugin/promise/session";
import type { ToolHooks } from "@opencode/plugin/promise/tool";

const claude = "claude-agent";

// When to remove each part:
// - Image shrinking (`shrink` and its limits): once the installed OpenCode no longer drops old
//   images for claude-agent, https://github.com/anomalyco/opencode/pull/68323.
// - `taggedSince`: once chats started before it are no longer used.
// - The tag: once OpenCode sends its chat ID with Claude requests and CLIProxy reads that instead,
//   https://github.com/anomalyco/opencode/issues/54881.

// Any change to a chat's history makes OpenCode fork its Claude session, which rewrites the
// prompt cache. Tagging a chat that started without the tag would do that, so leave those alone.
const taggedSince = Date.UTC(2026, 11, 24);

// OpenCode drops old images once a chat holds 25 MiB of them, which also forks the session.
// WebP at this quality keeps scanned handwriting readable at well under half the size.
const minBase64Bytes = 200_000;
const webpQuality = 50;
// OpenCode re-encodes anything larger as a much bigger JPEG.
const maxSide = 2000;

export default Plugin.define({
  id: "local.claude-chat-continuity",
  async setup(ctx) {
    // CLIProxy reads this tag (`claude_root` in pkgs/cliproxy/pace-affinity.patch) to keep a chat
    // on its account when its Claude session ID changes, including after compaction.
    const tag = async (event: SessionContext) => {
      const first = event.messages.findIndex((message) => message.role === "user");
      if (first < 0) return;
      // A forked chat reuses its source's Claude session only while their first messages match,
      // so it is tagged, or left alone, like the chat it came from.
      let sessionID = event.sessionID;
      let session = await ctx.session.get({ sessionID });
      while (session.fork) {
        sessionID = session.fork.sessionID;
        const source = await ctx.session.get({ sessionID }).catch(() => undefined);
        if (!source) break; // Deleted.
        session = source;
      }
      if (session.time.created < taggedSince) return;
      const text = `<opencode-session>${sessionID}</opencode-session>`;
      event.messages = event.messages.map((message, index) => index === first
        ? { ...message, content: [...message.content, { type: "text" as const, text }] }
        : message);
    };
    for (const kind of ["context", "generate", "compaction"] as const) {
      await ctx.session.hook(kind, tag, { providerID: claude });
    }

    const shrink = async <Item extends { type: string }>(item: Item): Promise<Item> => {
      if (item.type !== "file" || !("uri" in item) || typeof item.uri !== "string") return item;
      const data = /^data:image\/(?:jpeg|png|webp);base64,(.*)$/s.exec(item.uri)?.[1];
      if (!data || data.length < minBase64Bytes) return item;
      try {
        const webp = await new Bun.Image(Buffer.from(data, "base64"))
          .resize(maxSide, maxSide, { fit: "inside", withoutEnlargement: true })
          .webp({ quality: webpQuality })
          .toBase64();
        return webp.length < data.length ? { ...item, mime: "image/webp", uri: `data:image/webp;base64,${webp}` } : item;
      } catch (error) {
        console.warn("[claude-chat-continuity] Could not shrink an image; sending the original", error);
        return item;
      }
    };
    await ctx.tool.hook("execute.after", async (event: ToolHooks["execute.after"]) => {
      // Code Mode scripts may save the exact bytes; their images are shrunk when `execute` returns them.
      if (event.codemode || event.status !== "completed") return;
      const content = event.result.content;
      if (!Array.isArray(content) || !content.some((item) => item.type === "file")) return;
      const session = await ctx.session.get({ sessionID: event.sessionID });
      // Other providers, such as the local llama.cpp server, may not decode WebP.
      if (session.model?.providerID !== claude) return;
      event.result = { ...event.result, content: await Promise.all(content.map(shrink)) };
    });
  },
});
