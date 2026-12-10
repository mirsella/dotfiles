import { Plugin } from "@opencode/plugin";

export default Plugin.define({
  id: "local.mcp-on-demand",
  async setup(ctx) {
    const { launcher, pluginServers = [] } = ctx.options;
    if (typeof launcher !== "string") {
      throw new Error("mcp-on-demand requires the agent-mcp launcher path");
    }
    if (!Array.isArray(pluginServers) || pluginServers.some((name) => typeof name !== "string")) {
      throw new Error("mcp-on-demand pluginServers must be a list of MCP server names");
    }

    type Connector = { enabled: boolean; opening?: Promise<void> };
    const managed = new Map<string, Connector>();
    // OpenCode puts MCP tools in Code Mode unless the server sets codemode: false.
    const codemode = new Map<string, boolean>();
    let replay: number | undefined = 0;

    await ctx.mcp.transform((editor) => {
      if (replay === undefined) return;
      const currentReplay = ++replay;
      const candidates = editor.list().filter(([name, server]) => {
        if (server.disabled) return false;
        const usesLauncher = server.type === "local" &&
          server.command.length === 2 &&
          server.command[0] === launcher &&
          server.command[1] === name;
        return usesLauncher || pluginServers.includes(name);
      });

      for (const [name, server] of candidates) {
        codemode.set(name, server.codemode !== false);
        editor.update(name, (config) => {
          config.disabled = !managed.get(name)?.enabled;
        });
      }

      // Policy runs after this transform. If OpenCode retries a failed replay
      // synchronously, only inspect the editor from the last attempt.
      queueMicrotask(() => {
        if (currentReplay !== replay) return;
        const next = new Set(
          candidates.filter(([name, config]) => editor.get(name) === config).map(([name]) => name),
        );
        let changed = false;
        for (const name of managed.keys()) {
          if (next.has(name)) continue;
          managed.delete(name);
          changed = true;
        }
        for (const name of next) {
          if (managed.has(name)) continue;
          managed.set(name, { enabled: false });
          changed = true;
        }
        if (changed) {
          void ctx.tool.reload().catch((error) => console.error("[mcp-on-demand] Tool catalog reload failed:", error));
        }
      });
    });

    const status = async (server: string) =>
      (await ctx.mcp.list()).data.find(({ name }) => name === server)?.status;

    function assertCurrent(server: string, connector: Connector) {
      if (managed.get(server) !== connector) throw new Error(`MCP configuration changed while opening ${server}`);
    }

    async function open(server: string, connector: Connector) {
      const current = await status(server);
      assertCurrent(server, connector);
      if (current?.status === "connected") return;
      try {
        // Reapply a disabled configuration first if /mcps disconnected this server.
        if (connector.enabled) {
          connector.enabled = false;
          await ctx.mcp.reload();
          assertCurrent(server, connector);
        }
        connector.enabled = true;
        await ctx.mcp.reload();
        const result = await status(server);
        assertCurrent(server, connector);
        if (result?.status === "connected") return;
        const detail = result && "error" in result ? result.error : result?.status;
        throw new Error(`Could not connect ${server}: ${detail ?? "unavailable"}`);
      } catch (error) {
        if (managed.get(server) === connector && connector.enabled) {
          connector.enabled = false;
          await ctx.mcp.reload();
        }
        throw error;
      }
    }

    await ctx.tool.transform((editor) => {
      if (managed.size === 0) return;
      editor.namespace({ name: "mcp", description: "Open MCP servers on demand." });
      editor.add({
        name: "open",
        description: "Connect an MCP server before using its tools. Choose browser for web automation, computer_use for desktop interaction, or context7-broker for library docs when available. End the Code Mode call after opening; the result says where the server's tools appear on the next step.",
        input: {
          type: "object",
          properties: { server: { type: "string", enum: [...managed.keys()].sort() } },
          required: ["server"],
          additionalProperties: false,
        },
        options: { namespace: "mcp", codemode: { pinned: true } },
        async execute(input) {
          const { server } = input as { server: string };
          const connector = managed.get(server);
          if (!connector) throw new Error(`Unknown on-demand MCP: ${server}`);
          connector.opening ??= open(server, connector).finally(() => {
            delete connector.opening;
          });
          await connector.opening;
          assertCurrent(server, connector);
          if (codemode.get(server) === false) {
            return { content: `Connected ${server}. From the next step its tools are on your native tool list; call them directly, not inside execute.` };
          }
          const path = /^[A-Za-z_$][\w$]*$/.test(server) ? `tools.${server}` : `tools[${JSON.stringify(server)}]`;
          return {
            content: `Connected ${server}. End this execute call. In the next one, call its tools under ${path} by the paths search({ namespace: ${JSON.stringify(server)} }) returns, e.g. await ${path}.<tool>(args); hyphenated tool names use ["tool-name"].`,
          };
        },
      });
    });

    return () => {
      replay = undefined;
      managed.clear();
      codemode.clear();
    };
  },
});
