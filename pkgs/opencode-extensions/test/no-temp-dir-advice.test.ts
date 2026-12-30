import { expect, test } from "bun:test";
import plugin from "../plugins/no-temp-dir-advice";

test("removes the temporary directory advice from every copy of the instructions", async () => {
  const hooks: Record<string, (event: any) => Promise<void>> = {};
  await plugin.setup({ session: { hook: async (name: string, callback: any) => { hooks[name] = callback; } } } as any);
  const instructions = [
    { key: "core/date", text: "Today's date: Wed Dec 30 2026" },
    { key: "core/temp-dir", text: "Prefer /tmp/opencode over /tmp." },
    { key: "core/agents", text: "Rules" },
  ];
  const join = (sources: typeof instructions) => sources.map((source) => source.text).join("\n\n");
  const event = {
    system: [
      { type: "text", text: "Prompt" },
      { type: "text", text: join(instructions), metadata: { experimental: { instructions } } },
    ],
    options: { claudeCodeInstructions: join(instructions.slice(1)) },
  };
  await hooks.context!(event);
  expect(event.system.map((part) => part.text)).toEqual(["Prompt", "Today's date: Wed Dec 30 2026\n\nRules"]);
  expect(event.system[1]!.metadata!.experimental.instructions.map((source) => source.key)).toEqual(["core/date", "core/agents"]);
  expect(event.options.claudeCodeInstructions).toBe("Rules");
  expect(Object.keys(hooks)).toEqual(["context", "generate", "compaction"]);
});
