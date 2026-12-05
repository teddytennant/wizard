// Runs one pi extension for Wizard: `node host.mjs <entry>`.
//
// The extension's default export gets a shim of pi's ExtensionAPI. Wizard and
// this process talk in JSON lines: one `{ready, tools, commands, events}` line
// after the factory returns, then `{id, method, ...}` requests answered by
// `{id, result}` or `{id, error}`. The extension's side can also send
// `{message}` (pi.sendUserMessage) and `{dialog, question, options}`, which
// Wizard answers with `{dialog, answer}`. Anything Wizard does not support
// throws a message naming the call. Stdout is the protocol, so console output
// goes to stderr, which Wizard logs.

import { AsyncLocalStorage } from "node:async_hooks";
import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import { appendFileSync, mkdirSync, readFileSync } from "node:fs";
import { createRequire, register } from "node:module";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const send = ((write) => (message) => write(`${JSON.stringify(message)}\n`))(
	process.stdout.write.bind(process.stdout),
);
for (const level of ["log", "info", "debug"]) console[level] = console.error;

const [major, minor] = process.versions.node.split(".").map(Number);
if (major < 22 || (major === 22 && minor < 18)) {
	send({ error: `pi extensions need Node 22.18 or newer, found ${process.version}` });
	process.exit(1);
}

const unsupported = (name) => () => {
	throw new Error(`${name} is not supported in Wizard`);
};
// Members not in `target` throw when called, naming the call.
const strict = (prefix, target) =>
	new Proxy(target, {
		get: (t, key) =>
			key in t || typeof key === "symbol" || key === "then" ? t[key] : unsupported(`${prefix}.${key}()`),
	});

// pi's host packages, resolved to small shims the way pi maps them to its own
// copies. `Type` covers the JSON Schema subset tool parameters use.
const TYPE = `
const optional = Symbol("optional");
const unsupported = (name) => () => { throw new Error(name + " is not supported in Wizard"); };
const of = (schema, options) => ({ ...schema, ...options });
export const Type = new Proxy({
	String: (o) => of({ type: "string" }, o),
	Number: (o) => of({ type: "number" }, o),
	Integer: (o) => of({ type: "integer" }, o),
	Boolean: (o) => of({ type: "boolean" }, o),
	Null: (o) => of({ type: "null" }, o),
	Any: (o) => of({}, o),
	Unknown: (o) => of({}, o),
	Literal: (value, o) => of({ const: value }, o),
	Array: (items, o) => of({ type: "array", items }, o),
	Union: (anyOf, o) => of({ anyOf }, o),
	Enum: (values, o) => of({ enum: Object.values(values) }, o),
	Record: (_key, value, o) => of({ type: "object", additionalProperties: value }, o),
	Optional: (schema) => ({ ...schema, [optional]: true }),
	Object: (properties, o) => of({
		type: "object",
		properties,
		required: Object.keys(properties).filter((k) => !properties[k][optional]),
	}, o),
}, { get: (t, k) => (k in t || typeof k === "symbol" ? t[k] : unsupported("Type." + k + "()")) });
export const StringEnum = (values, o) => of({ type: "string", enum: [...values] }, o);
`;
const SHIMS = {
	typebox: `${TYPE} export default Type;`,
	ai: TYPE,
	agent: `${TYPE}
export const CONFIG_DIR_NAME = ".pi";
export const defineTool = (tool) => tool;
export const isToolCallEventType = (name, event) => event.toolName === name;
export const isBashToolResult = (event) => event.toolName === "bash";`,
};
const PACKAGES = {
	typebox: "typebox",
	"@sinclair/typebox": "typebox",
	"@earendil-works/pi-ai": "ai",
	"@mariozechner/pi-ai": "ai",
	"@earendil-works/pi-coding-agent": "agent",
	"@mariozechner/pi-coding-agent": "agent",
	"@earendil-works/pi-tui": null,
	"@mariozechner/pi-tui": null,
	"@earendil-works/pi-agent-core": null,
	"@mariozechner/pi-agent-core": null,
};
const RESOLVE = `
const shims = ${JSON.stringify(SHIMS)};
const packages = ${JSON.stringify(PACKAGES)};
const module = (source) => ({ url: "data:text/javascript," + encodeURIComponent(source), shortCircuit: true });
export async function resolve(specifier, context, next) {
	for (const [name, shim] of Object.entries(packages)) {
		if (specifier === name && shim) return module(shims[shim]);
		if (specifier === name || specifier.startsWith(name + "/")) {
			return module("throw new Error(" + JSON.stringify(specifier + " is not available in Wizard") + ");");
		}
	}
	try {
		return await next(specifier, context);
	} catch (err) {
		// TypeScript sources import "./x.js" for "./x.ts".
		if (/^\\.\\.?\\//.test(specifier) && specifier.endsWith(".js")) return next(specifier.slice(0, -3) + ".ts", context);
		throw err;
	}
}`;
register(`data:text/javascript,${encodeURIComponent(RESOLVE)}`);

// Lines from ctx.ui.notify, per request, so concurrent calls keep their own.
const notes = new AsyncLocalStorage();
// Dialogs go to the TUI's question modal; a dismissed one answers null.
const hasUI = process.env.WIZARD_PI_UI === "1";
const waiting = new Map();
let nextDialog = 1;
function ask(question, options) {
	if (!hasUI) throw new Error("ctx.ui dialogs need Wizard's TUI; check ctx.hasUI first");
	const dialog = nextDialog++;
	send({ dialog, question: String(question), options: options.map(String) });
	return new Promise((resolve) => waiting.set(dialog, resolve));
}

const ui = strict("ctx.ui", {
	notify: (text) => (notes.getStore() ?? { push: console.error }).push(String(text)),
	select: async (title, options) => (await ask(title, options)) ?? undefined,
	confirm: async (title, message) => (await ask(message ? `${title}\n${message}` : title, ["Yes", "No"])) === "Yes",
	input: async (title) => (await ask(title, [])) ?? undefined,
	// Wizard has nowhere to show these, as pi has none in its JSON mode.
	setStatus() {},
	setWidget() {},
	setTitle() {},
	setWorkingMessage() {},
});
// pi.appendEntry entries, one JSON line each, in a file per Wizard session.
let session = process.env.WIZARD_PI_SESSION ?? "";
const entriesFile = () =>
	session && process.env.WIZARD_PI_ENTRIES ? join(process.env.WIZARD_PI_ENTRIES, `${session.replace(/[^\w.-]/g, "_")}.jsonl`) : null;
function entries() {
	try {
		return readFileSync(entriesFile(), "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line));
	} catch {
		return [];
	}
}
const sessionManager = strict("ctx.sessionManager", { getEntries: entries, getBranch: entries, getSessionId: () => session });

// A message sent mid-turn queues behind it, so the agent is "idle" for this.
const context = () =>
	strict("ctx", { cwd: process.cwd(), mode: hasUI ? "rpc" : "json", hasUI, ui, sessionManager, signal: undefined, isIdle: () => true });

const handlers = new Map();
const tools = new Map();
const commands = new Map();
const ignored = new Set();
const listeners = new Map();
let started = false;
const before = (name, fn) => (...args) => {
	if (started) throw new Error(`${name}() after startup is not supported in Wizard`);
	return fn(...args);
};

const pi = strict("pi", {
	on(event, handler) {
		if (!handlers.has(event)) handlers.set(event, []);
		handlers.get(event).push(handler);
		return () => handlers.set(event, handlers.get(event).filter((h) => h !== handler));
	},
	registerTool: before("pi.registerTool", (tool) => tools.set(tool.name, tool)),
	registerCommand: before("pi.registerCommand", (name, options) => commands.set(name, options)),
	registerMessageRenderer: () => ignored.add("registerMessageRenderer"),
	registerEntryRenderer: () => ignored.add("registerEntryRenderer"),
	registerToolRenderer: () => ignored.add("registerToolRenderer"),
	appendEntry(customType, data) {
		const file = entriesFile();
		if (!file) throw new Error("pi.appendEntry() needs a Wizard session");
		mkdirSync(process.env.WIZARD_PI_ENTRIES, { recursive: true });
		const entry = { type: "custom", customType, data, id: randomUUID(), timestamp: new Date().toISOString() };
		appendFileSync(file, `${JSON.stringify(entry)}\n`);
	},
	// Wizard queues it as the user's next message.
	sendUserMessage: (content) => send({ message: typeof content === "string" ? content : text(content) }),
	exec: (command, args = [], options = {}) =>
		new Promise((done) =>
			execFile(
				command,
				args,
				{ cwd: options.cwd, signal: options.signal, timeout: options.timeout, maxBuffer: options.maxBuffer ?? 256 << 20 },
				(err, stdout, stderr) =>
					done({ stdout, stderr, code: err ? (typeof err.code === "number" ? err.code : 1) : 0, killed: Boolean(err?.killed), truncated: false }),
			),
		),
	events: {
		on(name, fn) {
			if (!listeners.has(name)) listeners.set(name, new Set());
			listeners.get(name).add(fn);
			return () => listeners.get(name).delete(fn);
		},
		emit: (name, data) => listeners.get(name)?.forEach((fn) => fn(data)),
	},
});

const text = (content) =>
	(content ?? []).map((part) => (part.type === "text" ? part.text : `[${part.type}]`)).join("\n");

// Wizard's tool names as pi spells its built-ins.
const PI_NAMES = { execute: "bash", read_file: "read", write_file: "write", edit_file: "edit", search_files: "grep", list_files: "find" };

async function fire(name, payload) {
	const ctx = context();
	const toolName = PI_NAMES[payload.tool_name] ?? payload.tool_name;
	const fields = {
		tool_call: { toolName, toolCallId: payload.tool_use_id, input: structuredClone(payload.args) },
		tool_result: {
			toolName,
			toolCallId: payload.tool_use_id,
			input: payload.args,
			content: [{ type: "text", text: payload.tool_output ?? "" }],
			isError: Boolean(payload.is_error),
		},
		before_agent_start: { messageType: "user", prompt: payload.prompt ?? "" },
		agent_end: { messages: [] },
	}[name];
	const event = { type: name, ...fields };
	const added = [];
	for (const handler of handlers.get(name) ?? []) {
		const result = await handler(event, ctx);
		if (!result) continue;
		if (name === "tool_call" && result.block) return { block: result.reason || "blocked by a pi extension" };
		if (name === "before_agent_start" && result.systemPrompt !== undefined) {
			throw new Error("before_agent_start: replacing the system prompt is not supported in Wizard");
		}
		if (name === "before_agent_start" && result.message) {
			const content = result.message.content;
			added.push(typeof content === "string" ? content : text(content));
		}
		if (name === "tool_result") throw new Error("tool_result: changing a tool result is not supported in Wizard");
	}
	if (name === "tool_call" && JSON.stringify(event.input) !== JSON.stringify(payload.args)) {
		return { stdout: JSON.stringify({ updated_args: event.input }) };
	}
	return { stdout: added.join("\n") };
}

async function handle(request) {
	switch (request.method) {
		case "tool": {
			const result = await tools.get(request.name).execute(request.call_id ?? "", request.args, undefined, () => {}, context());
			return { text: text(result.content), isError: Boolean(result.isError) };
		}
		case "command":
			await commands.get(request.name).handler(request.args ?? "", context());
			return {};
		case "event":
			return fire(request.event, request.payload ?? {});
		default:
			throw new Error(`unknown request ${request.method}`);
	}
}

process.on("uncaughtException", (err) => console.error(err?.stack ?? String(err)));
process.on("unhandledRejection", (err) => console.error(err?.stack ?? String(err)));

// pi loads extensions with jiti, where `require`, `__filename` and `__dirname` exist in every
// file. Here they are globals worth the entry file's, so a file that needs its own sets them.
const entry = process.argv[2];
Object.assign(globalThis, { require: createRequire(entry), __filename: entry, __dirname: dirname(entry) });

try {
	const module = await import(pathToFileURL(entry).href);
	if (typeof module.default !== "function") throw new Error("the extension has no default export function");
	await module.default(pi);
} catch (err) {
	// A syntax error's stack starts with the file and line.
	const where = err instanceof SyntaxError ? String(err.stack).split("\n")[0] : "";
	send({ error: where.startsWith("/") ? `${where}: ${err.message}` : (err?.message ?? String(err)) });
	process.exit(1);
}
started = true;
send({
	ready: true,
	tools: [...tools.values()].map((t) => ({ name: t.name, description: t.description ?? "", parameters: t.parameters ?? { type: "object" } })),
	commands: [...commands].map(([name, c]) => ({ name, description: c.description ?? "" })),
	events: [...handlers.keys()],
	ignored: [...ignored],
});

// session_start and session_shutdown are this process's start and end.
async function lifecycle(name, fields) {
	for (const handler of handlers.get(name) ?? []) {
		try {
			await handler({ type: name, ...fields }, context());
		} catch (err) {
			console.error(`${name}: ${err?.message ?? err}`);
		}
	}
}
await lifecycle("session_start", { reason: "startup" });

createInterface({ input: process.stdin })
	.on("line", async (line) => {
		const request = JSON.parse(line);
		if (request.dialog) {
			waiting.get(request.dialog)?.(request.answer ?? undefined);
			waiting.delete(request.dialog);
			return;
		}
		// A new Wizard session (/clear, /resume) is a new pi session too.
		if (request.session && request.session !== session) {
			session = request.session;
			await lifecycle("session_start", { reason: "resume" });
		}
		const lines = [];
		notes
			.run(lines, () => handle(request))
			.then(
				(result) => send({ id: request.id, result: { ...result, notes: lines } }),
				(err) => send({ id: request.id, error: err?.message ?? String(err), notes: lines }),
			);
	})
	.on("close", () => lifecycle("session_shutdown", { reason: "quit" }).then(() => process.exit(0)));
