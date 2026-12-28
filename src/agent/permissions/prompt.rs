//! What an approval prompt offers and says.
//!
//! The policy decides *that* a call needs approval ([`super::Decision::Ask`]).
//! This module decides what the person is shown: which tools Claude Code asks
//! about at all, the "don't ask again" rule on offer, and the text a refusal
//! carries back to the model.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Policy, shell};
use crate::ext::hooks::toolmap::{self, ToolClass};

/// Tools Claude Code asks about outside read-only access: shell commands,
/// file edits, the web, MCP servers, and the few tools that run code or
/// leave a process behind. Everything else (the todo list, questions to the
/// user, subagents, task control) runs without asking in every mode.
pub fn asks_in_claude(tool: &str) -> bool {
    match toolmap::class(tool) {
        ToolClass::Shell | ToolClass::Edit | ToolClass::Web | ToolClass::Mcp => true,
        ToolClass::Read => false,
        ToolClass::Other => matches!(
            toolmap::claude_name(tool).as_str(),
            "Monitor"
                | "Workflow"
                | "run_code"
                | "generate_image"
                | "CronCreate"
                | "ScheduleWakeup"
                | "computer"
        ),
    }
}

/// How long a "don't ask again" answer lasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    /// Written to the project's `.claude/settings.local.json` as an allow
    /// rule, and added to the rules in force.
    Project,
    /// This session only. For file edits this switches to `acceptEdits`; for
    /// anything else (a destructive command) it adds an allow rule that is
    /// not written down.
    Session,
}

/// The "yes, and don't ask again" answer on offer for one prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    /// The option text, as Claude Code words it.
    pub label: String,
    /// Allow rules the answer adds. Empty for the edits-this-session offer.
    pub rules: Vec<String>,
    pub scope: Scope,
}

/// The "don't ask again" offer for a call, or `None` when no rule would say
/// what was approved (a command that cannot be split cleanly).
pub fn offer(tool: &str, args: &Value, cwd: &Path) -> Option<Offer> {
    let name = toolmap::claude_name(tool);
    match toolmap::class(tool) {
        ToolClass::Shell => {
            let command = args.get("command").and_then(Value::as_str)?;
            let parts = shell::split(command);
            if parts.unparseable {
                return None;
            }
            let mut patterns: Vec<String> = Vec::new();
            for sub in &parts.commands {
                if shell::is_read_only(sub) {
                    continue;
                }
                let pattern = command_pattern(sub)?;
                if !patterns.contains(&pattern) {
                    patterns.push(pattern);
                }
            }
            if patterns.is_empty() {
                return None;
            }
            // A yes to a destructive command is not written down: it lasts
            // the session.
            let (scope, lasts) = match parts.commands.iter().any(|sub| forgets(sub)) {
                true => (Scope::Session, "during this session".to_string()),
                false => (
                    Scope::Project,
                    format!("in {} {}", cwd.display(), saved_in(cwd)),
                ),
            };
            Some(Offer {
                label: format!(
                    "Yes, and don't ask again for {} commands {lasts}",
                    patterns.join(", "),
                ),
                rules: patterns.iter().map(|p| format!("Bash({p})")).collect(),
                scope,
            })
        }
        ToolClass::Edit => Some(Offer {
            label: "Yes, allow all edits and file commands during this session".to_string(),
            rules: Vec::new(),
            scope: Scope::Session,
        }),
        ToolClass::Web if name == "WebFetch" => {
            // Read the way the rule will be matched, or the saved rule never is.
            let host = args
                .get("url")
                .and_then(Value::as_str)
                .filter(|url| url.contains("://"))
                .and_then(super::rule::host_of)
                .filter(|host| !host.is_empty())?;
            Some(Offer {
                label: format!("Yes, and don't ask again for {host} {}", saved_in(cwd)),
                rules: vec![format!("WebFetch(domain:{host})")],
                scope: Scope::Project,
            })
        }
        // A script no one named has nothing a rule could say about it.
        ToolClass::Other if name == "Workflow" => saved_workflow(args).map(|workflow| Offer {
            label: format!(
                "Yes, and don't ask again for workflow {workflow} {}",
                saved_in(cwd)
            ),
            rules: vec![format!("Workflow({workflow})")],
            scope: Scope::Project,
        }),
        _ => Some(Offer {
            label: format!("Yes, and don't ask again for {name} {}", saved_in(cwd)),
            rules: vec![name],
            scope: Scope::Project,
        }),
    }
}

/// Where a rule for the project is written, for the end of the option.
fn saved_in(cwd: &Path) -> String {
    let file = super::settings_local_path(cwd);
    format!(
        "(saved in {})",
        file.strip_prefix(cwd).unwrap_or(&file).display()
    )
}

/// A yes to this command is for this session and no longer.
fn forgets(sub: &str) -> bool {
    shell::is_destructive(sub) || shell::removes(sub)
}

/// The saved workflow a `Workflow` call names, when it runs one by name. A
/// call with a `scriptPath` runs that file whatever `name` says, so a rule on
/// the name would approve something else.
pub fn saved_workflow(args: &Value) -> Option<&str> {
    if args.get("scriptPath").and_then(Value::as_str).is_some() {
        return None;
    }
    args.get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
}

/// What a "don't ask again" rule for one command should cover: the program,
/// plus its subcommand for the tools that have them (`git commit:*`,
/// `npm run:*`, `cargo test:*`). A destructive command, any `rm`, and a
/// command that runs another get themselves and nothing wider: a yes to
/// `rm -rf build` must not be a yes to `rm -rf ~`, nor `bash -c ls` to
/// `bash -c` anything. So does a command whose subcommand cannot be told:
/// `git:*` would be a yes to `git push`. `None` when a rule would read the
/// text as a pattern.
fn command_pattern(sub: &str) -> Option<String> {
    let exact = || (!sub.contains(['(', ')', '*'])).then(|| sub.to_string());
    if forgets(sub) || shell::runs_another(sub) {
        return exact();
    }
    let stripped = shell::strip_prefixes(sub);
    let mut words = stripped.split_whitespace();
    let program = words.next()?;
    if program.contains(['(', ')', '*', '"', '\'', '\\']) {
        return None;
    }
    const WITH_SUBCOMMAND: [&str; 12] = [
        "git", "npm", "pnpm", "yarn", "cargo", "docker", "kubectl", "go", "pip", "uv", "gh", "make",
    ];
    if !WITH_SUBCOMMAND.contains(&program) {
        return Some(format!("{program}:*"));
    }
    // The rule is a prefix of the command as written, so git's own options
    // before the subcommand are part of it.
    let mut prefix = vec![program];
    while let Some(word) = words.next() {
        if word.contains(['(', ')', '*', '"', '\'', '\\']) {
            return exact();
        }
        prefix.push(word);
        if program == "git" && matches!(word, "-C" | "-c" | "--git-dir" | "--work-tree") {
            match words.next() {
                Some(value) if !value.contains(['(', ')', '*', '"', '\'', '\\']) => {
                    prefix.push(value);
                }
                _ => return exact(),
            }
        } else if program == "git"
            && (matches!(word, "-P" | "-p" | "--paginate" | "--no-pager" | "--bare")
                || word.starts_with("--git-dir=")
                || word.starts_with("--work-tree="))
        {
        } else if word.starts_with(|c: char| c.is_ascii_alphabetic())
            && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Some(format!("{}:*", prefix.join(" ")));
        } else {
            return exact();
        }
    }
    exact()
}

/// What the model reads when the person said no, with what they typed.
pub fn rejection(feedback: Option<&str>) -> String {
    match feedback.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => format!(
            "The user doesn't want to proceed with this tool use. The tool use was rejected \
             (eg. if it was a file edit, the new_string was NOT written to the file). To tell \
             you how to proceed, the user said:\n{text}"
        ),
        None => "The user doesn't want to proceed with this tool use. The tool use was rejected \
                 (eg. if it was a file edit, the new_string was NOT written to the file). STOP \
                 what you are doing and wait for the user to tell you how to proceed."
            .to_string(),
    }
}

/// How a transcript shows a tool result that is a refusal: `denied`, with
/// why when the refusal gave a reason of its own. `None` for any other
/// result. Read from the text, so a session read back from disk shows the
/// same as the live turn did. The looks keep the same list in
/// `agent_core::denied`.
pub fn denial(result: &str) -> Option<String> {
    let result = result.trim_start();
    let because = |said: &str| format!("denied: {}", said.trim());
    if result.starts_with("The user doesn't want to proceed with this tool use.") {
        return Some(match result.split_once("the user said:\n") {
            Some((_, said)) => because(said),
            None => "denied".to_string(),
        });
    }
    if let Some(reason) = result.strip_prefix("blocked by pre_tool_use hook: ") {
        return Some(because(reason));
    }
    if result.starts_with("blocked by plan mode: ")
        || (result.starts_with("Cannot write to ") && result.contains(" while in plan mode: "))
    {
        return Some("denied: plan mode".to_string());
    }
    if result.starts_with("Permission to use ") {
        if let Some((_, by)) = result.split_once(" has been denied by ") {
            return Some(match by.split_once(": ") {
                Some((_, said)) => because(said),
                None => "denied".to_string(),
            });
        }
        return result
            .contains(" has been denied")
            .then(|| "denied".to_string());
    }
    let refused = ["Claude requested permissions to ", "Auto mode refused "]
        .iter()
        .any(|start| result.starts_with(start))
        || result.ends_with("Add an allow rule, or answer with a PermissionRequest hook.")
        || (result.starts_with("Workflow ") && result.ends_with(" blocked by permission rules"))
        || result.contains(" is not available in this turn; use only the tools you were given");
    refused.then(|| "denied".to_string())
}

impl Policy {
    /// What a call that needed approval and found nobody to give it says to
    /// the model, in Claude Code's words.
    pub fn refusal(&self, tool: &str, args: &Value) -> String {
        let name = toolmap::claude_name(tool);
        match toolmap::class(tool) {
            ToolClass::Edit => {
                let target = toolmap::paths(tool, args)
                    .first()
                    .map(|path| super::absolutize(path, &self.cwd).display().to_string())
                    .unwrap_or_default();
                format!(
                    "Claude requested permissions to write to {target}, but you haven't granted \
                     it yet."
                )
            }
            ToolClass::Shell => self.shell_refusal(args),
            _ => format!(
                "Claude requested permissions to use {name}, but you haven't granted it yet."
            ),
        }
    }

    fn shell_refusal(&self, args: &Value) -> String {
        let command = args.get("command").and_then(Value::as_str).unwrap_or("");
        let parts = shell::split(command);
        let pending: Vec<&String> = parts
            .commands
            .iter()
            .filter(|sub| !shell::is_read_only(sub) && !self.covers_command(sub))
            .collect();
        if parts.commands.len() > 1 && !pending.is_empty() && !parts.unparseable {
            return format!(
                "This Bash command contains multiple operations. The following parts require \
                 approval: {}",
                pending
                    .iter()
                    .map(|sub| sub.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        if parts.commands.len() == 1
            && !parts.unparseable
            && shell::is_file_command(&parts.commands[0], &self.cwd)
        {
            let program = shell::strip_prefixes(&parts.commands[0]);
            let program = program.split_whitespace().next().unwrap_or("");
            let operand = parts.commands[0]
                .split_whitespace()
                .skip(1)
                .find(|word| !word.starts_with('-'))
                .unwrap_or("");
            let target = super::absolutize(operand, &self.cwd);
            return format!(
                "{program} in '{}' needs approval. The path is inside the working directories \
                 for this session ('{}'), and Claude Code asks before a shell command creates, \
                 changes or removes files there.",
                target.display(),
                self.cwd.display()
            );
        }
        "This command requires approval".to_string()
    }
}

#[cfg(test)]
mod denial_tests {
    use super::denial;

    #[test]
    fn every_refusal_reads_as_denied() {
        for (said, shown) in [
            (
                "Permission to use Bash with command ls has been denied.",
                "denied",
            ),
            (
                "Permission to use Bash has been denied by a hook: not today",
                "denied: not today",
            ),
            (
                "blocked by pre_tool_use hook: not today",
                "denied: not today",
            ),
            (
                "blocked by plan mode: only read-only tools are allowed",
                "denied: plan mode",
            ),
            (
                "Cannot write to /p/a while in plan mode: only read-only tools are allowed",
                "denied: plan mode",
            ),
            (
                "x needs approval. No one is available to approve it. Add an allow rule, or \
                 answer with a PermissionRequest hook.",
                "denied",
            ),
            ("Workflow ship blocked by permission rules", "denied"),
        ] {
            assert_eq!(denial(said).as_deref(), Some(shown), "{said}");
        }
        for said in ["No such file or directory", "cp: Permission denied"] {
            assert_eq!(denial(said), None, "{said}");
        }
    }
}
