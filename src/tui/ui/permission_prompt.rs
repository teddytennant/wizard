//! Claude Code's permission dialog, for the house TUI.
//!
//! A tool call that needs approval parks the turn
//! ([`AgentEvent::PermissionRequest`](crate::agent::AgentEvent)); this holds
//! the question, takes the keys, and draws the box at the bottom of the screen
//! with three answers: yes, yes and don't ask again, no (and say what to do
//! differently). A no with nothing typed ends the turn; with a note, the model
//! reads it and carries on. An edit shows the change as a numbered diff
//! against the file.
//!
//! The prompt guards file and command access, so a key that was on its way to
//! the composer must not answer it. Keys are ignored until the prompt has been
//! on screen, with nothing typed, for [`QUIET`]. Esc and Ctrl+C refuse at any
//! time, because refusing is always safe.

use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use serde_json::Value;
use tokio::sync::oneshot;

use super::{accent, diff, dim, muted, wrap_lines};
use crate::agent::PermissionAnswer;
use crate::agent::permissions::Offer;
use crate::ext::hooks::toolmap::{self, ToolClass};
use crate::tui::theme::{self, Token};

/// How long the prompt must be on screen with no keys arriving before a key
/// can answer it. Each early key starts the wait again, so someone typing
/// through the moment it opens answers nothing.
pub const QUIET: Duration = Duration::from_millis(500);

/// One open question, and the channel its answer goes back through.
#[derive(Debug)]
pub struct PermissionPrompt {
    pub tool: String,
    pub args: Value,
    pub reason: String,
    pub offer: Option<Offer>,
    /// Index into [`Self::labels`].
    pub selected: usize,
    /// What has been typed while the last option is selected.
    pub feedback: String,
    /// What an edit would change, read from the file when the prompt opened.
    preview: Option<Preview>,
    /// Keys before this are swallowed. See [`QUIET`].
    quiet_until: Instant,
    respond: Option<oneshot::Sender<PermissionAnswer>>,
}

/// An edit as it would land.
#[derive(Debug)]
struct Preview {
    /// The file does not exist yet.
    creates: bool,
    rows: Vec<Line<'static>>,
}

impl PermissionPrompt {
    pub fn new(
        tool: String,
        args: Value,
        reason: String,
        offer: Option<Offer>,
        respond: oneshot::Sender<PermissionAnswer>,
    ) -> Self {
        let preview = edit_preview(&tool, &args);
        Self {
            tool,
            args,
            reason,
            offer,
            selected: 0,
            feedback: String::new(),
            preview,
            quiet_until: Instant::now() + QUIET,
            respond: Some(respond),
        }
    }

    /// Start the quiet wait again, for a prompt that has just come on screen
    /// because the one in front of it was answered.
    pub fn hold(&mut self) {
        self.quiet_until = Instant::now() + QUIET;
    }

    /// Skip the quiet wait.
    #[cfg(test)]
    pub fn arm(&mut self) {
        self.quiet_until = Instant::now();
    }

    /// The answers, in order.
    pub fn labels(&self) -> Vec<String> {
        let mut labels = vec!["Yes".to_string()];
        if let Some(offer) = &self.offer {
            labels.push(offer.label.clone());
        }
        labels.push("No, and tell Wizard what to do differently".to_string());
        labels
    }

    fn deny_index(&self) -> usize {
        self.labels().len() - 1
    }

    /// Send the answer back into the paused turn.
    pub fn answer(&mut self, answer: PermissionAnswer) {
        if let Some(respond) = self.respond.take() {
            let _ = respond.send(answer);
        }
    }

    /// Handle a key. `true` once the prompt is answered and can be dropped.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        self.handle_key_at(key, Instant::now())
    }

    fn handle_key_at(&mut self, key: KeyEvent, now: Instant) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Esc || (ctrl && key.code == KeyCode::Char('c')) {
            self.answer(PermissionAnswer::Deny { feedback: None });
            return true;
        }
        if now < self.quiet_until {
            self.quiet_until = now + QUIET;
            return false;
        }
        let deny = self.deny_index();
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let typing = self.selected == deny;
        match key.code {
            KeyCode::Up | KeyCode::BackTab => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => self.selected = (self.selected + 1).min(deny),
            KeyCode::Enter => return self.commit(),
            KeyCode::Char(digit @ '1'..='9') if plain && !typing => {
                let at = digit as usize - '1' as usize;
                if at < deny {
                    self.selected = at;
                    return self.commit();
                }
                // Choosing "no" opens the line to say why; Enter sends it.
                if at == deny {
                    self.selected = deny;
                }
            }
            KeyCode::Char('y') if plain && !typing => {
                self.selected = 0;
                return self.commit();
            }
            KeyCode::Char('n') if plain && !typing => self.selected = deny,
            KeyCode::Backspace if typing => {
                self.feedback.pop();
            }
            KeyCode::Char(c) if plain && typing => self.feedback.push(c),
            _ => {}
        }
        false
    }

    /// Pasted text goes into the note when "no" is selected, and nowhere
    /// otherwise: a paste never answers the prompt.
    pub fn paste(&mut self, text: &str) {
        self.paste_at(text, Instant::now());
    }

    fn paste_at(&mut self, text: &str, now: Instant) {
        if now < self.quiet_until {
            self.quiet_until = now + QUIET;
        } else if self.selected == self.deny_index() {
            self.feedback
                .extend(text.chars().map(|c| if c.is_control() { ' ' } else { c }));
        }
    }

    fn commit(&mut self) -> bool {
        let deny = self.deny_index();
        let answer = if self.selected == 0 {
            PermissionAnswer::Allow { remember: false }
        } else if self.selected == deny {
            let text = self.feedback.trim();
            PermissionAnswer::Deny {
                feedback: (!text.is_empty()).then(|| text.to_string()),
            }
        } else {
            PermissionAnswer::Allow { remember: true }
        };
        self.answer(answer);
        true
    }

    /// The heading Claude puts over the tool's own detail.
    fn heading(&self) -> &'static str {
        if toolmap::claude_name(&self.tool) == "Workflow" {
            return super::workflow_panel::approval(&self.args).0;
        }
        match toolmap::class(&self.tool) {
            ToolClass::Shell => "Bash command",
            ToolClass::Edit if self.preview.as_ref().is_some_and(|p| p.creates) => "Create file",
            ToolClass::Edit => "Edit file",
            ToolClass::Web => "Fetch",
            ToolClass::Mcp => "Tool use",
            _ => "Tool use",
        }
    }

    /// What the call is, as lines of text: the command, the file, the URL.
    /// An edit's change itself is [`Self::preview`].
    fn detail(&self) -> Vec<String> {
        let text = |key: &str| self.args.get(key).and_then(Value::as_str);
        if toolmap::claude_name(&self.tool) == "Workflow" {
            return super::workflow_panel::approval(&self.args).1;
        }
        match toolmap::class(&self.tool) {
            ToolClass::Shell => {
                let mut out: Vec<String> = text("command")
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_string)
                    .collect();
                if let Some(description) = text("description") {
                    out.push(description.to_string());
                }
                out
            }
            ToolClass::Edit => toolmap::paths(&self.tool, &self.args)
                .into_iter()
                .take(1)
                .map(|path| shown_path(&path))
                .collect(),
            ToolClass::Web => vec![
                text("url")
                    .or_else(|| text("query"))
                    .unwrap_or_default()
                    .to_string(),
            ],
            _ => {
                let shown = serde_json::to_string(&self.args).unwrap_or_default();
                vec![toolmap::claude_name(&self.tool), shown]
            }
        }
    }
}

/// `path` relative to the working directory when it is under it.
fn shown_path(path: &str) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    Path::new(path)
        .strip_prefix(&cwd)
        .map(|rest| rest.display().to_string())
        .unwrap_or_else(|_| path.to_string())
}

/// The change an edit would make, against the file as it is now, so the rows
/// carry the file's line numbers and the lines around the change.
/// `apply_patch` is shown as the patch the model wrote.
fn edit_preview(tool: &str, args: &Value) -> Option<Preview> {
    let text = |key: &str| args.get(key).and_then(Value::as_str);
    if tool == "apply_patch" {
        let patch = ["patch", "input", "diff"]
            .iter()
            .find_map(|key| text(key))?;
        let rows = patch
            .lines()
            .filter(|line| !line.starts_with("*** "))
            .map(|line| {
                let token = match line.chars().next() {
                    Some('+') => Token::DiffAdd,
                    Some('-') => Token::DiffDel,
                    _ => Token::Faint,
                };
                Line::from(Span::styled(line.to_string(), theme::style(token)))
            })
            .collect();
        return Some(Preview {
            creates: false,
            rows,
        });
    }
    let name = toolmap::claude_name(tool);
    let path = Path::new(text("path").or_else(|| text("file_path"))?);
    let creates = name == "Write" && !path.exists();
    let file = diff::read_small(path);
    let rendered = match name.as_str() {
        "Write" => diff::render(file.as_deref().unwrap_or(""), text("content")?, 1),
        "Edit" => {
            let (old, new) = (text("old_string")?, text("new_string")?);
            let all = args.get("replace_all").and_then(Value::as_bool) == Some(true);
            match file.filter(|file| file.contains(old)) {
                Some(file) if all => diff::render(&file, &file.replace(old, new), 1),
                Some(file) => diff::render(&file, &file.replacen(old, new, 1), 1),
                // The tool will say what is wrong; show what was asked.
                None => diff::render(old, new, 1),
            }
        }
        _ => return None,
    };
    Some(Preview {
        creates,
        rows: rendered.rows,
    })
}

/// Draw the dialog over the bottom of the frame.
pub fn draw(frame: &mut Frame, prompt: &PermissionPrompt) {
    let area = frame.area();
    let width = area.width.max(20);
    let inner_width = width.saturating_sub(4) as usize;
    let wrap = |lines: Vec<Line<'static>>| wrap_lines(Text::from(lines), inner_width);

    let mut head: Vec<Line<'static>> = vec![
        Line::from(Span::styled(
            prompt.heading().to_string(),
            theme::style(Token::Heading).bold(),
        )),
        Line::default(),
    ];
    for row in prompt.detail() {
        head.push(Line::from(Span::styled(format!("  {row}"), muted())));
    }

    let mut tail: Vec<Line<'static>> = vec![
        Line::default(),
        Line::from(Span::raw("Do you want to proceed?")),
    ];
    let deny = prompt.deny_index();
    for (at, label) in prompt.labels().into_iter().enumerate() {
        let picked = at == prompt.selected;
        let marker = if picked { "❯" } else { " " };
        let style = if picked { accent().bold() } else { dim() };
        tail.push(Line::from(Span::styled(
            format!("{marker} {}. {label}", at + 1),
            style,
        )));
        if at == deny && picked {
            let note = if prompt.feedback.is_empty() {
                Span::styled("type what to do instead, or enter to stop", dim().italic())
            } else {
                Span::raw(prompt.feedback.clone())
            };
            tail.push(Line::from(vec![Span::styled("     › ", accent()), note]));
        }
    }

    let (head, tail) = (wrap(head), wrap(tail));
    let mut preview = prompt
        .preview
        .as_ref()
        .map(|preview| {
            wrap(
                preview
                    .rows
                    .iter()
                    .map(|row| {
                        let mut spans = vec![Span::raw("  ")];
                        spans.extend(row.spans.iter().cloned());
                        Line::from(spans)
                    })
                    .collect(),
            )
        })
        .unwrap_or_default();
    // The answers always fit; the diff gets what is left, and says how much
    // it could not show.
    let room = (area.height as usize)
        .saturating_sub(2 + head.len() + tail.len())
        .max(1);
    if preview.len() > room {
        let hidden = preview.len() - (room - 1);
        preview.truncate(room - 1);
        preview.push(Line::from(Span::styled(
            format!("  … {hidden} more lines"),
            dim(),
        )));
    }
    let wrapped: Vec<Line<'static>> = head.into_iter().chain(preview).chain(tail).collect();

    let height = (wrapped.len() as u16 + 2).min(area.height);
    let rect = Rect {
        x: area.x,
        y: area.bottom().saturating_sub(height),
        width: width.min(area.width),
        height,
    }
    .intersection(area);
    if rect.height < 3 || rect.width < 12 {
        return;
    }
    frame.render_widget(Clear, rect);
    let hint = match (prompt.selected == deny, prompt.feedback.trim().is_empty()) {
        (true, true) => " enter stop the turn · esc no ",
        (true, false) => " enter send · esc no ",
        (false, _) => " enter confirm · esc no ",
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::style(Token::Warning))
        .title_bottom(Line::from(Span::styled(hint, dim())).centered());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let skip = wrapped.len().saturating_sub(inner.height as usize);
    frame.render_widget(
        Paragraph::new(Text::from(
            wrapped.into_iter().skip(skip).collect::<Vec<_>>(),
        )),
        inner,
    );
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyEventKind;

    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        let mut event = KeyEvent::new(code, KeyModifiers::NONE);
        event.kind = KeyEventKind::Press;
        event
    }

    fn open(offer: bool) -> (PermissionPrompt, oneshot::Receiver<PermissionAnswer>) {
        let (send, receive) = oneshot::channel();
        let offer = offer.then(|| Offer {
            label: "Yes, and don't ask again for git commit:* commands".to_string(),
            rules: vec!["Bash(git commit:*)".to_string()],
            scope: crate::agent::permissions::Scope::Project,
        });
        let mut prompt = PermissionPrompt::new(
            "execute".to_string(),
            serde_json::json!({"command": "git commit -m x"}),
            "needs approval".to_string(),
            offer,
            send,
        );
        prompt.arm();
        (prompt, receive)
    }

    #[test]
    fn enter_on_the_first_option_allows_once() {
        let (mut prompt, mut answer) = open(true);
        assert!(prompt.handle_key(key(KeyCode::Enter)));
        assert_eq!(
            answer.try_recv().unwrap(),
            PermissionAnswer::Allow { remember: false }
        );
    }

    #[test]
    fn the_second_option_remembers() {
        let (mut prompt, mut answer) = open(true);
        assert!(prompt.handle_key(key(KeyCode::Char('2'))));
        assert_eq!(
            answer.try_recv().unwrap(),
            PermissionAnswer::Allow { remember: true }
        );
    }

    #[test]
    fn without_an_offer_two_is_no_and_typing_is_the_feedback() {
        let (mut prompt, mut answer) = open(false);
        assert_eq!(prompt.labels().len(), 2);
        assert!(!prompt.handle_key(key(KeyCode::Char('2'))));
        assert_eq!(prompt.selected, 1);
        for c in "use rg".chars() {
            prompt.handle_key(key(KeyCode::Char(c)));
        }
        assert!(prompt.handle_key(key(KeyCode::Enter)));
        assert_eq!(
            answer.try_recv().unwrap(),
            PermissionAnswer::Deny {
                feedback: Some("use rg".to_string())
            }
        );
    }

    #[test]
    fn escape_refuses_without_feedback() {
        let (mut prompt, mut answer) = open(true);
        assert!(prompt.handle_key(key(KeyCode::Esc)));
        assert_eq!(
            answer.try_recv().unwrap(),
            PermissionAnswer::Deny { feedback: None }
        );
    }

    #[test]
    fn arrows_move_and_clamp() {
        let (mut prompt, _answer) = open(true);
        prompt.handle_key(key(KeyCode::Down));
        prompt.handle_key(key(KeyCode::Down));
        prompt.handle_key(key(KeyCode::Down));
        assert_eq!(prompt.selected, 2);
        prompt.handle_key(key(KeyCode::Up));
        assert_eq!(prompt.selected, 1);
    }

    #[test]
    fn keys_that_arrive_as_it_opens_answer_nothing() {
        let (send, mut answer) = oneshot::channel();
        let mut prompt = PermissionPrompt::new(
            "execute".to_string(),
            serde_json::json!({"command": "rm -rf build"}),
            String::new(),
            None,
            send,
        );
        let opened = Instant::now();
        // Someone typing "1" and Enter into the composer as the box opens.
        let mut at = opened;
        for code in [KeyCode::Char('1'), KeyCode::Enter, KeyCode::Char('y')] {
            at += QUIET / 2;
            assert!(!prompt.handle_key_at(key(code), at));
        }
        prompt.paste_at("1\n", at);
        assert!(answer.try_recv().is_err(), "nothing answered while typing");
        // Once the keys stop for the quiet time, a key counts.
        assert!(prompt.handle_key_at(key(KeyCode::Char('1')), at + QUIET));
        assert_eq!(
            answer.try_recv().unwrap(),
            PermissionAnswer::Allow { remember: false }
        );
    }

    #[test]
    fn escape_refuses_even_while_quiet() {
        let (send, mut answer) = oneshot::channel();
        let mut prompt =
            PermissionPrompt::new("execute".into(), Value::Null, String::new(), None, send);
        assert!(prompt.handle_key(key(KeyCode::Esc)));
        assert_eq!(
            answer.try_recv().unwrap(),
            PermissionAnswer::Deny { feedback: None }
        );
    }

    #[test]
    fn choosing_no_by_number_takes_a_note_and_a_paste_never_answers() {
        let (mut prompt, mut answer) = open(true);
        prompt.paste("2\n");
        assert!(answer.try_recv().is_err());
        assert!(!prompt.handle_key(key(KeyCode::Char('3'))));
        assert_eq!(prompt.selected, 2);
        prompt.paste("use\nrg");
        assert!(prompt.handle_key(key(KeyCode::Enter)));
        assert_eq!(
            answer.try_recv().unwrap(),
            PermissionAnswer::Deny {
                feedback: Some("use rg".to_string())
            }
        );
    }

    fn rows(preview: &Preview) -> Vec<String> {
        preview
            .rows
            .iter()
            .map(|row| row.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn an_edit_shows_the_removed_line_with_its_number_and_context() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("main.rs");
        std::fs::write(&file, "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
        let args = serde_json::json!({
            "path": file.to_str().unwrap(),
            "old_string": "hello",
            "new_string": "hi",
        });
        let preview = edit_preview("edit_file", &args).unwrap();
        assert!(!preview.creates);
        assert_eq!(
            rows(&preview),
            [
                "1   fn main() {",
                "2 -     println!(\"hello\");",
                "2 +     println!(\"hi\");",
                "3   }",
            ]
        );
    }

    #[test]
    fn a_new_file_is_created_and_every_line_is_there_to_show() {
        let dir = tempfile::tempdir().unwrap();
        let content: String = (1..=30).map(|n| format!("{n}\n")).collect();
        let args = serde_json::json!({
            "path": dir.path().join("w.txt").to_str().unwrap(),
            "content": content,
        });
        let preview = edit_preview("write_file", &args).unwrap();
        assert!(preview.creates);
        assert_eq!(preview.rows.len(), 30);
    }

    #[test]
    fn a_diff_taller_than_the_screen_says_how_much_is_hidden() {
        use ratatui::{Terminal, backend::TestBackend};
        let dir = tempfile::tempdir().unwrap();
        let content: String = (1..=30).map(|n| format!("{n}\n")).collect();
        let (send, _answer) = oneshot::channel();
        let prompt = PermissionPrompt::new(
            "write_file".into(),
            serde_json::json!({
                "path": dir.path().join("w.txt").to_str().unwrap(),
                "content": content,
            }),
            String::new(),
            None,
            send,
        );
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|frame| draw(frame, &prompt)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = buffer
            .content()
            .chunks(60)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>() + "\n")
            .collect();
        for shown in ["Create file", "1 + 1", " more lines", "1. Yes", "2. No"] {
            assert!(screen.contains(shown), "{shown:?} missing from\n{screen}");
        }
        // A long temp path wraps on macOS and pushes one diff row off, so count rather than fix it.
        let shown = (1..=30)
            .filter(|n| screen.contains(&format!(" {n} + {n} ")))
            .count();
        let hidden: usize = screen
            .split_once(" more lines")
            .and_then(|(before, _)| before.rsplit(' ').next()?.parse().ok())
            .unwrap_or_else(|| panic!("no hidden count in\n{screen}"));
        assert_eq!(shown + hidden, 30, "{screen}");
    }
}
