//! Claude Code's `statusLine` setting in the TUI: a command handed the session as JSON on stdin,
//! whose rows sit above the footer. Running it, its payload and its colours are the shared
//! `src/claude/statusline.rs`, the same as in the claude look.

use std::path::Path;
use std::time::Duration;

use crate::app::App;
use crate::statusline_run::{ansi_spans, RunIn, Session};
use crate::text::{plain, span, Line};

/// Rows the command's output may take.
const MAX_ROWS: usize = 4;

/// What the command may show, to run it again when it changes.
#[derive(Default, Debug, PartialEq)]
pub struct Seen {
    busy: bool,
    model: String,
    effort: String,
    mode: String,
    plan: bool,
    vim: Option<&'static str>,
}

impl App {
    /// Read the `statusLine` setting (Claude's settings files under `home`; the project's come from `wizard`, see `load`).
    pub fn load_status_line(&mut self, home: &Path) {
        self.status_line.reload(home);
        self.status_home = Some(home.to_path_buf());
    }

    fn statusline_seen(&self) -> Seen {
        Seen {
            busy: self.turn.is_some(),
            model: self.cfg.model.clone(),
            effort: self.cfg.effort.clone(),
            mode: self.cfg.mode.clone(),
            plan: self.plan,
            vim: self.vim.label(),
        }
    }

    fn statusline_payload(&self) -> serde_json::Value {
        let cwd = self.cwd.to_string_lossy().into_owned();
        let transcript = self.status_home.as_deref().map_or(String::new(), |home| {
            let file = format!(".wizard/sessions/{}.jsonl", self.session_id);
            home.join(file).display().to_string()
        });
        Session {
            session_id: &self.session_id,
            transcript_path: transcript,
            cwd: &cwd,
            model_id: &self.cfg.model,
            model_name: &self.cfg.model,
            effort: &self.cfg.effort,
            version: &self.version,
            input_tokens: self.usage.input_tokens,
            output_tokens: self.usage.output_tokens,
            cached_tokens: self.usage.cached_tokens,
            context_tokens: self.usage.context_tokens,
            window: self.usage.context_window,
            cost_usd: self.usage.cost_usd.unwrap_or(0.0),
            duration_ms: 0,
            vim_mode: self.vim.label(),
        }
        .payload()
    }

    /// Run the command again when what it may show changed, and take a finished run's rows.
    /// True when the rows changed.
    pub fn statusline_tick(&mut self) -> bool {
        let seen = self.statusline_seen();
        if seen != self.statusline_seen_last {
            // a turn ending may have been `/statusline` itself: read the settings again
            if self.statusline_seen_last.busy && !seen.busy {
                if let Some(home) = self.status_home.clone() {
                    self.status_line.reload(&home);
                }
            }
            self.statusline_seen_last = seen;
            self.status_line.trigger();
        }
        if !self.status_line.on() {
            return false;
        }
        let run_in = RunIn {
            cwd: self.cwd.clone(),
            cols: self.cols.min(u16::MAX as usize) as u16,
            rows: self.rows.min(u16::MAX as usize) as u16,
            session_id: self.session_id.clone(),
        };
        let payload = if self.status_line.run_due() {
            self.statusline_payload().to_string()
        } else {
            String::new()
        };
        self.status_line.tick(|| payload, &run_in, MAX_ROWS)
    }

    /// How long until the command is due, for the loop to wake then.
    pub fn statusline_due(&self) -> Option<Duration> {
        let at = self.status_line.next_due()?;
        Some(at.saturating_duration_since(std::time::Instant::now()))
    }

    /// The command's rows, indented by two and its `padding`, in its own colours.
    pub fn statusline_rows(&self) -> Vec<Line> {
        let Some(cfg) = &self.status_line.cfg else {
            return Vec::new();
        };
        let lead = " ".repeat(2 + cfg.padding);
        self.status_line
            .lines
            .iter()
            .take(MAX_ROWS)
            .map(|row| {
                let mut line = Line::new(vec![plain(lead.clone())]);
                for s in ansi_spans(row) {
                    line.push(span(s.content.into_owned(), s.style));
                }
                line.truncate(self.cols)
            })
            .collect()
    }
}
