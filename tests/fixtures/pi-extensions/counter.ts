// Wizard's own fixture: state kept with pi.appendEntry and read back.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {
	pi.registerCommand("count", {
		description: "Count how often this ran in the session",
		handler: async (_args, ctx) => {
			pi.appendEntry("count", { at: Date.now() });
			const runs = ctx.sessionManager
				.getEntries()
				.filter((e) => e.type === "custom" && e.customType === "count");
			ctx.ui.notify(`ran ${runs.length} times`);
		},
	});
}
