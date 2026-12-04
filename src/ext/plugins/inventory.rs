//! `wizard builtins`: a read-only report of the plugins the running kernel
//! holds. Every number comes from the kernel, not from a `#[cfg]` at the print
//! site, so a plugin that panicked in `apply` (see [`super::load_rust`]) is
//! missing from the listing.
//!
//! There is no `install` verb: `~/.wizard/plugins/` already loads a
//! `plugin.lua` or `plugin.js` dropped into it, bounded, as
//! [`PluginSource::Registry`](crate::ext::kernel::PluginSource::Registry), and
//! there is no plugin index to install from. `show` prints the capabilities a
//! plugin declared in the same words [`crate::ext::registry::grant_prompt`] uses.

use anyhow::Result;
use serde_json::{Value, json};

use crate::ext::kernel::PluginReport;
use crate::ext::kernel::manifest::PluginSource;

/// `wizard builtins` subcommands.
///
/// Four verbs over one question, "what is in this binary", split by who is
/// asking. `list` and `show` are for somebody holding a build they did not
/// make; `missing` and `profiles` are for somebody about to make one.
///
/// `--json` is per-verb rather than a top-level flag because clap puts a
/// top-level flag *before* the subcommand (`wizard builtins --json list`), which
/// is the wrong way round for something people will type from memory.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum PluginCmd {
    /// One row per plugin the kernel loaded: backend, source, and what it
    /// registered. The default when no verb is given.
    List {
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
    },

    /// One plugin in full: version, backend, the capabilities it declared and
    /// what each one grants, and every tool, command, provider and entrypoint
    /// it registered. Exits 1 if this build does not have it.
    Show {
        /// The plugin's name, as `wizard builtins list` prints it.
        name: String,
        /// Emit JSON instead of a report.
        #[arg(long)]
        json: bool,
    },
}

/// Run `wizard builtins <verb>`. Always exits 0 except when a name was not found.
///
/// `boot` has already run — every arm of [`crate::run`] is below it — so the
/// kernel holds the Rust plugins, the bundled scripted ones, and anything the
/// user dropped in `~/.wizard/plugins`. That ordering is what makes this
/// listing the truth about the process rather than about the build.
pub async fn run(cmd: PluginCmd) -> Result<i32> {
    match cmd {
        PluginCmd::List { json } => {
            print_or_json(json, list_json, list_text);
            Ok(0)
        }
        PluginCmd::Show { name, json } => show(&name, json),
    }
}

/// One of two renderers, chosen by `--json`.
///
/// A closure pair rather than a `if json { ... } else { ... }` at four call
/// sites, because the failure that shape invites is a verb that grew a `--json`
/// flag and prints the table anyway.
fn print_or_json(json: bool, as_json: fn() -> Value, as_text: fn()) {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&as_json()).unwrap_or_default()
        );
    } else {
        as_text();
    }
}

// -- list ------------------------------------------------------------------

/// Every plugin the kernel is holding, one row each.
fn list_text() {
    let reports = super::kernel().reports();
    println!("{}", header(reports.len()));
    println!();

    if reports.is_empty() {
        println!("No plugins loaded.");
        return;
    }

    let width = reports
        .iter()
        .map(|report| report.id.as_str().len())
        .max()
        .unwrap_or(6)
        .max(6);
    println!(
        "{:<width$}  {:<7}  {:<11}  REGISTERS",
        "PLUGIN", "BACKEND", "SOURCE"
    );
    for report in &reports {
        println!(
            "{:<width$}  {:<7}  {:<11}  {}",
            report.id.as_str(),
            report.language,
            source_word(report.source),
            registers_summary(report),
        );
    }

    println!();
    println!("{}", tail());
}

/// `wizard 2026.12.4  ·  18 plugins`.
fn header(plugins: usize) -> String {
    format!("wizard {}  ·  {plugins} plugins", env!("CARGO_PKG_VERSION"))
}

/// What to read next, and where the user's own plugins would be.
fn tail() -> String {
    format!(
        "Third-party plugins load from {}.\n\
         `wizard plugin builtins show <name>` for one plugin's capabilities and registrations.",
        super::kernel().plugin_root().display()
    )
}

/// The command-line surfaces a compiled-in plugin's code answers, as typed
/// after `wizard`.
fn surfaces(plugin: &str) -> &'static [&'static str] {
    match plugin {
        "acp" => &["acp"],
        "fleet" => &["fleet"],
        "gateway" => &["--gateway", "gateway"],
        "mcp" => &["mcp-serve"],
        _ => &[],
    }
}

/// What `wizard --help` says about a surface.
fn surface_about(surface: &str) -> Option<String> {
    use clap::CommandFactory;
    let command = crate::cli::Cli::command();
    match surface.strip_prefix("--") {
        Some(flag) => command
            .get_arguments()
            .find(|arg| arg.get_long() == Some(flag))
            .and_then(|arg| arg.get_help())
            .map(|help| help.to_string()),
        None => command
            .find_subcommand(surface)
            .and_then(|sub| sub.get_about())
            .map(|about| about.to_string()),
    }
}

/// `1 provider`, `3 tools`, `2 entrypoints, 1 service`, or `nothing`.
///
/// Counts rather than names, because the names are what `show` is for and a
/// column that grows with the widest plugin turns the table into a wrap. The
/// `nothing` arm is real and worth printing rather than blanking: a plugin
/// can register nothing at all, and a blank cell reads as a bug where
/// the word does not.
fn registers_summary(report: &PluginReport) -> String {
    let mut parts = Vec::new();
    let mut add = |n: usize, one: &str, many: &str| {
        if n == 1 {
            parts.push(format!("1 {one}"));
        } else if n > 1 {
            parts.push(format!("{n} {many}"));
        }
    };
    add(report.providers.len(), "provider", "providers");
    add(report.tools.len(), "tool", "tools");
    add(report.commands.len(), "command", "commands");
    add(
        surfaces(report.id.as_str()).len(),
        "entrypoint",
        "entrypoints",
    );
    add(report.services.len(), "service", "services");
    add(report.handlers, "subscription", "subscriptions");
    if parts.is_empty() {
        "nothing".to_string()
    } else {
        parts.join(", ")
    }
}

/// `first-party` or `installed`, plus what the word costs.
///
/// The two are not decoration: [`PluginSource`] is the whole of the bound
/// decision, so a `first-party` plugin runs with the JIT on and no instruction
/// hook and an `installed` one is interpreted under a deadline. Somebody
/// wondering why their plugin is slow is owed that in the listing.
fn source_word(source: PluginSource) -> &'static str {
    match source {
        PluginSource::FirstParty => "first-party",
        PluginSource::Registry => "installed",
    }
}

fn list_json() -> Value {
    let reports = super::kernel().reports();
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "plugins": reports.iter().map(report_json).collect::<Vec<_>>(),
        "plugin_root": super::kernel().plugin_root().display().to_string(),
    })
}

fn report_json(report: &PluginReport) -> Value {
    json!({
        "name": report.id.as_str(),
        "version": report.manifest.version,
        "description": report.manifest.description,
        "backend": report.language,
        "source": source_word(report.source),
        "capabilities": report
            .manifest
            .capabilities
            .iter()
            .map(|cap| cap.name())
            .collect::<Vec<_>>(),
        "tools": report.tools,
        "commands": report.commands,
        "providers": report.providers,
        "entrypoints": surfaces(report.id.as_str())
            .iter()
            .map(|name| json!({ "name": name, "about": surface_about(name) }))
            .collect::<Vec<_>>(),
        "services": report.services,
        "subscriptions": report.handlers,
        "children": report.children,
        "parent": report.parent.as_ref().map(|id| id.to_string()),
    })
}

// -- show ------------------------------------------------------------------

/// One plugin in full, or exit 1 for a name the kernel does not hold.
fn show(name: &str, as_json: bool) -> Result<i32> {
    if let Some(report) = super::kernel().describe(&crate::ext::kernel::PluginId::new(name)) {
        if as_json {
            println!("{}", serde_json::to_string_pretty(&report_json(&report))?);
        } else {
            show_text(&report);
        }
        return Ok(0);
    }

    eprintln!(
        "no plugin called `{name}`. `wizard plugin builtins list` shows what this build has."
    );
    Ok(1)
}

/// Word-wrap `text` to `width` columns, every line indented by `indent`.
///
/// Splits on spaces only; a single word longer than the budget is left long,
/// which is what a URL or a path should do.
fn wrapped(text: &str, indent: usize, width: usize) -> String {
    let pad = " ".repeat(indent);
    let budget = width.saturating_sub(indent).max(20);
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("at least one line");
        if line.is_empty() {
            line.push_str(word);
        } else if line.chars().count() + 1 + word.chars().count() <= budget {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(word.to_string());
        }
    }
    lines
        .into_iter()
        .map(|line| format!("{pad}{line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn show_text(report: &PluginReport) {
    println!("{} {}", report.id.as_str(), report.manifest.version);
    let description = report.manifest.description.trim();
    if !description.is_empty() {
        println!("{}", wrapped(description, 2, 78));
    }
    println!();
    println!("  backend  {}", report.language);
    println!(
        "  source   {} ({})",
        source_word(report.source),
        match report.source {
            PluginSource::FirstParty => "unbounded: no deadline hook, JIT on",
            PluginSource::Registry => "bounded: interpreted, under a per-call deadline",
        }
    );
    if let Some(parent) = &report.parent {
        println!("  loaded by  {parent}");
    }

    println!();
    println!("capabilities");
    if report.manifest.capabilities.is_empty() {
        println!(
            "  none declared — sandboxed: no os, no io, no package, and the host file\n\
             \x20 helpers confined to the project directory"
        );
    } else {
        for cap in &report.manifest.capabilities {
            println!("  {:<11}{}", cap.name(), cap.describe());
        }
    }

    println!();
    println!("registers");
    let mut any = false;
    for provider in &report.providers {
        println!("  provider    kind = \"{provider}\"");
        any = true;
    }
    for tool in &report.tools {
        println!("  tool        {tool}");
        any = true;
    }
    for command in &report.commands {
        println!("  command     /{command}");
        any = true;
    }
    for surface in surfaces(report.id.as_str()) {
        println!("  entrypoint  wizard {surface}");
        if let Some(about) = surface_about(surface) {
            println!("{}", wrapped(&about, 14, 78));
        }
        any = true;
    }
    for service in &report.services {
        println!("  service     {service}");
        any = true;
    }
    if report.handlers > 0 {
        println!("  events      {} subscription(s)", report.handlers);
        any = true;
    }
    for child in &report.children {
        println!("  plugin      {child}");
        any = true;
    }
    if !any {
        println!("  nothing through Ctx — what it contributes is a type another plugin builds on");
    }

    if !report.manifest.optional_deps.is_empty() {
        println!();
        println!("optional deps");
        for dep in &report.manifest.optional_deps {
            println!("  {dep}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every loaded plugin renders, and the row says what the kernel says.
    ///
    /// Rendered rather than merely counted, because the bug this catches is a
    /// column format that panics on an empty vector.
    #[tokio::test]
    async fn every_loaded_plugin_has_a_row_and_a_summary() {
        super::super::bundled::ensure().await;
        for report in super::super::kernel().reports() {
            let summary = registers_summary(&report);
            assert!(!summary.is_empty(), "{}", report.id);
            assert_eq!(
                summary == "nothing",
                report.registration_count() == 0 && surfaces(report.id.as_str()).is_empty(),
                "{} says '{summary}' with {} registrations",
                report.id,
                report.registration_count()
            );
        }
    }

    /// Wrapping keeps every line inside the budget, indents all of them, and
    /// never drops or splits a word.
    ///
    #[test]
    fn wrapping_respects_the_budget_and_keeps_every_word() {
        let text = "Other machines running Wizard, and what this one \
                    has decided about each of them";
        let out = wrapped(text, 4, 40);
        for line in out.lines() {
            assert!(line.starts_with("    "), "{line:?}");
            assert!(line.chars().count() <= 40, "{line:?}");
        }
        assert_eq!(
            out.split_whitespace().collect::<Vec<_>>(),
            text.split_whitespace().collect::<Vec<_>>()
        );
        // A word with no break in it is left long rather than cut in half: a
        // URL or a path that has been hyphenated is worse than one that wraps.
        let long = "https://example.invalid/a/very/long/path/that/does/not/fit";
        assert_eq!(wrapped(long, 2, 20), format!("  {long}"));
    }

    #[test]
    fn showing_an_unknown_name_exits_1() {
        assert_eq!(show("definitely-not-a-plugin", false).expect("ran"), 1);
    }

    /// The JSON is JSON, on whatever this build is.
    ///
    /// `--json` exists so a provisioning script can ask what it installed, and
    /// a script cannot recover from a surface that emits a table when it is
    /// surprised.
    #[tokio::test]
    async fn the_json_shapes_are_well_formed_on_any_build() {
        super::super::bundled::ensure().await;
        let value = list_json();
        assert!(value.is_object());
        assert!(serde_json::to_string(&value).is_ok());
        assert!(list_json()["plugins"].is_array());
        assert_eq!(
            list_json()["plugins"].as_array().map(Vec::len),
            Some(super::super::kernel().reports().len())
        );
    }
}
