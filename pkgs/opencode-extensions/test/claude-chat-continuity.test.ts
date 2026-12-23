import { expect, test } from "bun:test";
import plugin from "../plugins/claude-chat-continuity";

async function setup(get: (input: { sessionID: string }) => Promise<object>) {
  const hooks: Record<string, (event: any) => Promise<void>> = {};
  const hook = async (name: string, callback: (event: any) => Promise<void>) => { hooks[name] = callback; };
  await plugin.setup({ session: { hook, get }, tool: { hook } } as any);
  return hooks;
}

test("tags the first user message with the original chat, but leaves chats from before the tag alone", async () => {
  const messages = [{ role: "system", content: [] }, { role: "user", content: [{ type: "text", text: "hi" }] }];
  const created = Date.UTC(2027, 0, 1);
  const chats: Record<string, object> = {
    ses_1: { time: { created } },
    ses_fork: { time: { created }, fork: { sessionID: "ses_1" } },
    ses_orphan: { time: { created }, fork: { sessionID: "ses_deleted" } },
    ses_old: { time: { created: Date.UTC(2026, 11, 1) } },
    ses_old_fork: { time: { created }, fork: { sessionID: "ses_old" } },
  };
  const hooks = await setup(async ({ sessionID }) => chats[sessionID] ?? Promise.reject(new Error("not found")));
  const run = async (sessionID: string) => {
    const event = { sessionID, messages };
    await hooks.compaction!(event);
    return event.messages;
  };
  for (const [chat, tag] of [["ses_1", "ses_1"], ["ses_fork", "ses_1"], ["ses_orphan", "ses_deleted"]] as const) {
    expect((await run(chat))[1]!.content).toEqual([
      { type: "text", text: "hi" },
      // `claude_root` in pkgs/cliproxy/pace-affinity.patch parses this.
      { type: "text", text: `<opencode-session>${tag}</opencode-session>` },
    ]);
  }
  expect(await run("ses_old")).toBe(messages);
  expect(await run("ses_old_fork")).toBe(messages);
});

test("shrinks large tool images only for Claude chats", async () => {
  // An uncompressed 1x1 PNG padded past the size threshold.
  const pixel = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64");
  const uri = `data:image/png;base64,${Buffer.concat([pixel, Buffer.alloc(200_000)]).toString("base64")}`;
  const run = async (providerID: string) => {
    const event = { sessionID: "ses_1", status: "completed", result: { content: [{ type: "file", mime: "image/png", uri }] } };
    await (await setup(async () => ({ model: { providerID } })))["execute.after"]!(event);
    return event.result.content[0]!;
  };
  expect(await run("claude-agent")).toMatchObject({ mime: "image/webp", uri: expect.stringMatching(/^data:image\/webp;base64,/) });
  expect(await run("llama.cpp")).toMatchObject({ mime: "image/png", uri });
});
