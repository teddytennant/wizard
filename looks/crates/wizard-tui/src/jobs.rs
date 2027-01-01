//! Pinned above the draft. Selection follows a run, not its changing position.
use agent_core::{subagents, Shell, Subagent};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::App;
use crate::style;
use crate::text::{clean, plain, span, Line};
use crate::transcript::INDENT;

#[derive(PartialEq)]
pub(crate) enum Id {
    Shell(String, u64),
    Agent(u64),
}

fn running(app: &App) -> impl Iterator<Item = Id> + '_ {
    app.shells
        .iter()
        .map(|s| Id::Shell(s.session.clone(), s.id))
        .chain(
            app.subagents
                .iter()
                .filter(|a| a.ended.is_none())
                .map(|a| Id::Agent(a.run)),
        )
}

pub fn refresh(app: &mut App) {
    if let Some(id) = &app.inspecting {
        if !running(app).any(|other| *id == other) {
            let next = running(app).next();
            app.inspecting = next;
        }
    }
}

pub fn key(app: &mut App, key: KeyEvent) -> bool {
    let toggle = key == KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
    let plain = key.modifiers.is_empty();
    if let Some(id) = &app.inspecting {
        let ids: Vec<_> = running(app).collect();
        let n = ids.len();
        if let Some(i) = ids.iter().position(|other| other == id) {
            if plain && matches!(key.code, KeyCode::Up | KeyCode::Down) {
                let next = if key.code == KeyCode::Up {
                    i + n - 1
                } else {
                    i + 1
                };
                app.inspecting = ids.into_iter().nth(next % n);
                return true;
            }
        }
        // Typing goes straight back to the composer. Never pass Esc on to cancellation.
        app.inspecting = None;
        return toggle || key.code == KeyCode::Esc;
    }
    if toggle || (plain && key.code == KeyCode::Down && app.editor.is_empty()) {
        let first = running(app).next();
        app.inspecting = first;
        return app.inspecting.is_some();
    }
    false
}

fn one_line(s: &str) -> String {
    clean(s).replace('\n', " ")
}

fn detail(label: &str, content: &str) -> Line {
    Line::new(vec![
        plain(" ".repeat(INDENT + 2)),
        span(format!("{label:<8}"), style::dim()),
        plain(one_line(content)),
    ])
}

fn shell_rows(s: &Shell, other_session: bool, room: usize) -> Vec<Line> {
    let mins = s.elapsed / 60;
    let secs = s.elapsed % 60;
    let source = if other_session {
        " · earlier session"
    } else {
        ""
    };
    let mut rows = vec![Line::new(vec![
        plain(" ".repeat(INDENT)),
        span(format!("shell #{}", s.id), style::bold()),
        span(format!("  {mins}:{secs:02}{source}  "), style::dim()),
        plain(one_line(&s.command)),
    ])];
    let output = clean(&s.tail.replace('\r', "\n"));
    let tail: Vec<_> = output
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(room.saturating_sub(1))
        .collect();
    if tail.is_empty() && room > 1 {
        rows.push(detail("output", "waiting for output"));
    }
    for (i, line) in tail.into_iter().rev().enumerate() {
        rows.push(detail(if i == 0 { "output" } else { "" }, line));
    }
    rows
}

fn agent_rows(a: &Subagent, room: usize) -> Vec<Line> {
    let elapsed = subagents::now().saturating_sub(a.started);
    let mut rows = vec![Line::new(vec![
        plain(" ".repeat(INDENT)),
        span(one_line(&a.name), style::bold()),
        span(
            if a.background { " · background" } else { "" },
            style::dim(),
        ),
        span(
            format!("  {}:{:02}", elapsed / 60, elapsed % 60),
            style::dim(),
        ),
    ])];
    if !a.task.is_empty() && room >= 3 {
        rows.push(detail("task", &a.task));
    }
    rows.push(detail("now", &a.activity));
    for tool in a.recent.iter().rev().take(room.saturating_sub(rows.len())) {
        rows.push(detail("prev", tool));
    }
    rows
}

pub fn rows(app: &App) -> Vec<Line> {
    let n = app.shells.len();
    let agents = app.subagents.iter().filter(|a| a.ended.is_none()).count();
    let mut rows = Vec::new();
    let cols = app.cols;
    let indent = || plain(" ".repeat(INDENT));
    if let Some(id) = &app.inspecting {
        let pos = running(app)
            .position(|other| &other == id)
            .unwrap_or_default()
            + 1;
        let room = app.rows.saturating_sub(9).clamp(2, 6);
        rows.push(Line::new(vec![
            indent(),
            span(format!("●  {pos}/{}  ", n + agents), style::ok()),
            span("↑ ↓ switch   esc close", style::dim()),
        ]));
        match id {
            Id::Shell(session, id) => {
                if let Some(s) = app
                    .shells
                    .iter()
                    .find(|s| s.session == *session && s.id == *id)
                {
                    rows.extend(shell_rows(s, s.session != app.session_id, room));
                }
            }
            Id::Agent(run) => {
                if let Some(a) = app.subagents.iter().find(|a| a.run == *run) {
                    rows.extend(agent_rows(a, room));
                }
            }
        }
    } else {
        if n + agents > 0 {
            let mut counts = vec![];
            if n > 0 {
                counts.push(format!(
                    "{n} background shell{}",
                    if n == 1 { "" } else { "s" }
                ));
            }
            if agents > 0 {
                counts.push(format!(
                    "{agents} agent{}",
                    if agents == 1 { "" } else { "s" }
                ));
            }
            let hint = if app.editor.is_empty() {
                "↓ inspect"
            } else {
                "ctrl+t inspect"
            };
            rows.push(Line::new(vec![
                indent(),
                span("●  ", style::ok()),
                span(counts.join(" · "), style::bold()),
                span(format!("   {hint}"), style::dim()),
            ]));
            for s in app.shells.iter().take(2) {
                rows.push(Line::new(vec![
                    indent(),
                    span(
                        format!("#{}  {}:{:02}  ", s.id, s.elapsed / 60, s.elapsed % 60),
                        style::dim(),
                    ),
                    plain(one_line(&s.command)),
                ]));
            }
        }
        for row in subagents::lines(&app.subagents, cols.saturating_sub(INDENT)) {
            rows.push(Line::new(vec![
                indent(),
                span(one_line(&row), style::dim()),
            ]));
        }
    }
    rows.into_iter()
        .take(app.rows.saturating_sub(6).max(1))
        .map(|row| row.truncate(cols))
        .collect()
}
