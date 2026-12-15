import { expect, test } from "bun:test";
import plugin from "../plugins/local-models";

async function fixture() {
  const handlers: Record<string, (event: any) => Promise<void>> = {};
  const hook = async (name: string, callback: (event: any) => Promise<void>, scope: object) => {
    expect(scope).toEqual({ providerID: "llama.cpp" });
    handlers[name] = callback;
  };
  await plugin.setup({ session: { hook } } as any);
  return handlers;
}

function request() {
  const body = JSON.stringify({
    messages: [{ role: "user", content: "Keep this exact history." }, { role: "user", content: "Summarize this." }],
    max_tokens: 8192,
    reasoning_effort: "high",
  });
  return new Request("http://127.0.0.1:8080/v1/chat/completions", {
    method: "POST",
    headers: { "content-type": "application/json", "content-length": String(body.length) },
    body,
  });
}

test("Local compaction caps thinking and keeps the session's reasoning effort", async () => {
  const original = request();
  const event = { kind: "compaction", request: original };
  await (await fixture())["http.request"](event);
  expect(event.request.headers.get("content-length")).toBeNull();
  const before = await original.json();
  expect(await event.request.json()).toEqual({ ...before, reasoning_budget_tokens: 2048 });
});

test("Local replies keep the original request", async () => {
  const original = request();
  const event = { kind: "primary", request: original };
  await (await fixture())["http.request"](event);
  expect(event.request).toBe(original);
  expect(original.bodyUsed).toBe(false);
});

function context() {
  const sources = [
    { key: "core/codemode", text: "Code Mode catalog\n\nIncludes T3 functions" },
    { key: "core/mcp-guidance", text: "MCP instructions" },
    { key: "core/skill-guidance", text: "Skill catalog" },
    { key: "project/agents", text: "Use the checked-in test command." },
  ];
  const names = ["read", "glob", "grep", "edit", "write", "shell", "websearch", "webfetch",
    "execute", "t3_thread_send", "browser", "computer_use", "subagent", "skill", "exa_web_search_exa"];
  const result = { type: "tool-result", id: "call_1", name: "shell",
    result: { type: "text", value: `START${"x".repeat(18_000)}END` } };
  return {
    tools: Object.fromEntries(names.map((name) => [name, { description: name, input: {} }])),
    system: [{ text: sources.map((source) => source.text).join("\n\n"), metadata: { experimental: { instructions: sources } } }],
    messages: [{ role: "tool", content: [result] }],
  };
}

test("Local keeps coding and web tools, project rules, and excerpts of large tool output", async () => {
  const event = context();
  const stored = event.messages[0].content[0];
  await (await fixture()).context(event);
  expect(Object.keys(event.tools)).toEqual(["read", "glob", "grep", "edit", "write", "shell", "websearch", "webfetch"]);
  expect(event.system.map((part) => part.text)).toEqual(["Use the checked-in test command."]);
  const result = event.messages[0].content[0];
  expect(result.id).toBe(stored.id);
  expect(result.result.value).toStartWith("START");
  expect(result.result.value).toEndWith("END");
  expect(result.result.value).toContain("6008 characters omitted");
  expect(stored.result.value).toHaveLength(18_008);
});

test("Local summaries keep the session's request shape for prompt-cache reuse", async () => {
  const handlers = await fixture();
  const notice = { role: "system", content: [{ type: "text", text: "Use execute." }] };
  const session = context();
  const summary = context();
  session.messages.unshift(notice);
  summary.messages.unshift(notice);
  await handlers.context(session);
  await handlers.compaction(summary);
  expect(summary.tools).toEqual(session.tools);
  expect(summary.system).toEqual(session.system);
});

test("Local preserves mixed historical instructions but clarifies which tools are available", async () => {
  const event = context();
  const notice = { role: "system", content: [{ type: "text", text: "Use execute. Run project checks before editing." }] };
  const withHistory = { ...event, messages: [notice, ...event.messages] };
  await (await fixture()).context(withHistory);
  expect(withHistory.messages[0]).toEqual(notice);
  expect(withHistory.tools).not.toHaveProperty("execute");
  expect(withHistory.system.at(-1)?.text).toContain("only tools available in this request");
});
