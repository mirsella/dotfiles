import { expect, test } from "bun:test";
import plugin from "../plugins/mcp-on-demand";

async function openResult(name: string, server: Record<string, unknown>) {
  // OpenCode replays transforms against a fresh copy of the source config.
  const editor = () => {
    const config: Record<string, unknown> = { type: "local", command: ["/bin/agent-mcp", name], ...server };
    return {
      config,
      list: () => [[name, config]],
      get: () => config,
      update: (_name: string, fn: Function) => fn(config),
    };
  };
  let mcpTransform!: Function;
  let tool: any;
  let connected = false;
  await plugin.setup({
    options: { launcher: "/bin/agent-mcp" },
    mcp: {
      transform: async (fn: Function) => { mcpTransform = fn; fn(editor()); },
      reload: async () => { const e = editor(); mcpTransform(e); await Promise.resolve(); connected = !e.config.disabled; },
      list: async () => ({ data: [{ name, status: { status: connected ? "connected" : "disabled" } }] }),
    },
    tool: {
      reload: async () => {},
      transform: async (fn: Function) => { await Promise.resolve(); fn({ namespace() {}, add(t: any) { tool = t; } }); },
    },
  } as any);
  return (await tool.execute({ server: name })).content as string;
}

test("open points Code Mode servers at their tools namespace", async () => {
  const browser = await openResult("browser", {});
  expect(browser).toContain("await tools.browser.<tool>(args)");
  expect(browser).toContain('search({ namespace: "browser" })');
  expect(await openResult("context7-broker", { codemode: true })).toContain('tools["context7-broker"].<tool>(args)');
});

test("open sends codemode: false servers to the native tool list", async () => {
  expect(await openResult("browser", { codemode: false })).toContain("native tool list");
});
