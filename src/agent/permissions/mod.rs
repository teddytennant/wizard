//! Permission rules and modes, in Claude Code's vocabulary.
//!
//! Rules are `Tool` or `Tool(specifier)` strings in three lists, `deny`,
//! `ask` and `allow`. A call is checked against them in that order and the
//! first list with a match decides, whatever the specificity: an allow rule
//! cannot carve an exception out of a deny.
//!
//! Wizard's own `default` runs anything no rule objects to. Naming a mode
//! (`--permission-mode default`, `acceptEdits`, `plan`) opts in to Claude
//! Code's: writes, commands and other side effects are asked about, by a
//! `PermissionRequest` hook first and then by whoever is at the surface. See
//! `docs/permissions.md`.

pub mod judge;
#[cfg(test)]
pub(crate) mod judge_tests;
mod persist;
mod prompt;
mod rule;
mod shell;
mod split;
// What they read is written for `sh`.
#[cfg(all(test, unix))]
mod split_tests;

use crate::platform::paths::Resolve as _;
use serde_json::Value;
use std::path::PathBuf;

pub use persist::{persist_allow, settings_local_path};
pub use prompt::{Offer, Scope, denial, offer, rejection};
pub use rule::{Rule, absolutize};

use crate::ext::hooks::toolmap::{self, ToolClass};
use crate::tools::ToolAccess;

pub use crate::config::PermissionMode;

impl std::fmt::Display for PermissionMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a `Workflow` call that needs approval says, in Claude Code's words.
const REVIEW_WORKFLOW: &str = "Review dynamic workflow before running";

/// What the policy says about one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Refused, with the text the model reads.
    Deny(String),
    /// Needs an approver. With nobody to ask, this is a refusal; a
    /// `PermissionRequest` hook is the approver.
    Ask(String),
    /// `auto` mode: the judge decides. The text is what asking would say if
    /// the judge cannot answer.
    Judge(String),
}

/// The rules and mode in force for a session.
#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub mode: PermissionMode,
    pub allow: Vec<Rule>,
    pub deny: Vec<Rule>,
    pub ask: Vec<Rule>,
    pub cwd: PathBuf,
    /// A mode was named, so `default` means Claude Code's `default`: ask
    /// before writes, commands and the like. Off, `default` is Wizard's own
    /// and runs whatever no rule objects to.
    pub claude_defaults: bool,
    /// `additionalDirectories` and `--add-dir`: directories that count as
    /// inside the project for `acceptEdits`.
    pub extra_dirs: Vec<PathBuf>,
}

impl Policy {
    /// An empty policy rooted at `cwd`.
    pub fn new(cwd: PathBuf) -> Self {
        Policy {
            cwd,
            ..Policy::default()
        }
    }

    /// True when no rule is set and the mode is the default: checking would
    /// change nothing.
    pub fn is_inert(&self) -> bool {
        self.allow.is_empty()
            && self.deny.is_empty()
            && self.ask.is_empty()
            && !self.claude_defaults
            && self.mode == PermissionMode::Default
    }

    /// Claude Code's `default` is in force: edits and commands ask first.
    pub fn asks_first(&self) -> bool {
        self.claude_defaults && self.mode == PermissionMode::Default
    }

    /// The mode to name to anyone reading: it says what happens to a call no
    /// rule matches. Wizard's own `default`, where no mode was named, asks
    /// about nothing, which is what `bypassPermissions` says; `default` there
    /// would promise a prompt that never comes.
    pub fn reported_mode(&self) -> PermissionMode {
        if self.mode == PermissionMode::Default && !self.claude_defaults {
            PermissionMode::BypassPermissions
        } else {
            self.mode
        }
    }

    /// Decide one call. `access` is the tool's own claim about what it
    /// touches ([`ToolAccess`]).
    pub fn check(&self, tool: &str, access: ToolAccess, args: &Value) -> Decision {
        let name = toolmap::claude_name(tool);
        let what = describe(tool, args);
        let workflow = name == "Workflow";

        if self.deny.iter().any(|rule| self.denies(rule, tool, args)) {
            return Decision::Deny(match prompt::saved_workflow(args).filter(|_| workflow) {
                Some(saved) => format!("Workflow {saved} blocked by permission rules"),
                None => format!("Permission to use {name}{what} has been denied."),
            });
        }
        if let Some(rule) = self.cannot_tell(&self.deny, tool, args) {
            return Decision::Deny(format!(
                "Permission to use {name}{what} has been denied: it cannot be read to the end (is a \
                 quote, a substitution or a here-document left open?), so there is no telling \
                 whether the deny rule {} applies. Write it more simply.",
                rule.raw
            ));
        }
        if self.ask_rule_matches(tool, args) {
            return Decision::Ask(if workflow {
                REVIEW_WORKFLOW.to_string()
            } else {
                format!("{name}{what} requires approval (ask rule).")
            });
        }
        let read_only = access == ToolAccess::ReadOnly;
        match self.mode {
            PermissionMode::Default if self.claude_defaults => {
                if read_only || !prompt::asks_in_claude(tool) || self.allowed(tool, args) {
                    Decision::Allow
                } else if workflow {
                    Decision::Ask(REVIEW_WORKFLOW.to_string())
                } else {
                    Decision::Ask(format!("{name}{what} needs approval."))
                }
            }
            PermissionMode::Default | PermissionMode::BypassPermissions => Decision::Allow,
            PermissionMode::Auto => {
                if read_only || !prompt::asks_in_claude(tool) || self.allowed(tool, args) {
                    Decision::Allow
                } else {
                    Decision::Judge(format!("{name}{what} needs approval in auto mode."))
                }
            }
            PermissionMode::Plan => {
                if read_only {
                    Decision::Allow
                } else {
                    Decision::Deny(format!(
                        "Permission to use {name}{what} has been denied because the session is in plan mode."
                    ))
                }
            }
            PermissionMode::DontAsk => {
                if read_only || self.allowed(tool, args) {
                    Decision::Allow
                } else {
                    Decision::Deny(format!(
                        "Permission to use {name}{what} has been denied because Wizard is in dontAsk mode and no allow rule matches."
                    ))
                }
            }
            PermissionMode::AcceptEdits => {
                if read_only
                    || !prompt::asks_in_claude(tool)
                    || self.edits_inside(tool, access, args)
                    || self.runs_file_commands(tool, args)
                    || self.allowed(tool, args)
                {
                    Decision::Allow
                } else if workflow {
                    Decision::Ask(REVIEW_WORKFLOW.to_string())
                } else {
                    Decision::Ask(format!("{name}{what} needs approval in acceptEdits mode."))
                }
            }
        }
    }

    /// An edit whose every path is inside the working directory, which
    /// `acceptEdits` runs. A path-less edit (a tool that does not say what it
    /// touches) counts: the mode has always let those through.
    fn edits_inside(&self, tool: &str, access: ToolAccess, args: &Value) -> bool {
        if access != ToolAccess::Edit && toolmap::class(tool) != ToolClass::Edit {
            return false;
        }
        toolmap::paths(tool, args)
            .iter()
            .all(|path| shell::within(&self.cwd, &self.extra_dirs, path))
    }

    /// A shell command made only of read-only pieces and file commands
    /// (`touch`, `mkdir`, `mv`, `cp`, `rm`, `rmdir`, `sed`) on paths inside the
    /// working directory, which `acceptEdits` runs. A `cd` anywhere in it
    /// makes the paths ambiguous, so it asks.
    fn runs_file_commands(&self, tool: &str, args: &Value) -> bool {
        if toolmap::class(tool) != ToolClass::Shell {
            return false;
        }
        let Some(command) = args.get("command").and_then(Value::as_str) else {
            return false;
        };
        let parts = shell::split(command);
        if parts.unparseable
            || parts.commands.is_empty()
            || shell::changes_directory(&parts.commands)
        {
            return false;
        }
        parts.commands.iter().all(|sub| {
            shell::is_read_only(sub) || shell::is_file_command_in(sub, &self.cwd, &self.extra_dirs)
        })
    }

    /// A deny rule applies to the call, directly or through `Read`: a `Read`
    /// deny on a path also stops edits to it.
    fn denies(&self, rule: &Rule, tool: &str, args: &Value) -> bool {
        if rule.matches_call(tool, args, &self.cwd, true) || self.redirects_into(rule, tool, args) {
            return true;
        }
        rule.tool == "Read"
            && toolmap::class(tool) == ToolClass::Edit
            && rule.spec.is_some()
            && toolmap::paths(tool, args).iter().any(|path| {
                Rule {
                    tool: "Edit".to_string(),
                    ..rule.clone()
                }
                .matches_call(
                    "write_file",
                    &serde_json::json!({ "path": path }),
                    &self.cwd,
                    true,
                )
            })
    }

    /// A path rule for editing (or reading) names a file this shell command
    /// redirects into. Not under `bypassPermissions`, which reads commands
    /// only as commands.
    fn redirects_into(&self, rule: &Rule, tool: &str, args: &Value) -> bool {
        if self.mode == PermissionMode::BypassPermissions
            || toolmap::class(tool) != ToolClass::Shell
            || rule.spec.is_none()
            || !matches!(rule.tool.as_str(), "Edit" | "Write" | "Read")
        {
            return false;
        }
        let Some(command) = args.get("command").and_then(Value::as_str) else {
            return false;
        };
        let rule = Rule {
            tool: match rule.tool.as_str() {
                "Read" => "Edit".to_string(),
                other => other.to_string(),
            },
            ..rule.clone()
        };
        shell::split(command)
            .writes
            .iter()
            .filter_map(|(_, target)| target.as_deref())
            .any(|path| {
                let args = serde_json::json!({ "path": path });
                rule.matches_call("write_file", &args, &self.cwd, true)
            })
    }

    /// A redirection into `target` may run unasked: an edit of that file
    /// would. `.git` takes an `Edit` rule of its own, since what is written
    /// there can run later.
    fn may_redirect_to(&self, target: Option<&str>, after_cd: bool) -> bool {
        let Some(path) = target else {
            return false;
        };
        if after_cd && !std::path::Path::new(path).is_absolute() {
            return false;
        }
        let args = serde_json::json!({ "path": path });
        if shell::in_git_dir(&self.cwd, path)
            && !self
                .allow
                .iter()
                .any(|rule| rule.matches_call("write_file", &args, &self.cwd, false))
        {
            return false;
        }
        self.check("write_file", ToolAccess::Edit, &args) == Decision::Allow
    }

    /// An `ask` rule names this call. A prompt the mode raised (Claude's
    /// `default` asking about a write) can be answered by a hook's `allow`;
    /// one an `ask` rule raised cannot.
    pub fn ask_rule_matches(&self, tool: &str, args: &Value) -> bool {
        self.cannot_tell(&self.ask, tool, args).is_some()
            || self.ask.iter().any(|rule| {
                rule.matches_call(tool, args, &self.cwd, true)
                    || self.redirects_into(rule, tool, args)
            })
    }

    /// The first of `rules` about some shell commands, when this is one that
    /// cannot be read well enough to say whether it is among them.
    fn cannot_tell<'a>(&self, rules: &'a [Rule], tool: &str, args: &Value) -> Option<&'a Rule> {
        if toolmap::class(tool) != ToolClass::Shell {
            return None;
        }
        let rule = rules
            .iter()
            .find(|rule| rule.names(tool) && !rule.is_whole_tool())?;
        let command = args.get("command").and_then(Value::as_str)?;
        shell::unreadable(command).then_some(rule)
    }

    /// An allow rule covers this one shell subcommand.
    fn covers_command(&self, sub: &str) -> bool {
        self.allow.iter().any(|rule| {
            rule.names("execute") && (rule.is_whole_tool() || rule.matches_command(sub, false))
        })
    }

    /// Add an allow rule to the ones in force, without writing it anywhere.
    pub fn allow_rule(&mut self, raw: &str, source: &str) {
        match Rule::parse(raw, &self.cwd) {
            Ok(rule) => self.allow.push(rule.from_source(source)),
            Err(why) => tracing::warn!("{source}: {why}"),
        }
    }

    /// The allow rules that cover this one shell subcommand.
    fn covering<'a>(&'a self, tool: &'a str, sub: &'a str) -> impl Iterator<Item = &'a Rule> {
        self.allow
            .iter()
            .filter(move |rule| rule.names(tool) && rule.matches_command(sub, false))
    }

    /// Some allow rule covers the whole call. For a compound shell command
    /// every subcommand needs its own cover, and a command that could not be
    /// split is never covered by a scoped rule.
    fn allowed(&self, tool: &str, args: &Value) -> bool {
        if self
            .allow
            .iter()
            .any(|rule| rule.names(tool) && rule.is_whole_tool())
        {
            return true;
        }
        if toolmap::class(tool) != ToolClass::Shell {
            return self
                .allow
                .iter()
                .any(|rule| rule.matches_call(tool, args, &self.cwd, false));
        }
        let Some(command) = args.get("command").and_then(Value::as_str) else {
            return false;
        };
        let parts = shell::split(command);
        if parts.unparseable || parts.commands.is_empty() {
            return false;
        }
        parts
            .commands
            .iter()
            .all(|sub| shell::is_read_only(sub) || self.covering(tool, sub).next().is_some())
            && parts.writes.iter().all(|(sub, target)| {
                let named = self
                    .covering(tool, sub)
                    .any(|rule| rule.spec.as_deref().is_some_and(|spec| spec.contains('>')));
                named
                    || self.may_redirect_to(
                        target.as_deref(),
                        shell::changes_directory(&parts.commands),
                    )
            })
    }

    /// Rules grouped for `/permissions`.
    pub fn summary(&self) -> String {
        let mut out = format!("mode: {}\n", self.mode);
        if self.asks_first() {
            out.push_str("asks before file edits, commands, the web and MCP tools\n");
        }
        if self.mode == PermissionMode::Auto {
            out.push_str("a model call judges file edits, commands, the web and MCP tools\n");
        }
        for (label, rules) in [
            ("deny", &self.deny),
            ("ask", &self.ask),
            ("allow", &self.allow),
        ] {
            if rules.is_empty() {
                continue;
            }
            out.push_str(&format!("{label}:\n"));
            for rule in rules {
                out.push_str(&format!("  {}  ({})\n", rule.raw, rule.source));
            }
        }
        if self.is_inert() {
            out.push_str("no rules set; every tool call runs\n");
        }
        out
    }
}

/// Every piece of the command line is read-only (`ls`, `grep`, `git log`),
/// with nothing that could not be split. Plan mode lets these through.
pub fn is_read_only_command(command: &str) -> bool {
    let parts = shell::split(command);
    !parts.unparseable
        && !parts.commands.is_empty()
        && parts.commands.iter().all(|sub| shell::is_read_only(sub))
}

/// ` with command <cmd>` or ` on <path>`, for messages.
fn describe(tool: &str, args: &Value) -> String {
    if let Some(command) = args.get("command").and_then(Value::as_str) {
        return format!(" with command {command}");
    }
    match toolmap::paths(tool, args).first() {
        Some(path) => format!(" on {path}"),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod workflow_tests;

use crate::claude::settings_problems::{self, Problem};

/// What this run's settings files and `[permissions]` in `config.toml` say that
/// could not be read or understood.
pub fn problems(config: &crate::config::Config, root: &std::path::Path) -> Vec<Problem> {
    use crate::claude::settings;
    let settings = settings::load(root, settings::Trust::Refused);
    let mut problems = settings.problems.clone();
    // A rule lost from a file whose rules have no effect anyway costs nothing.
    // A file that does not parse at all never gets this far: its hooks would
    // have run.
    if !opted_in(config, &settings) {
        for problem in &mut problems {
            if settings
                .unasked
                .iter()
                .any(|(path, _)| *path == problem.path)
            {
                problem.loses_rules = false;
            }
        }
    }
    let own = &config.permissions;
    for (key, list) in [
        ("deny", &own.deny),
        ("ask", &own.ask),
        ("allow", &own.allow),
    ] {
        for why in list.iter().filter_map(|raw| Rule::parse(raw, root).err()) {
            problems.push(Problem {
                path: crate::config::Config::path().unwrap_or_else(|_| "config.toml".into()),
                scope: settings_problems::Scope::User,
                at: None,
                what: format!("permissions.{key}: {why}; the rule is not in force"),
                loses_rules: key != "allow",
            });
        }
    }
    problems
}

/// That Claude Code's settings files have `deny` or `ask` rules which are not
/// in force here, and how to turn them on. `None` when there is nothing of the
/// kind.
pub fn dormant_rules(config: &crate::config::Config, root: &std::path::Path) -> Option<String> {
    dormant(config, root).map(|(_, message)| message)
}

/// [`dormant_rules`] for the start of a run: said once for each file, and
/// remembered in the state directory. Headless runs and sessions keep their
/// own count, since a script's stderr is often read by nobody.
pub fn dormant_rules_once(
    config: &crate::config::Config,
    root: &std::path::Path,
    surface: &str,
) -> Option<String> {
    let (files, message) = dormant(config, root)?;
    let record = crate::config::Config::wizard_dir()
        .ok()?
        .join("told-dormant-rules");
    let mut told = std::fs::read_to_string(&record).unwrap_or_default();
    let new: Vec<String> = files
        .iter()
        .map(|file| format!("{surface} {}", file.display()))
        .filter(|line| !told.lines().any(|have| have == line))
        .collect();
    if new.is_empty() {
        return None;
    }
    for line in new {
        told.push_str(&line);
        told.push('\n');
    }
    // Not being able to remember it only means saying it again.
    if let Some(dir) = record.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&record, told);
    Some(message)
}

fn dormant(
    config: &crate::config::Config,
    root: &std::path::Path,
) -> Option<(Vec<PathBuf>, String)> {
    use crate::claude::settings;
    let settings = settings::load(root, settings::Trust::Refused);
    if opted_in(config, &settings) {
        return None;
    }
    let files: Vec<PathBuf> = settings
        .unasked
        .iter()
        .filter(|(_, narrows)| *narrows)
        .map(|(path, _)| path.clone())
        .collect();
    if files.is_empty() {
        return None;
    }
    let names: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
    let own = crate::config::Config::wizard_dir()
        .map(|dir| dir.join("settings.json").display().to_string())
        .unwrap_or_else(|_| "~/.wizard/settings.json".to_string());
    let message = format!(
        "the deny and ask rules in {} are not in force. To turn them on, add \"permissions\": {{}} \
         to {own} (see docs/permissions.md)",
        names.join(" and ")
    );
    Some((files, message))
}

/// Before a run with nobody watching: refuse when the user's or an
/// administrator's rules cannot be read, and hand back what else to say.
pub fn check_unattended(
    config: &crate::config::Config,
    root: &std::path::Path,
) -> anyhow::Result<Vec<String>> {
    let (fatal, other): (Vec<_>, Vec<_>) = problems(config, root)
        .into_iter()
        .partition(Problem::stops_a_headless_run);
    if !fatal.is_empty() {
        let list: Vec<String> = fatal.iter().map(|p| format!("  {p}")).collect();
        anyhow::bail!(
            "not running, because these permission settings cannot be read:\n{}\nFix them and \
             run again; `wizard doctor` checks them.",
            list.join("\n")
        );
    }
    let mut said: Vec<String> = other.iter().map(Problem::to_string).collect();
    said.extend(dormant_rules_once(config, root, "headless"));
    Ok(said)
}

/// The policy for a session: every settings layer, `[permissions]` in
/// `config.toml`, and this run's flags. Deny wins whichever list it came
/// from, so merging is concatenation.
pub fn build(
    config: &crate::config::Config,
    settings: &crate::claude::settings::ClaudeSettings,
    cwd: &std::path::Path,
) -> Policy {
    let mut policy = Policy::new(cwd.to_path_buf());
    // Permissions are an option. Nothing asked for them, so every call runs, as
    // it always did: a Claude Code `permissions` block on its own does not count.
    if !opted_in(config, settings) {
        return policy;
    }
    policy.allow = settings.allow.clone();
    policy.ask = settings.ask.clone();
    policy.deny = settings.deny.clone();
    policy.extra_dirs = scope_dirs(config, settings, cwd);
    for rule in sandbox_rules(&settings.policy) {
        match Rule::parse(&rule, cwd) {
            Ok(rule) => policy.deny.push(rule.from_source("sandbox")),
            Err(why) => tracing::warn!("sandbox: {why}"),
        }
    }
    let mut add = |list: &[String], into: fn(&mut Policy) -> &mut Vec<Rule>, source: &str| {
        for raw in list {
            match Rule::parse(raw, cwd) {
                Ok(rule) => into(&mut policy).push(rule.from_source(source)),
                Err(why) => tracing::warn!("{source}: {why}"),
            }
        }
    };
    add(&config.permissions.allow, |p| &mut p.allow, "config.toml");
    add(&config.permissions.ask, |p| &mut p.ask, "config.toml");
    add(&config.permissions.deny, |p| &mut p.deny, "config.toml");
    if !settings.policy.managed_permissions_only {
        add(
            &config.run_permissions.allow,
            |p| &mut p.allow,
            "--allowedTools",
        );
    }
    add(
        &config.run_permissions.deny,
        |p| &mut p.deny,
        "--disallowedTools",
    );
    let named = config
        .run_permissions
        .mode
        .or(config.permissions.mode)
        .or(settings.default_mode);
    let named = match named {
        Some(PermissionMode::BypassPermissions) if settings.policy.disable_bypass => {
            eprintln!(
                "wizard: bypassPermissions is turned off by disableBypassPermissionsMode; using default"
            );
            Some(PermissionMode::Default)
        }
        other => other,
    };
    let mode = named.unwrap_or_default();
    // Naming a mode is what turns Claude's prompts on. In `auto` they are what
    // a judge that cannot answer falls back to.
    policy.claude_defaults = matches!(
        named,
        Some(PermissionMode::Default | PermissionMode::Plan | PermissionMode::Auto)
    );
    // Plan mode is the session's own loop (`config.plan_first`, `exit_plan`);
    // a rule-level plan mode would keep refusing writes after the plan is
    // approved.
    policy.mode = if mode == PermissionMode::Plan {
        PermissionMode::Default
    } else {
        mode
    };
    policy
}

/// Whether this run asked for permissions: a flag, `[permissions]` in
/// `config.toml`, or a permissions block in one of Wizard's own settings files.
pub fn opted_in(
    config: &crate::config::Config,
    settings: &crate::claude::settings::ClaudeSettings,
) -> bool {
    let run = &config.run_permissions;
    let own = &config.permissions;
    run.mode.is_some()
        || !run.allow.is_empty()
        || !run.deny.is_empty()
        || own.mode.is_some()
        || !own.allow.is_empty()
        || !own.ask.is_empty()
        || !own.deny.is_empty()
        || settings.permissions_opt_in
        || !sandbox_rules(&settings.policy).is_empty()
}

/// `sandbox.filesystem.denyRead`, `denyWrite` and `network.deniedDomains` of
/// an enabled sandbox, as deny rules. Wizard has no process sandbox, so a
/// shell command is not covered; the file tools and `web_fetch` are.
fn sandbox_rules(keys: &crate::claude::policy::PolicyKeys) -> Vec<String> {
    // Rule paths anchor `//` at the filesystem root and `/` at the project.
    let path = |raw: &String| {
        if raw.starts_with('/') {
            format!("/{raw}")
        } else {
            raw.clone()
        }
    };
    let mut rules: Vec<String> = keys
        .sandbox_deny_read
        .iter()
        .map(|raw| format!("Read({})", path(raw)))
        .collect();
    rules.extend(
        keys.sandbox_deny_write
            .iter()
            .map(|raw| format!("Edit({})", path(raw))),
    );
    rules.extend(
        keys.sandbox_denied_domains
            .iter()
            .map(|domain| format!("WebFetch(domain:{domain})")),
    );
    rules
}

/// The directories beyond the project that count as inside it: `--add-dir`
/// and `additionalDirectories`.
fn scope_dirs(
    config: &crate::config::Config,
    settings: &crate::claude::settings::ClaudeSettings,
    cwd: &std::path::Path,
) -> Vec<PathBuf> {
    let home = crate::platform::paths::home_dir().unwrap_or_default();
    let from_settings = settings
        .policy
        .extra_dirs
        .iter()
        .map(|raw| match raw.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => cwd.join(raw),
        });
    from_settings
        .chain(config.run_add_dirs.iter().cloned())
        .map(|dir| dir.resolved().unwrap_or(dir))
        .collect()
}
