//! Tier 1: extend Wizard at runtime by writing a skill, an MCP server entry, a
//! scripted tool or a subagent under `~/.wizard/`. Live after `/reload`.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::Value;

use super::reply::extract_json_object;
use super::{EvolveOutcome, EvolveRequest, Evolver};
use crate::agent::subagent::{DEFAULT_MAX_STEPS, SubagentConfig};
use crate::config::{Config, StepBudget};
use crate::ext::mcp::{McpConfig, McpServerConfig, McpTransport};
use crate::llm::ChatMessage;
use crate::platform::exe_swap;
use crate::platform::text::clip;
use crate::tools::scripted::ScriptManifest;

/// A Tier-1 extension proposed by the model: one channel plus the artifact
/// to write. Parsed from the single JSON object the planning prompt demands.
#[derive(Debug, Deserialize)]
#[serde(tag = "channel", rename_all = "snake_case")]
enum ChannelProposal {
    Skill(SkillProposal),
    McpServer(McpServerConfig),
    ScriptedTool(ScriptedToolProposal),
    Subagent(SubagentProposal),
}

impl ChannelProposal {
    /// Human-readable channel name for status messages.
    fn label(&self) -> &'static str {
        match self {
            ChannelProposal::Skill(_) => "skill",
            ChannelProposal::McpServer(_) => "MCP server",
            ChannelProposal::ScriptedTool(_) => "scripted tool",
            ChannelProposal::Subagent(_) => "subagent",
        }
    }
}

#[derive(Debug, Deserialize)]
struct SkillProposal {
    name: String,
    #[serde(default)]
    description: Option<String>,
    body: String,
}

#[derive(Debug, Deserialize)]
struct ScriptedToolProposal {
    name: String,
    description: String,
    #[serde(default)]
    interpreter: Option<String>,
    /// Host runtime. `"luajit"` (default) runs in-process; omit alongside a
    /// `.lua` script_name for the same effect.
    #[serde(default)]
    runtime: Option<String>,
    /// Script file name (sanitized; derived from `name` when omitted).
    #[serde(default)]
    script_name: Option<String>,
    script_content: String,
    /// JSON Schema for the tool's arguments object.
    #[serde(default)]
    parameters: Option<Value>,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct SubagentProposal {
    name: String,
    description: String,
    system_prompt: String,
    #[serde(default)]
    tool_scope: Option<Vec<String>>,
    #[serde(default)]
    max_steps: Option<u32>,
}

/// System prompt for the Tier-1 planning turn: pick one channel, emit one
/// JSON object describing the artifact.
const TIER1_SYSTEM_PROMPT: &str = r##"You are Wizard's self-extension planner. Wizard is a local agent that can extend itself at runtime through exactly four channels. Given the user's request, choose the single best channel and respond with ONLY one JSON object — no prose, no markdown fences, no comments.

Channels and their exact JSON shapes:

1. "skill" — knowledge, guidelines, or a workflow. The prompt lists its name and description; the body is read from disk when the skill matches:
{"channel":"skill","name":"kebab-case-name","description":"one-line summary","body":"full markdown content of the skill"}

2. "mcp_server" — register an external Model Context Protocol tool server (computer use, browsers, databases, search, ...):
{"channel":"mcp_server","name":"server-name","transport":"stdio","command":"uvx","args":["mcp-package-name"],"env":{}}
or, for a remote server:
{"channel":"mcp_server","name":"server-name","transport":"http","url":"https://example.com/mcp"}

3. "scripted_tool" — a small LuaJIT script exposed as a tool. Wizard embeds LuaJIT (the just-in-time compiler); scripts run in-process, no external interpreter. Tool arguments arrive as the global Lua table `args`; the project root is the string `cwd`; helpers live under `wizard` (`wizard.read_file`, `wizard.write_file`, `wizard.json_encode`, `wizard.json_decode`, `wizard.runtime`). Print results with `print(...)` (or `return` a value). Prefer Lua. Only set an external `interpreter` (bash/python/…) when the job truly needs one:
{"channel":"scripted_tool","name":"snake_case_name","description":"what it does","runtime":"luajit","script_name":"snake_case_name.lua","script_content":"-- LuaJIT tool\nlocal n = args.n or 0\nprint(n * 2)\n","parameters":{"type":"object","properties":{"n":{"type":"number","description":"..."}},"required":["n"]},"timeout_secs":120}

4. "subagent" — a named, reusable sub-worker with its own prompt and tool scope (no step ceiling by default, it checks in with the parent every 50 steps instead; an optional positive `max_steps` sets a hard cap):
{"channel":"subagent","name":"reviewer","description":"what it is for","system_prompt":"You are ...","tool_scope":["read_file","search_files","git_diff"]}

Tool names available for "tool_scope": read_file, write_file, edit_file, list_files, search_files, execute, git_status, git_diff. Omit "tool_scope" (or use null) to grant the full set.

Picking a channel: use a skill for knowledge or process, an mcp_server for capabilities that live outside Wizard, a scripted_tool (LuaJIT by default) for small executable glue, and a subagent for a specialized, reusable sub-worker. Keep names short and filesystem-safe. Make the artifact complete and immediately usable. For scripted_tool always prefer Lua (`.lua`, `runtime: "luajit"`) unless the user explicitly needs a shell/Python/Node script."##;

impl Evolver {
    // ---- Tier 1: runtime extension ----

    /// Plan and apply one runtime extension. Does not log; callers do, so
    /// the deep-evolve fallback can wrap the outcome first.
    pub(super) async fn run_runtime(&self, request: &EvolveRequest) -> Result<EvolveOutcome> {
        self.status(&format!(
            "Planning a runtime extension for: {}",
            request.description
        ));
        let proposal = self.propose_channel(&request.description).await?;
        self.status(&format!(
            "\nProposed {} extension:\n{}\n",
            proposal.label(),
            proposal_summary(&proposal)
        ));

        let outcome = self.apply_proposal(proposal)?;
        self.status(&format!(
            "Change written under {} — run /reload (or restart Wizard) to activate it.",
            crate::platform::paths::shown("")
        ));
        Ok(outcome)
    }

    /// One dedicated model turn (with one retry) producing a parsed Tier-1
    /// channel proposal.
    async fn propose_channel(&self, description: &str) -> Result<ChannelProposal> {
        let messages = vec![
            ChatMessage::system(TIER1_SYSTEM_PROMPT),
            ChatMessage::user(description),
        ];
        self.propose(
            messages,
            parse_proposal,
            "Reply with ONLY the JSON object for one channel, exactly matching the documented shape — no prose, no code fences.",
        )
        .await
    }

    /// Write the proposed artifact under `~/.wizard/`.
    fn apply_proposal(&self, proposal: ChannelProposal) -> Result<EvolveOutcome> {
        match proposal {
            ChannelProposal::Skill(skill) => self.add_skill(skill),
            ChannelProposal::McpServer(server) => self.register_mcp_server(server),
            ChannelProposal::ScriptedTool(tool) => self.add_scripted_tool(tool),
            ChannelProposal::Subagent(subagent) => self.add_subagent(subagent),
        }
    }

    /// Write `~/.wizard/skills/<name>/SKILL.md` with frontmatter the skills
    /// loader understands.
    fn add_skill(&self, proposal: SkillProposal) -> Result<EvolveOutcome> {
        if proposal.body.trim().is_empty() {
            bail!("the proposed skill has an empty body");
        }
        let name = slugify(&proposal.name, '-')?;
        let dir = Config::skills_dir()?.join(&name);
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join("SKILL.md");

        let mut doc = format!("---\nname: {name}\n");
        if let Some(description) = proposal.description.as_deref() {
            let description = description.replace(['\n', '\r'], " ");
            let description = description.trim();
            if !description.is_empty() {
                doc.push_str(&format!("description: {description}\n"));
            }
        }
        doc.push_str("---\n\n");
        doc.push_str(proposal.body.trim());
        doc.push('\n');

        std::fs::write(&path, doc).with_context(|| format!("writing {}", path.display()))?;
        Ok(EvolveOutcome::SkillAdded { name, path })
    }

    /// Upsert a `[[server]]` entry in `~/.wizard/mcp.toml`.
    fn register_mcp_server(&self, mut server: McpServerConfig) -> Result<EvolveOutcome> {
        server.name = slugify(&server.name, '-')?;
        match server.transport {
            McpTransport::Stdio
                if server
                    .command
                    .as_deref()
                    .is_none_or(|c| c.trim().is_empty()) =>
            {
                bail!("stdio MCP server '{}' is missing a command", server.name)
            }
            McpTransport::Http if server.url.as_deref().is_none_or(|u| u.trim().is_empty()) => {
                bail!("http MCP server '{}' is missing a url", server.name)
            }
            _ => {}
        }

        let path = Config::mcp_config_path()?;
        let mut mcp = McpConfig::load(&path)?;
        let name = server.name.clone();
        let replaced = mcp.servers.iter().any(|s| s.name == name);
        mcp.servers.retain(|s| s.name != name);
        mcp.servers.push(server);
        mcp.save(&path)?;
        if replaced {
            self.status(&format!("Replaced existing MCP server entry '{name}'."));
        }
        Ok(EvolveOutcome::McpServerRegistered { name })
    }

    /// Write the script plus its `<name>.toml` manifest under
    /// `~/.wizard/tools/`. Defaults to embedded LuaJIT (`.lua` +
    /// `runtime = "luajit"`) so evolve glue needs no external interpreter.
    fn add_scripted_tool(&self, proposal: ScriptedToolProposal) -> Result<EvolveOutcome> {
        if proposal.script_content.trim().is_empty() {
            bail!("the proposed scripted tool has an empty script");
        }
        let tool_name = slugify(&proposal.name, '_')?;
        let dir = Config::scripted_tools_dir()?;
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;

        let interpreter = proposal
            .interpreter
            .as_deref()
            .map(str::trim)
            .filter(|i| !i.is_empty())
            .map(str::to_string);
        let runtime = proposal
            .runtime
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(|r| r.to_ascii_lowercase());

        // Default channel is LuaJIT: if the model omitted both runtime and a
        // non-Lua interpreter, host it in-process.
        let wants_luajit = match (runtime.as_deref(), interpreter.as_deref()) {
            (Some(r), _) if r == "luajit" || r == "lua" || r == "embedded" => true,
            (Some(r), _) if r == "external" || r == "process" || r == "shell" => false,
            (None, Some(i)) => {
                let i = i.to_ascii_lowercase();
                i.contains("luajit") || i == "lua" || i.ends_with("/lua") || i.ends_with("/luajit")
            }
            (None, None) => {
                // Peek at script_name / content shebang before defaulting.
                let name = proposal.script_name.as_deref().unwrap_or("");
                let content = proposal.script_content.trim_start();
                if name.ends_with(".lua") || content.starts_with("--") {
                    true
                } else if content.starts_with("#!")
                    || name.ends_with(".sh")
                    || name.ends_with(".py")
                    || name.ends_with(".js")
                {
                    false
                } else {
                    // Bare proposal with no signals → LuaJIT.
                    true
                }
            }
            _ => false,
        };

        let interpreter = if cfg!(windows) && !wants_luajit {
            interpreter.or_else(|| Some(windows_interpreter(&proposal.script_content)))
        } else {
            interpreter
        };

        let script_file = match proposal.script_name.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => sanitize_file_name(name)?,
            _ => format!(
                "{}.{}",
                slugify(&proposal.name, '-')?,
                if wants_luajit {
                    "lua"
                } else {
                    script_extension(interpreter.as_deref())
                }
            ),
        };
        let script_path = dir.join(&script_file);

        let mut content = proposal.script_content;
        if !content.ends_with('\n') {
            content.push('\n');
        }

        // External scripts with neither a shebang nor an interpreter cannot
        // run; default the interpreter to `sh` rather than write a dud tool.
        // LuaJIT tools need neither.
        let interpreter = if wants_luajit {
            None
        } else {
            interpreter.or_else(|| (!content.starts_with("#!")).then(|| "sh".to_string()))
        };
        let runtime = if wants_luajit {
            Some("luajit".to_string())
        } else {
            runtime.filter(|r| r != "luajit" && r != "lua" && r != "embedded")
        };

        std::fs::write(&script_path, content)
            .with_context(|| format!("writing {}", script_path.display()))?;
        if wants_luajit {
            // Lua tools are read by the interpreter, never exec'd, and this
            // may be overwriting an executable tool of the same name, so the
            // execute bit has to come off rather than merely not go on.
            exe_swap::clear_executable(&script_path)?;
        } else {
            exe_swap::set_executable(&script_path)?;
        }

        let parameters = match proposal.parameters {
            Some(value) if value.is_object() => value,
            _ => serde_json::json!({ "type": "object", "properties": {} }),
        };
        let manifest = ScriptManifest {
            name: tool_name.clone(),
            description: proposal.description,
            script: script_file,
            interpreter,
            runtime,
            parameters,
            timeout_secs: proposal.timeout_secs,
        };
        let manifest_path = dir.join(format!("{tool_name}.toml"));
        let raw =
            toml::to_string_pretty(&manifest).context("serializing scripted tool manifest")?;
        std::fs::write(&manifest_path, raw)
            .with_context(|| format!("writing {}", manifest_path.display()))?;

        Ok(EvolveOutcome::ScriptedToolAdded {
            name: tool_name,
            path: manifest_path,
        })
    }

    /// Write a subagent definition to `~/.wizard/subagents/<name>.toml`.
    fn add_subagent(&self, proposal: SubagentProposal) -> Result<EvolveOutcome> {
        if proposal.system_prompt.trim().is_empty() {
            bail!("the proposed subagent has an empty system prompt");
        }
        let name = slugify(&proposal.name, '-')?;
        let config = SubagentConfig {
            name: name.clone(),
            description: proposal.description,
            system_prompt: proposal.system_prompt,
            tool_scope: proposal.tool_scope,
            // A proposal that names no ceiling gets the same default a
            // hand-written file gets: none, with step check-ins to the parent
            // instead. An explicit positive count is a hard cap.
            max_steps: proposal
                .max_steps
                .map_or(DEFAULT_MAX_STEPS, StepBudget::new),
        };
        let dir = Config::wizard_dir()?.join("subagents");
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(format!("{name}.toml"));
        let raw = toml::to_string_pretty(&config).context("serializing subagent config")?;
        std::fs::write(&path, raw).with_context(|| format!("writing {}", path.display()))?;
        Ok(EvolveOutcome::SubagentAdded { name })
    }
}

/// Human-readable proposal preview printed before the change is applied.
fn proposal_summary(proposal: &ChannelProposal) -> String {
    match proposal {
        ChannelProposal::Skill(skill) => format!(
            "skill '{}' — {}\n\n{}",
            skill.name,
            skill.description.as_deref().unwrap_or("(no description)"),
            clip(&skill.body, 2000, "…")
        ),
        ChannelProposal::McpServer(server) => format!(
            "MCP server '{}':\n{}",
            server.name,
            toml::to_string_pretty(server).unwrap_or_else(|_| format!("{server:?}"))
        ),
        ChannelProposal::ScriptedTool(tool) => format!(
            "scripted tool '{}' — {}\n\n{}",
            tool.name,
            tool.description,
            clip(&tool.script_content, 2000, "…")
        ),
        ChannelProposal::Subagent(subagent) => format!(
            "subagent '{}' — {}\n\nsystem prompt:\n{}",
            subagent.name,
            subagent.description,
            clip(&subagent.system_prompt, 2000, "…")
        ),
    }
}

/// Parse the model's reply into a Tier-1 channel proposal.
fn parse_proposal(reply: &str) -> Result<ChannelProposal> {
    let value = extract_json_object(reply)?;
    serde_json::from_value(value)
        .map_err(|err| anyhow!("the proposal JSON did not match any channel shape: {err}"))
}

/// Reduce a free-form name to a lowercase filesystem-safe slug joined by
/// `sep`. Errors when nothing usable remains (defends against path
/// traversal and junk names from the model).
fn slugify(raw: &str, sep: char) -> Result<String> {
    let mut out = String::new();
    let mut prev_sep = true;
    for c in raw.trim().chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
            prev_sep = false;
        } else if !prev_sep {
            out.push(sep);
            prev_sep = true;
        }
    }
    let out = out.trim_matches(sep).to_string();
    if out.is_empty() {
        bail!("'{raw}' does not reduce to a usable name");
    }
    Ok(out)
}

/// Reduce a proposed script file name to a safe basename (no directories,
/// no traversal, conservative character set).
fn sanitize_file_name(raw: &str) -> Result<String> {
    let name: String = Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| {
            n.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                        c
                    } else {
                        '-'
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let name = name.trim_matches(['.', '-']).to_string();
    if name.is_empty() {
        bail!("'{raw}' is not a usable file name");
    }
    Ok(name)
}

/// Pick a script extension from the interpreter name.
fn script_extension(interpreter: Option<&str>) -> &'static str {
    match interpreter {
        Some(i) if i.contains("python") => "py",
        Some(i) if i.contains("node") || i.contains("deno") || i.contains("bun") => "js",
        Some(i)
            if i.contains("luajit")
                || i == "lua"
                || i.ends_with("/lua")
                || i.ends_with("/luajit") =>
        {
            "lua"
        }
        Some(i) if i.contains("powershell") || i.contains("pwsh") => "ps1",
        _ => "sh",
    }
}

/// What runs `script` on Windows, which does not read a shebang: the program
/// the shebang names, or else PowerShell.
fn windows_interpreter(script: &str) -> String {
    let shebang = script
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("#!"));
    let mut words = shebang.unwrap_or_default().split_whitespace().peekable();
    let mut program = words
        .next()
        .map(|path| path.rsplit('/').next().unwrap_or(path));
    if program == Some("env") {
        while words.next_if(|word| word.starts_with('-')).is_some() {}
        program = words.next();
    }
    match program {
        None => "powershell -NoProfile -ExecutionPolicy Bypass -File".to_string(),
        // the Windows installer has no `python3`
        Some("python3") => "python".to_string(),
        Some(program) => std::iter::once(program)
            .chain(words)
            .collect::<Vec<_>>()
            .join(" "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::Tool;
    use crate::tools::subagent_tasks::CHECK_IN_EVERY;

    #[test]
    fn windows_runs_a_script_with_what_its_shebang_names() {
        for (script, program) in [
            ("#!/bin/sh\necho", "sh"),
            ("#!/usr/bin/env python3\n", "python"),
            (
                "#!/usr/bin/env -S node --no-warnings\n",
                "node --no-warnings",
            ),
        ] {
            assert_eq!(windows_interpreter(script), program);
        }
        let shell = windows_interpreter("Get-Date");
        assert_eq!(script_extension(Some(&shell)), "ps1");
    }

    #[test]
    fn slugify_normalizes_names() {
        assert_eq!(
            slugify("Conventional Commits!", '-').unwrap(),
            "conventional-commits"
        );
        assert_eq!(slugify("  ../../Evil Name  ", '-').unwrap(), "evil-name");
        assert_eq!(slugify("mermaid PNG", '_').unwrap(), "mermaid_png");
        assert!(slugify("///", '-').is_err());
    }

    #[test]
    fn sanitize_file_name_strips_directories() {
        assert_eq!(sanitize_file_name("../../evil.sh").unwrap(), "evil.sh");
        assert_eq!(sanitize_file_name("tool name.sh").unwrap(), "tool-name.sh");
        assert!(sanitize_file_name("..").is_err());
    }

    #[test]
    fn parses_each_channel_proposal() {
        let skill: ChannelProposal = serde_json::from_str(
            r#"{"channel":"skill","name":"commits","description":"d","body":"b"}"#,
        )
        .unwrap();
        assert_eq!(skill.label(), "skill");

        let mcp: ChannelProposal = serde_json::from_str(
            r#"{"channel":"mcp_server","name":"computer-use","transport":"stdio","command":"uvx","args":["mcp-computer-use"]}"#,
        )
        .unwrap();
        assert_eq!(mcp.label(), "MCP server");

        let tool: ChannelProposal = serde_json::from_str(
            r##"{"channel":"scripted_tool","name":"mermaid_png","description":"d","script_content":"#!/bin/sh\necho hi","parameters":{"type":"object"}}"##,
        )
        .unwrap();
        assert_eq!(tool.label(), "scripted tool");

        let sub: ChannelProposal = serde_json::from_str(
            r#"{"channel":"subagent","name":"reviewer","description":"d","system_prompt":"p","tool_scope":["read_file"],"max_steps":10}"#,
        )
        .unwrap();
        assert_eq!(sub.label(), "subagent");
    }

    #[test]
    fn an_evolved_subagent_gets_the_documented_step_ceiling() {
        // A subagent proposal that names no `max_steps` lands on the same
        // default as a hand-written file (no ceiling), and an explicit count
        // is written as a hard cap.
        let evolver = Evolver::new(Config::default());
        let outcome = evolver
            .add_subagent(SubagentProposal {
                name: "reviewer".into(),
                description: "audits diffs".into(),
                system_prompt: "You review diffs.".into(),
                tool_scope: Some(vec!["read_file".into()]),
                max_steps: None,
            })
            .expect("write the subagent");
        let EvolveOutcome::SubagentAdded { name } = outcome else {
            panic!("expected SubagentAdded, got {outcome:?}");
        };
        let path = Config::wizard_dir()
            .unwrap()
            .join("subagents")
            .join(format!("{name}.toml"));
        let raw = std::fs::read_to_string(&path).unwrap();
        let written: SubagentConfig = toml::from_str(&raw).unwrap();
        assert_eq!(written.max_steps, DEFAULT_MAX_STEPS, "{raw}");

        // An explicit count is a hard cap.
        let outcome = evolver
            .add_subagent(SubagentProposal {
                name: "sprinter".into(),
                description: "stops early".into(),
                system_prompt: "You stop early.".into(),
                tool_scope: None,
                max_steps: Some(12),
            })
            .expect("write the subagent");
        let EvolveOutcome::SubagentAdded { name } = outcome else {
            panic!("expected SubagentAdded, got {outcome:?}");
        };
        let raw = std::fs::read_to_string(
            Config::wizard_dir()
                .unwrap()
                .join("subagents")
                .join(format!("{name}.toml")),
        )
        .unwrap();
        let written: SubagentConfig = toml::from_str(&raw).unwrap();
        assert_eq!(written.max_steps.cap(), Some(12), "{raw}");
    }

    #[test]
    fn the_subagent_prompt_states_the_ceiling_the_writer_applies() {
        // The planner prompt and add_subagent are one contract: the model is
        // told what an omitted `max_steps` will mean, and the doc quotes the
        // same number. A prompt that says "no step ceiling by default" while
        // the writer applies one (or the reverse) makes the model reach for an
        // explicit value to get the behaviour it already had.
        assert_eq!(DEFAULT_MAX_STEPS.cap(), None);
        let stated = format!("checks in with the parent every {CHECK_IN_EVERY} steps");
        assert!(
            TIER1_SYSTEM_PROMPT.contains(&stated),
            "the evolve prompt must describe the default add_subagent writes ({stated})"
        );
        let doc = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/evolve.md"))
            .expect("read docs/evolve.md");
        assert!(
            doc.contains("no step ceiling by default"),
            "docs/evolve.md must state the same default"
        );
    }

    #[test]
    fn script_extension_matches_interpreter() {
        assert_eq!(script_extension(Some("python3")), "py");
        assert_eq!(script_extension(Some("node")), "js");
        assert_eq!(script_extension(Some("bash")), "sh");
        assert_eq!(script_extension(Some("luajit")), "lua");
        assert_eq!(script_extension(None), "sh");
    }

    #[test]
    fn add_scripted_tool_defaults_to_embedded_luajit() {
        let config = Config::default();
        let evolver = Evolver::new(config);
        let outcome = evolver
            .add_scripted_tool(ScriptedToolProposal {
                name: "double_it".into(),
                description: "double a number".into(),
                interpreter: None,
                runtime: None,
                script_name: None,
                script_content: "print((args.n or 0) * 2)".into(),
                parameters: Some(serde_json::json!({
                    "type": "object",
                    "properties": { "n": { "type": "number" } }
                })),
                timeout_secs: None,
            })
            .expect("write lua tool");
        let EvolveOutcome::ScriptedToolAdded { name, path } = outcome else {
            panic!("expected ScriptedToolAdded, got {outcome:?}");
        };
        assert_eq!(name, "double_it");
        let manifest_raw = std::fs::read_to_string(&path).unwrap();
        assert!(
            manifest_raw.contains("luajit") || manifest_raw.contains(".lua"),
            "manifest should mark LuaJIT:\n{manifest_raw}"
        );
        let manifest: ScriptManifest = toml::from_str(&manifest_raw).unwrap();
        assert!(
            manifest.script.ends_with(".lua"),
            "script file should be .lua, got {}",
            manifest.script
        );
        assert_eq!(manifest.runtime.as_deref(), Some("luajit"));
        assert!(manifest.interpreter.is_none());

        // And it actually runs through the embedded JIT.
        let tool = crate::tools::scripted::ScriptedTool::load(&path).unwrap();
        let cwd = path.parent().unwrap().to_path_buf();
        let out = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(tool.execute(
                serde_json::json!({ "n": 21 }),
                &crate::tools::ToolContext::new(&cwd),
            ))
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("42"), "{}", out.content);
    }

    #[cfg(unix)]
    #[test]
    fn a_lua_tool_replacing_a_shell_tool_loses_the_execute_bit() {
        // Same tool name, twice: first an external shell script (written 0755
        // because the kernel runs it), then a LuaJIT tool (read by the
        // embedded interpreter). The second write lands on the first file, and
        // a Lua source file that is still 0755 is a file something will
        // eventually try to exec.
        let evolver = Evolver::new(Config::default());
        let shell_tool = evolver
            .add_scripted_tool(ScriptedToolProposal {
                name: "swappable".into(),
                description: "shell first".into(),
                interpreter: Some("sh".into()),
                runtime: None,
                script_name: Some("swappable.script".into()),
                script_content: "echo hi\n".into(),
                parameters: None,
                timeout_secs: None,
            })
            .expect("write the shell tool");
        let EvolveOutcome::ScriptedToolAdded { path, .. } = shell_tool else {
            panic!("expected ScriptedToolAdded");
        };
        let script = path.with_file_name("swappable.script");
        assert!(
            crate::platform::host::is_executable(&script),
            "{}",
            script.display()
        );

        evolver
            .add_scripted_tool(ScriptedToolProposal {
                name: "swappable".into(),
                description: "lua second".into(),
                interpreter: None,
                runtime: Some("luajit".into()),
                script_name: Some("swappable.script".into()),
                script_content: "print('hi')".into(),
                parameters: None,
                timeout_secs: None,
            })
            .expect("write the lua tool");
        assert!(
            !crate::platform::host::is_executable(&script),
            "a Lua tool must not keep the execute bit of the tool it replaced"
        );
        // What exactly `clear_executable` leaves behind is that function's
        // property, asserted in `platform::exe_swap`'s own tests. What matters
        // here is only that this module calls it on the replacing write.

        let _ = std::fs::remove_file(&script);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn add_scripted_tool_keeps_external_shell_when_asked() {
        let config = Config::default();
        let evolver = Evolver::new(config);
        let outcome = evolver
            .add_scripted_tool(ScriptedToolProposal {
                name: "echo_shell".into(),
                description: "shell echo".into(),
                interpreter: Some("sh".into()),
                runtime: None,
                script_name: Some("echo_shell.sh".into()),
                script_content: "#!/bin/sh\necho hi\n".into(),
                parameters: None,
                timeout_secs: None,
            })
            .expect("write shell tool");
        let EvolveOutcome::ScriptedToolAdded { path, .. } = outcome else {
            panic!("expected ScriptedToolAdded");
        };
        let manifest: ScriptManifest =
            toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(manifest.script.ends_with(".sh"));
        assert_eq!(manifest.interpreter.as_deref(), Some("sh"));
        assert!(manifest.runtime.is_none());
    }
}
