//! The slash commands every look offers, and who runs each one.
//!
//! A look's `/` menu is the same everywhere: what `wizard acp` advertises (its built-in
//! commands, the user's own commands and the skills), the few in [`SHARED`] that every look
//! answers itself because wizard cannot run them over ACP, because they open a picker or because
//! they only touch the look, and a
//! short list of a look's own visual extras (`/theme`). Anything else typed as `/name` goes to
//! wizard as typed, which runs it or says it does not know it.

use crate::{DuringTurn, SlashCommand};

/// Answered by the look, the same way in every look: name, argument hint, description. The
/// descriptions are wizard's own.
pub const SHARED: &[(&str, &str, &str)] = &[
    ("clear", "", "clear the conversation"),
    ("exit", "", "exit wizard"),
    (
        "export",
        "[file]",
        "write the conversation to a markdown file",
    ),
    ("help", "", "show available commands and keys"),
    ("model", "[tag]", "pick or switch the model"),
    ("quit", "", "exit wizard"),
    ("resume", "[id]", "reopen and continue a past session"),
    ("settings", "", "open this look's settings"),
];

/// A typed line as a look's history keeps it. A `/provider ... add <name> <key>` line is cut
/// after the name: what follows is a key, and history is a file.
pub fn for_history(text: &str) -> &str {
    let line = text.trim_start();
    if !line.starts_with("/provider ") && !line.starts_with("/providers ") {
        return text;
    }
    let Some(add) = text.find(" add ") else {
        return text;
    };
    let rest = &text[add + " add ".len()..];
    let name = rest.trim_start();
    let name_end = name.find(char::is_whitespace).unwrap_or(name.len());
    &text[..text.len() - name.len() + name_end]
}

/// What `/settings` says in a look that has no settings view.
pub fn no_settings() -> String {
    format!(
        "This look has no settings view. Wizard's own settings are in {}.",
        crate::home::shown("config.toml")
    )
}

/// A command in [`SHARED`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shared {
    /// A new session in place of this one, with an empty transcript.
    Clear,
    /// Leave the look (`/exit` and `/quit`).
    Exit,
    /// The conversation to a markdown file; see [`crate::export`].
    Export,
    /// The commands in the menu and the look's keys.
    Help,
    /// No argument: the model picker. With one: switch to that model.
    Model,
    /// No argument: the session picker. With one: open that session.
    Resume,
    /// The look's settings view, or [`no_settings`].
    Settings,
}

/// Who runs a typed `/name`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command<'a> {
    Shared(Shared),
    /// One of the look's own extras, by name.
    Extra(&'a str),
    /// Sent to wizard as typed.
    Wizard,
}

/// `/name rest` into `("name", "rest")`, `None` when `text` is not a slash command.
pub fn split(text: &str) -> Option<(&str, &str)> {
    let rest = text.trim_start().strip_prefix('/')?;
    let (name, args) = rest
        .split_once(char::is_whitespace)
        .map_or((rest, ""), |(n, a)| (n, a.trim()));
    (!name.is_empty()).then_some((name, args))
}

/// Who runs `name`: [`SHARED`] first, then the look's `extras`, then wizard.
pub fn resolve<'a>(name: &'a str, extras: &[SlashCommand]) -> Command<'a> {
    let shared = match name {
        "clear" => Some(Shared::Clear),
        "exit" | "quit" => Some(Shared::Exit),
        "export" => Some(Shared::Export),
        "help" => Some(Shared::Help),
        "model" => Some(Shared::Model),
        "resume" => Some(Shared::Resume),
        "settings" => Some(Shared::Settings),
        _ => None,
    };
    match shared {
        Some(s) => Command::Shared(s),
        None if extras.iter().any(|e| e.name == name) => Command::Extra(name),
        None => Command::Wizard,
    }
}

/// What typing `text` while a turn runs does, as the commands wizard advertised say. A message,
/// a command wizard did not list (the user's own, a skill) and every command wizard keeps for
/// the queue are [`DuringTurn::Wait`]. The look's own words (`/help`, `/exit`) are the look's.
pub fn during_turn(advertised: &[SlashCommand], text: &str) -> DuringTurn {
    let Some(word) = text
        .trim_start()
        .strip_prefix('/')
        .and_then(|rest| rest.split_whitespace().next())
    else {
        return DuringTurn::Wait;
    };
    advertised
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(word))
        .map_or(DuringTurn::Wait, |c| c.during_turn)
}

/// Whether `text` starts with a command wizard has: anything else is a message for the model.
pub fn is_known(advertised: &[SlashCommand], text: &str) -> bool {
    split(text).is_some_and(|(name, _)| advertised.iter().any(|c| c.name == name))
}

/// Take the messages out of a look's `queue` for a steer, and leave the commands in it. Wizard
/// runs a line that starts with one of its commands as a command, which it does at the turn's
/// end or beside the turn and never as something for the model to read. `text` is how a queued
/// item reads.
pub fn take_messages<T>(
    advertised: &[SlashCommand],
    queue: &mut Vec<T>,
    text: impl Fn(&T) -> &str,
) -> Vec<T> {
    let (commands, messages) = std::mem::take(queue)
        .into_iter()
        .partition(|item| is_known(advertised, text(item)));
    *queue = commands;
    messages
}

/// Remove from `waiting` the steered messages that `read` says the agent has read: one of them,
/// or several in a row, which is how those a turn never got to come back. Says how many.
pub fn take_read(waiting: &mut Vec<String>, read: &str) -> usize {
    let found = (0..waiting.len()).find_map(|at| {
        (at + 1..=waiting.len())
            .find(|&end| waiting[at..end].join("\n\n") == read)
            .map(|end| at..end)
    });
    found.map_or(0, |run| waiting.drain(run).count())
}

/// A look's extras from `(name, hint, description)` rows.
pub fn extras(rows: &[(&str, &str, &str)]) -> Vec<SlashCommand> {
    rows.iter()
        .map(|(name, hint, description)| SlashCommand {
            name: (*name).into(),
            description: (*description).into(),
            input_hint: (*hint).into(),
            ..SlashCommand::default()
        })
        .collect()
}

/// The `/` menu: what wizard advertised in its order, then the shared commands it did not
/// list, then the look's extras. A name is listed once; the first wins.
pub fn menu(advertised: &[SlashCommand], extras: &[SlashCommand]) -> Vec<SlashCommand> {
    let mut out: Vec<SlashCommand> = Vec::new();
    let shared = self::extras(SHARED);
    for c in advertised.iter().chain(&shared).chain(extras) {
        if !out.iter().any(|o| o.name == c.name) {
            out.push(c.clone());
        }
    }
    out
}

/// `/help` as text, one command a line, for a look that has no help view of its own.
pub fn help_text(menu: &[SlashCommand]) -> String {
    let width = menu
        .iter()
        .map(|c| usage(c).chars().count())
        .max()
        .unwrap_or(0);
    menu.iter()
        .map(|c| format!("{:width$}  {}", usage(c), c.description))
        .collect::<Vec<_>>()
        .join("\n")
}

fn usage(c: &SlashCommand) -> String {
    match c.input_hint.is_empty() {
        true => format!("/{}", c.name),
        false => format!("/{} {}", c.name, c.input_hint),
    }
}

/// Commands that run when typed out and are in no `/` menu, mostly other names for ones that
/// are, with what they do.
const UNLISTED: &[(&str, &str)] = &[
    ("config", "where wizard's settings are"),
    ("continue", "open an earlier session"),
    ("checkpoint", "go back to before an earlier message"),
    ("dashboard", "how to see every running session"),
    ("exit", "leave"),
    ("keys", "what the keys do"),
    ("last", "the whole session, nothing cut"),
    ("login", "add a provider or sign in to one"),
    ("new", "start a new session"),
    ("providers", "switch provider"),
    ("q", "leave"),
    ("reset", "start a new session"),
    (
        "resume-claude",
        "how to continue a Claude Code conversation",
    ),
    ("sessions", "open an earlier session"),
    ("settings", "where wizard's settings are"),
    ("setup", "where wizard's settings are"),
    ("ui", "how the terminal looks"),
    ("undo", "go back to before an earlier message"),
];

/// What `word` does, when it is a command no menu lists. A menu shows it once it is typed in
/// full, so that the row on top is what Enter runs.
pub fn unlisted(word: &str) -> Option<&'static str> {
    let row = UNLISTED
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(word));
    row.map(|(_, does)| *does)
}

/// The looks `/ui` switches to, as wizard names them.
pub const LOOKS: [&str; 6] = ["wizard", "codex", "grok", "opencode", "pi", "claude"];

/// Whether Enter waits for an argument: `<name>` is required, `[name]` is not.
pub fn needs_argument(c: &SlashCommand) -> bool {
    c.input_hint.contains('<')
}

/// The word of a composer that holds only `/word`.
pub fn bare_word(text: &str) -> Option<&str> {
    let word = text.strip_prefix('/')?;
    (!word.is_empty() && !word.contains(char::is_whitespace)).then_some(word)
}

/// What Enter does with a `/word` while the menu is open under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuEnter {
    /// Run what was typed.
    Typed,
    /// Run the menu's selection.
    Chosen,
    /// Put the selection in the composer and run nothing: it is only a fuzzy match.
    Complete,
}

/// `typed` is the word after the slash, `chosen` the selected row's name, `moved` whether the
/// person moved to it, and `listed` whether `typed` is the name of a row.
pub fn menu_enter(typed: &str, chosen: &str, moved: bool, listed: bool) -> MenuEnter {
    let typed = typed.to_lowercase();
    let chosen = chosen.to_lowercase();
    if moved || typed == chosen {
        MenuEnter::Chosen
    } else if listed || unlisted(&typed).is_some() {
        MenuEnter::Typed
    } else if chosen.starts_with(&typed) {
        MenuEnter::Chosen
    } else {
        MenuEnter::Complete
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_typed_into_provider_add_stays_out_of_history() {
        assert_eq!(
            for_history("/provider add openai sk-secret gpt-x"),
            "/provider add openai"
        );
        assert_eq!(
            for_history("  /providers add http://127.0.0.1:8080/v1 key"),
            "  /providers add http://127.0.0.1:8080/v1"
        );
        // a doubled command word, as a look's completion can leave it
        assert_eq!(
            for_history("/provider /provider add openai sk-secret"),
            "/provider /provider add openai"
        );
        assert_eq!(
            for_history("/provider add  openai  sk-secret"),
            "/provider add  openai"
        );
        assert_eq!(for_history("/provider add"), "/provider add");
        assert_eq!(for_history("/provider use openai"), "/provider use openai");
        assert_eq!(for_history("add openai sk-secret"), "add openai sk-secret");
    }

    fn cmd(name: &str, description: &str) -> SlashCommand {
        SlashCommand {
            name: name.into(),
            description: description.into(),
            input_hint: String::new(),
            ..Default::default()
        }
    }

    #[test]
    fn split_reads_the_name_and_the_rest() {
        assert_eq!(split("/model  big "), Some(("model", "big")));
        assert_eq!(split("  /clear"), Some(("clear", "")));
        assert_eq!(split("hello"), None);
        assert_eq!(split("/"), None);
    }

    #[test]
    fn shared_then_extras_then_wizard() {
        let extras = extras(&[("theme", "[name]", "switch theme")]);
        assert_eq!(resolve("quit", &extras), Command::Shared(Shared::Exit));
        assert_eq!(resolve("model", &extras), Command::Shared(Shared::Model));
        assert_eq!(resolve("theme", &extras), Command::Extra("theme"));
        assert_eq!(resolve("compact", &extras), Command::Wizard);
        assert_eq!(resolve("nonsense", &extras), Command::Wizard);
    }

    #[test]
    fn menu_lists_each_name_once_with_wizards_wording_first() {
        let advertised = vec![cmd("model", "wizard's model"), cmd("compact", "compact")];
        let extras = extras(&[("theme", "", "switch theme"), ("compact", "", "a copy")]);
        let m = menu(&advertised, &extras);
        let names: Vec<&str> = m.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "model", "compact", "clear", "exit", "export", "help", "quit", "resume",
                "settings", "theme"
            ]
        );
        assert_eq!(m[0].description, "wizard's model");
        assert_eq!(m[1].description, "compact");
    }

    #[test]
    fn help_text_lines_up_the_descriptions() {
        let mut model = cmd("model", "pick or switch the model");
        model.input_hint = "[tag]".into();
        let text = help_text(&[model, cmd("clear", "clear the conversation")]);
        assert_eq!(
            text,
            "/model [tag]  pick or switch the model\n/clear        clear the conversation"
        );
    }

    #[test]
    fn a_typed_line_waits_unless_wizard_said_it_runs_beside_a_turn() {
        let mut usage = cmd("usage", "");
        usage.during_turn = DuringTurn::Now;
        let mut effort = cmd("effort", "");
        effort.during_turn = DuringTurn::AtEnd;
        let advertised = [usage, effort, cmd("compact", "")];
        let of = |text: &str| during_turn(&advertised, text);
        assert_eq!(of("/usage"), DuringTurn::Now);
        assert_eq!(of("  /Effort high"), DuringTurn::AtEnd);
        assert_eq!(of("/compact"), DuringTurn::Wait);
        assert_eq!(of("/deploy now"), DuringTurn::Wait);
        assert_eq!(of("usage"), DuringTurn::Wait);
    }

    #[test]
    fn a_steer_takes_the_messages_and_leaves_the_commands() {
        let advertised = [cmd("compact", "")];
        let mut queue = vec![
            "/compact".to_string(),
            "also this".into(),
            "/etc/hosts is wrong".into(),
        ];
        let taken = take_messages(&advertised, &mut queue, |q| q);
        assert_eq!(taken, ["also this", "/etc/hosts is wrong"]);
        assert_eq!(queue, ["/compact"]);
    }

    #[test]
    fn a_command_typed_in_full_is_not_traded_for_a_fuzzy_match() {
        use MenuEnter::*;
        assert_eq!(menu_enter("login", "reload-plugins", false, false), Typed);
        assert_eq!(menu_enter("last", "release-notes", false, false), Typed);
        assert_eq!(
            menu_enter("settings", "privacy-settings", false, false),
            Typed
        );
        assert_eq!(menu_enter("mode", "model", false, true), Typed);
        assert_eq!(menu_enter("mod", "model", false, false), Chosen);
        assert_eq!(menu_enter("rlod", "reload", false, false), Complete);
        assert_eq!(menu_enter("rlod", "reload", true, false), Chosen);
    }
}
