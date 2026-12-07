// Extensions written for pi's loader call require() and read __dirname without importing them.
export default function (pi: any) {
  pi.registerCommand("where", {
    description: "Say where this file lives",
    handler: async (_args: string, ctx: any) => {
      ctx.ui.notify(require("node:path").basename(__dirname) + " " + typeof require("fs").readFileSync);
    },
  });
}
