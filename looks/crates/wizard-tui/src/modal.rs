//! Vim mode in the composer, on the engine wizard's own TUI and the claude look use
//! (`src/vim.rs`). What is here is what is around it: the setting, the keys it is not given,
//! and markers, each of which is one character to it.

use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use anyhow::Context;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::App;
use crate::menu::{Kind, List};
use crate::vim::{Out, VimKey, VimMode};

/// Whether vim mode starts on: `[ui] vim` in wizard's config, or `editorMode` in Claude's
/// settings (the user's, then the project's, then its local ones, which win).
pub fn starts_on(config: &Path, home: &Path, project: &Path) -> bool {
    let set = || {
        let doc: toml_edit::DocumentMut = std::fs::read_to_string(config).ok()?.parse().ok()?;
        doc.get("ui")?.get("vim")?.as_bool()
    };
    let claude = || {
        [
            home.join(".claude/settings.json"),
            project.join(".claude/settings.json"),
            project.join(".claude/settings.local.json"),
        ]
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .filter_map(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .filter_map(|d| d.get("editorMode")?.as_str().map(|m| m == "vim"))
        .next_back()
    };
    set() == Some(true) || claude() == Some(true)
}

/// Write `[ui] vim` into wizard's config and change nothing else in it. Wizard takes having a
/// config to mean it was set up, so one is never made.
fn save(config: &Path, on: bool) -> anyhow::Result<()> {
    let path = config
        .canonicalize()
        .context("wizard has no config.toml yet")?;
    let mut doc: toml_edit::DocumentMut = std::fs::read_to_string(&path)?.parse()?;
    let ui = doc
        .entry("ui")
        .or_insert(toml_edit::table())
        .as_table_like_mut()
        .context("ui is not a table")?;
    match ui.get_mut("vim").and_then(|v| v.as_value_mut()) {
        Some(v) => {
            let around = v.decor().clone();
            *v = on.into();
            *v.decor_mut() = around;
        }
        None => {
            ui.insert("vim", toml_edit::value(on));
        }
    }
    // beside it and then over it, so that no one ever reads half of it
    #[cfg(unix)]
    let mode = std::fs::metadata(&path)?.permissions().mode() & 0o777;
    let new = path.with_file_name(format!(".config.toml.{}", std::process::id()));
    let write = || -> std::io::Result<()> {
        let mut open = std::fs::OpenOptions::new();
        #[cfg(unix)]
        open.mode(mode);
        let mut f = open.write(true).create_new(true).open(&new)?;
        f.write_all(doc.to_string().as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&new, &path)
    };
    write().inspect_err(|_| drop(std::fs::remove_file(&new)))?;
    Ok(())
}

/// `/vim`.
pub fn toggle(app: &mut App) {
    let on = !app.vim.enabled;
    app.vim.set_enabled(on);
    let said = if on { "vim mode on" } else { "vim mode off" };
    match app.vim_config.as_deref().map(|c| save(c, on)) {
        Some(Err(e)) => app.flash(format!("{said}, but not saved: {e}")),
        _ => app.flash(said),
    }
}

/// The composer is in NORMAL or VISUAL, where the cursor is on a character. While a reason is
/// typed for an answer, it is not vim's.
pub fn commands(app: &App) -> bool {
    active(app) && app.vim.mode != VimMode::Insert
}

pub fn active(app: &App) -> bool {
    app.vim.enabled && !app.pending.as_ref().is_some_and(|p| p.note)
}

/// What is selected, in bytes of the draft.
pub fn selection(app: &App) -> Option<(usize, usize)> {
    let (text, cursor) = view(app);
    let (a, b) = app.vim.selection(&text, cursor).filter(|_| active(app))?;
    Some((byte(app, &text, a), byte(app, &text, b)))
}

/// The draft and the cursor as the engine reads them: every marker one character.
fn view(app: &App) -> (String, usize) {
    let (draft, at) = (app.editor.text(), app.editor.cursor());
    let before = app.pastes.fold(&draft[..at]).chars().count();
    (app.pastes.fold(draft), before)
}

/// Where the character `n` of the engine's `text` is in the draft.
fn byte(app: &App, text: &str, n: usize) -> usize {
    let before: String = text.chars().take(n).collect();
    app.pastes.unfold(&before).len()
}

/// Put the cursor on a character, where that is where it belongs: what moved it was not the
/// engine (a recalled message, the mouse).
pub fn settle(app: &mut App) {
    if !commands(app) {
        return;
    }
    let at = app.editor.cursor();
    // never inside a marker, which is whole
    let out = app.pastes.outside(app.editor.text(), usize::MAX, at);
    app.editor.set_cursor(out);
    let (text, mut cursor) = view(app);
    app.vim.clamp(&text, &mut cursor);
    let to = byte(app, &text, cursor);
    if to != at {
        app.editor.set_cursor(to);
    }
}

/// `true` when vim mode took the key.
pub fn key(app: &mut App, key: KeyEvent) -> bool {
    // a list with a query of its own has the keys
    let list = app.menu.as_ref().map(|m| m.kind);
    if !active(app) || !matches!(list, None | Some(Kind::Slash | Kind::Files)) {
        return false;
    }
    let chord = KeyModifiers::CONTROL | KeyModifiers::ALT;
    let k = match key.code {
        _ if key.modifiers.intersects(chord) => return false,
        KeyCode::Esc => VimKey::Esc,
        KeyCode::Char(c) => VimKey::Char(c),
        KeyCode::Backspace => VimKey::Backspace,
        KeyCode::Delete => VimKey::Delete,
        KeyCode::Left => VimKey::Left,
        KeyCode::Right => VimKey::Right,
        KeyCode::Up => VimKey::Up,
        KeyCode::Down => VimKey::Down,
        KeyCode::Home => VimKey::Home,
        KeyCode::End => VimKey::End,
        _ => VimKey::Other,
    };
    let insert = app.vim.mode == VimMode::Insert;
    if insert && !matches!(k, VimKey::Esc | VimKey::Char(_) | VimKey::Backspace) {
        return false;
    }
    let idle = !app.vim.is_pending() && !app.vim.is_visual();
    match k {
        VimKey::Char('?') if app.editor.is_empty() && idle => return false,
        VimKey::Char('/') if !insert && idle => {
            app.menu = Some(List::history(app.editor.history_entries()));
            return true;
        }
        _ => {}
    }
    let (mut text, mut cursor) = view(app);
    let before = text.clone();
    match app.vim.key(&mut text, &mut cursor, k) {
        Out::Handled => {
            let to = byte(app, &text, cursor);
            if text != before {
                app.editor.set_text(&app.pastes.unfold(&text));
            }
            app.editor.set_cursor(to);
            if k == VimKey::Esc && !insert && idle {
                // nothing to leave: Esc does what it does without vim
                return false;
            }
        }
        Out::HistoryUp => {
            if !crate::keys::take_queued(app) {
                app.editor.history_prev();
            }
        }
        Out::HistoryDown => {
            app.editor.history_next();
        }
        // what is typed, and Enter, Tab and the page keys, go on. A letter that is no command
        // is not typed
        Out::Pass => return !insert && k != VimKey::Other,
    }
    if app.vim.mode == VimMode::Insert {
        crate::keys::refresh_menu(app);
    } else {
        app.menu = None;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("wizard-tui-vim-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("home/.claude")).unwrap();
        std::fs::create_dir_all(d.join("project/.claude")).unwrap();
        d
    }

    #[test]
    fn the_setting_is_wizards_or_claudes() {
        let d = dir("on");
        let (config, home, project) = (d.join("config.toml"), d.join("home"), d.join("project"));
        let on = || starts_on(&config, &home, &project);
        assert!(!on(), "nothing says so");
        std::fs::write(&config, "[ui]\nvim = true\n").unwrap();
        assert!(on());
        std::fs::write(&config, "[ui]\nvim = false\n").unwrap();
        assert!(!on());
        std::fs::write(
            home.join(".claude/settings.json"),
            r#"{"editorMode":"vim"}"#,
        )
        .unwrap();
        assert!(on());
        let local = project.join(".claude/settings.local.json");
        std::fs::write(local, r#"{"editorMode":"normal"}"#).unwrap();
        assert!(!on(), "the project's local settings win");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn saving_changes_one_line_and_keeps_the_file_private() {
        let d = dir("save");
        let (real, config) = (d.join("real.toml"), d.join("config.toml"));
        assert!(save(&config, true).is_err() && !config.exists());
        let text = "# mine\nmodel = \"m\" # why\n\n[ui]\ncompact = true\nvim = false # off\n\n[[providers]]\nname = \"p\"\n";
        std::fs::write(&real, text).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&real, &config).unwrap();
        save(&config, true).unwrap();
        let want = text.replace("vim = false", "vim = true");
        assert_eq!(std::fs::read_to_string(&real).unwrap(), want);
        assert!(config.is_symlink(), "a link is still one");
        let mode = std::fs::metadata(&real).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // with no [ui], and with a file that does not parse
        std::fs::write(&real, "model = \"m\"\n").unwrap();
        save(&config, true).unwrap();
        assert!(starts_on(&config, &d, &d));
        std::fs::write(&real, "model = \n").unwrap();
        assert!(save(&config, true).is_err());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "model = \n");
        assert_eq!(
            std::fs::read_dir(&d).unwrap().count(),
            4,
            "nothing left over"
        );
        std::fs::remove_dir_all(d).unwrap();
    }
}
