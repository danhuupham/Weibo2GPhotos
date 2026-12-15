import { Plugin } from "@opencode/plugin";
import { makeBeforeHook } from "./guard-logic.js";

export default {
  ...Plugin.define({
    id: "w2g-guard",
    async setup(ctx) {
      const cwd = ctx.location?.directory ?? process.cwd();
      await ctx.tool.hook("execute.before", makeBeforeHook(cwd));
    },
  }),
  async server() {
    return {
      "tool.execute.before": makeBeforeHook(process.cwd()),
    };
  },
};
