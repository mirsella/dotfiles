import { expect, test } from "bun:test";
for (const name of [
  "claude-promotional-credits",
  "compact-skill-catalog",
  "git-no-ext-diff",
  "mcp-on-demand",
  "opencode-limit-retry",
  "subagent-model-policy",
]) {
  test(`${name} has a native v2 definition`, async () => {
    const module = await import(`../plugins/${name}`);
    expect(Object.keys(module)).toEqual(["default"]);
    expect(typeof module.default.id).toBe("string");
    expect(typeof module.default.setup).toBe("function");
  });
}
