import { Plugin } from "@opencode/plugin";

const bundledDescriptions = {
  opencode: "Use for any OpenCode question or change: setup, V1→V2, CLI/TUI/desktop/web, models, skills, MCP, plugins, SDK or API.",
  report: "File an OpenCode bug with diagnostics and reproduction details using GitHub CLI.",
};

export default Plugin.define({
  id: "local.compact-skill-catalog",
  async setup(ctx) {
    await ctx.skill.transform((editor) => {
      for (const [id, description] of Object.entries(bundledDescriptions)) {
        if (editor.get(id)?.path !== `skill://${id}/SKILL.md`) continue;
        editor.update(id, (skill) => {
          skill.description = description;
        });
      }
    });
  },
});
