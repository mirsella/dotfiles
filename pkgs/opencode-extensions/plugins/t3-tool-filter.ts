import { Plugin } from "@opencode/plugin";

export default Plugin.define({
  id: "local.t3-tool-filter",
  async setup(ctx) {
    await ctx.tool.transform((editor) => {
      for (const id of [
        "opencode_session_rename",
        "opencode_session_move",
        "opencode_worktree_create",
        "opencode_worktree_list",
        "opencode_worktree_remove",
      ]) {
        editor.remove(id);
      }
    });
  },
});
