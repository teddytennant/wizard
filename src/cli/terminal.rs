//! What the terminal UI does with each flag. A new flag needs a row here.

use std::ffi::OsString;

use clap::CommandFactory;
use clap::parser::ValueSource;

use super::Cli;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Handling {
    /// The terminal UI runs on it.
    Works,
    /// Its run never opens the terminal UI: headless, a job of its own, or
    /// refused without `-p`.
    Elsewhere,
    /// Only a headless run has a use for it; the terminal UI names it.
    Ignored,
}

use Handling::{Elsewhere, Ignored, Works};

/// By clap id, in the order `wizard help all` lists them.
const FLAGS: &[(&str, Handling)] = &[
    ("legacy_mode", Works),
    ("prompt", Works),
    ("evolve", Elsewhere),
    ("deep", Elsewhere),
    ("publish", Elsewhere),
    ("plan", Works),
    ("omakase", Works),
    ("max_hours", Ignored),
    ("loop_limit", Ignored),
    ("gate", Ignored),
    ("completion_review", Works),
    ("no_completion_review", Works),
    ("continuous", Elsewhere),
    ("bg", Ignored),
    ("output_format", Ignored),
    ("harness", Elsewhere),
    ("cwd", Works),
    ("resume", Works),
    ("onboard", Works),
    ("gateway", Elsewhere),
    ("login", Elsewhere),
    ("provider", Works),
    ("yes", Works),
    ("harness_dir", Works),
    ("token_profile", Works),
    ("permission_mode", Works),
    ("allowed_tools", Works),
    ("disallowed_tools", Works),
    ("timing", Works),
    ("task", Works),
    ("print", Elsewhere),
    ("continue_session", Works),
    ("resume_id", Works),
    ("input_format", Ignored),
    ("system_prompt", Works),
    ("system_prompt_file", Works),
    ("append_system_prompt", Works),
    ("append_system_prompt_file", Works),
    ("add_dir", Works),
    ("model", Works),
    ("effort", Works),
    ("max_turns", Works),
    ("autocompact", Works),
    ("mcp_config", Works),
    ("strict_mcp_config", Works),
    ("agents", Works),
    ("plugin_dir", Works),
    ("json_schema", Ignored),
    ("worktree", Works),
    ("bare", Works),
    ("safe_mode", Works),
    ("disable_slash_commands", Works),
    ("verbose", Works),
    ("debug", Works),
    ("dangerously_skip_permissions", Works),
    ("include_partial_messages", Ignored),
    ("include_hook_events", Ignored),
    ("tools", Works),
    ("permission_prompt_tool", Works),
    ("setting_sources", Works),
    ("betas", Works),
    ("allow_dangerously_skip_permissions", Works),
    ("replay_user_messages", Ignored),
    ("advisor", Works),
    ("session_id", Works),
    ("name", Works),
    ("fork_session", Works),
    ("no_session_persistence", Ignored),
    ("fallback_model", Ignored),
    ("max_budget_usd", Ignored),
    ("settings", Works),
    ("agent", Works),
];

/// One line naming the flags on `argv` that the terminal UI will not act on.
pub fn ignored_notice(argv: impl IntoIterator<Item = OsString>) -> Option<String> {
    let command = Cli::command();
    let argv = super::rewrite(argv.into_iter().collect()).0;
    let matches = command.clone().try_get_matches_from(argv).ok()?;
    let named: Vec<String> = FLAGS
        .iter()
        .filter(|(id, handling)| {
            *handling == Ignored && matches.value_source(id) == Some(ValueSource::CommandLine)
        })
        .filter_map(|(id, _)| {
            let arg = command.get_arguments().find(|arg| arg.get_id() == id)?;
            Some(format!("--{}", arg.get_long()?))
        })
        .collect();
    let (verb, them) = match named.len() {
        0 => return None,
        1 => ("works", "it"),
        _ => ("work", "them"),
    };
    Some(format!(
        "{} only {verb} with -p; the terminal UI ignores {them}",
        named.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_flag_has_a_decision() {
        let defined: Vec<String> = Cli::command()
            .get_arguments()
            .map(|arg| arg.get_id().to_string())
            .filter(|id| id != "help" && id != "version")
            .collect();
        let listed: Vec<String> = FLAGS.iter().map(|(id, _)| id.to_string()).collect();
        for id in &defined {
            assert!(
                listed.contains(id),
                "say in FLAGS what the terminal UI does with {id}"
            );
        }
        for id in &listed {
            assert!(defined.contains(id), "no flag has the id {id}");
        }
        assert_eq!(defined.len(), listed.len(), "a flag is listed twice");
    }

    #[test]
    fn the_flags_it_ignores_are_named_in_one_line() {
        let notice = |args: &[&str]| ignored_notice(args.iter().map(OsString::from));
        assert_eq!(notice(&["wizard", "--model", "m"]), None);
        assert_eq!(
            notice(&["wizard", "--gate", "true", "--model", "m"]).as_deref(),
            Some("--gate only works with -p; the terminal UI ignores it")
        );
        assert_eq!(
            notice(&["wizard", "--max-budget-usd", "1", "--loop", "3"]).as_deref(),
            Some("--loop, --max-budget-usd only work with -p; the terminal UI ignores them")
        );
    }
}
