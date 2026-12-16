import { expect, spyOn, test } from "bun:test";
import plugin from "../plugins/t3-review-reuse";

const rule = "Every new delegate review or re-check is a new `delegate_task` (brief, findings, objections), never a `t3_thread_send`.";
const t3 = `## T3 Code orchestration\n\n- ${rule} Fix small review findings yourself; start no delegate for them.`;

async function context() {
  const handlers: Record<string, (event: any) => Promise<void>> = {};
  await plugin.setup({ session: { hook: async (name: string, callback: any) => { handlers[name] = callback; } } } as any);
  expect(Object.keys(handlers)).toEqual(["context", "generate", "compaction"]);
  return handlers.context;
}

test("T3's review rule lets re-checks continue the same reviewer", async () => {
  const event = {
    system: [{ text: `${t3}\n\nProject rules.` }],
    messages: [{ role: "system", content: [{ type: "text", text: t3 }] }, { role: "user", content: [{ type: "text", text: rule }] }],
  };
  await (await context())(event);
  const [part] = event.system as any[];
  expect(part.text).not.toContain(rule);
  expect(part.text).toContain("`t3_thread_send` to its `childThreadId`");
  expect(part.text).toContain("Fix small review findings yourself");
  expect(part.text).toEndWith("Project rules.");
  expect((event.messages[0] as any).content[0].text).not.toContain(rule);
  expect((event.messages[1] as any).content[0].text).toBe(rule);
});

test("A changed T3 rule is reported once and left alone", async () => {
  const warn = spyOn(console, "warn").mockImplementation(() => {});
  const handler = await context();
  const changed = "## T3 Code orchestration\n\n- Re-checks use a new task.";
  for (let i = 0; i < 2; i++) {
    const event = { system: [{ text: changed }], messages: [] };
    await handler(event);
    expect(event.system[0].text).toBe(changed);
  }
  expect(warn).toHaveBeenCalledTimes(1);
  warn.mockRestore();
});
