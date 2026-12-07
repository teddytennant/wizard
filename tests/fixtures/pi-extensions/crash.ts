// Wizard's own fixture: a tool whose extension process dies mid-call.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";

export default function (pi: ExtensionAPI) {
	pi.registerTool({
		name: "crash",
		label: "Crash",
		description: "Exits the extension process",
		parameters: Type.Object({ code: Type.Optional(Type.Number()) }),
		async execute(_id, params) {
			process.exit(params.code ?? 3);
		},
	});
	pi.on("tool_call", async () => undefined);
}
