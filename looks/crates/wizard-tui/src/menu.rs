//! The lists that open under the composer: `/` commands, `@` files, models, sessions, and
//! ctrl+r history search. One filterable list, opened and read the same way for each.

use agent_core::{Config, SessionInfo, SlashCommand};

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub label: String,
    pub detail: String,
    /// What choosing it means: a command name, a path, a model id, a session id, a prompt.
    pub value: String,
    /// The command wants an argument after it.
    pub takes_arg: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Slash,
    Files,
    Models,
    Sessions,
    History,
    /// The user's earlier messages, to go back to.
    Rewind,
    /// The provider picker's rows and waits.
    Providers,
    /// One thing to type for a provider being added: a key, a URL. `query` holds it.
    Field,
    Efforts,
    Modes,
}

#[derive(Clone, Debug)]
pub struct List {
    pub kind: Kind,
    pub all: Vec<Item>,
    pub shown: Vec<(Item, Vec<usize>)>,
    pub sel: usize,
    pub query: String,
    /// For `@`: byte offset of the `@` in the draft.
    pub anchor: usize,
    pub title: &'static str,
    /// The items are still on their way (the session list takes a moment with many sessions).
    pub loading: bool,
    /// For `@`: how many files match, whether all of them were looked at, whether there were
    /// too many for that, and Enter (or Tab) while what is asked for was not there yet.
    pub total: usize,
    pub complete: bool,
    pub cut: bool,
    pub pick: Option<bool>,
    /// A line above the rows: what a field asks for, what a check is waiting on, the question
    /// before a provider is removed.
    pub note: String,
    /// What is typed shows as dots: it is a key.
    pub masked: bool,
}

/// Rows of the list on screen at once.
pub const ROWS: usize = 6;

pub type Menu = List;

impl List {
    fn new(kind: Kind, title: &'static str, all: Vec<Item>) -> List {
        let mut l = List {
            kind,
            all,
            shown: Vec::new(),
            sel: 0,
            query: String::new(),
            anchor: 0,
            title,
            loading: false,
            total: 0,
            complete: false,
            cut: false,
            pick: None,
            note: String::new(),
            masked: false,
        };
        l.filter("");
        l
    }

    pub fn slash(cmds: &[SlashCommand], local: &[(&str, &str)]) -> List {
        let mut all: Vec<Item> = local
            .iter()
            .map(|(n, d)| Item {
                label: format!("/{n}"),
                detail: d.to_string(),
                value: n.to_string(),
                takes_arg: false,
            })
            .collect();
        for c in cmds {
            if all.iter().any(|i| i.value == c.name) {
                continue;
            }
            all.push(Item {
                label: format!("/{}", c.name),
                detail: c.description.clone(),
                value: c.name.clone(),
                // `<name>` is required, so Enter completes and waits; `[name]` is optional,
                // so Enter runs the bare command, which opens its picker if it has one
                takes_arg: c.input_hint.contains('<'),
            });
        }
        List::new(Kind::Slash, "commands", all)
    }

    /// The list for an `@`. What is in it comes from the finder.
    pub fn files(anchor: usize) -> List {
        let mut l = List::new(Kind::Files, "files", Vec::new());
        l.anchor = anchor;
        l
    }

    /// What was found. The selection stays on its file when that is still there.
    pub fn found(&mut self, f: crate::finder::Found) {
        let was = self.selected().map(|i| i.value.clone());
        let again = !self.loading;
        let item = |path: String| Item {
            label: path.clone(),
            detail: String::new(),
            value: path,
            takes_arg: false,
        };
        let matches = f.matches.into_iter();
        self.shown = matches.map(|(path, hits)| (item(path), hits)).collect();
        let same = self
            .shown
            .iter()
            .position(|(i, _)| Some(&i.value) == was.as_ref());
        self.sel = same.filter(|_| again).unwrap_or(0);
        (self.total, self.complete, self.cut) = (f.total, f.complete, f.cut);
        self.loading = false;
    }

    pub fn models(cfg: &Config) -> List {
        let all = cfg
            .models
            .iter()
            .map(|m| Item {
                label: if m.name.is_empty() {
                    m.id.clone()
                } else {
                    m.name.clone()
                },
                detail: if m.id == cfg.model {
                    format!("{} · current", m.provider)
                } else {
                    m.provider.clone()
                },
                value: m.id.clone(),
                takes_arg: false,
            })
            .collect();
        let mut l = List::new(Kind::Models, "models", all);
        if let Some(i) = l.shown.iter().position(|(it, _)| it.value == cfg.model) {
            l.sel = i;
        }
        l
    }

    pub fn efforts(cfg: &Config) -> List {
        List::values(Kind::Efforts, "effort", &cfg.efforts, &cfg.effort)
    }

    pub fn modes(cfg: &Config) -> List {
        List::values(Kind::Modes, "mode", &cfg.modes, &cfg.mode)
    }

    /// The values a setting can have, opened at the one it has.
    fn values(kind: Kind, title: &'static str, all: &[String], now: &str) -> List {
        let item = |v: &String| Item {
            label: v.clone(),
            detail: if v == now {
                "current".into()
            } else {
                String::new()
            },
            value: v.clone(),
            takes_arg: false,
        };
        let mut l = List::new(kind, title, all.iter().map(item).collect());
        l.sel = l
            .shown
            .iter()
            .position(|(i, _)| i.value == now)
            .unwrap_or(0);
        l
    }

    pub fn sessions(sessions: &[SessionInfo], cwd: &std::path::Path) -> List {
        let here = cwd.display().to_string();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let mut s: Vec<&SessionInfo> = sessions.iter().collect();
        // this directory's sessions first, newest first within each group
        s.sort_by_key(|x| (x.cwd != here, -x.updated));
        let all = s
            .iter()
            .map(|x| Item {
                label: if x.title.is_empty() {
                    x.id.clone()
                } else {
                    crate::text::clean(&x.title)
                },
                detail: {
                    let ago = ago(now - x.updated);
                    if x.cwd == here || x.cwd.is_empty() {
                        ago
                    } else {
                        format!("{ago} · {}", short_dir(&x.cwd))
                    }
                },
                value: x.id.clone(),
                takes_arg: false,
            })
            .collect();
        List::new(Kind::Sessions, "sessions", all)
    }

    pub fn history<'a>(entries: impl Iterator<Item = &'a str>) -> List {
        let mut seen = std::collections::HashSet::new();
        let mut all: Vec<Item> = Vec::new();
        let list: Vec<&str> = entries.collect();
        for e in list.into_iter().rev() {
            if seen.insert(e.to_string()) {
                all.push(Item {
                    label: e.lines().next().unwrap_or("").to_string(),
                    detail: if e.lines().count() > 1 {
                        format!("+{} lines", e.lines().count() - 1)
                    } else {
                        String::new()
                    },
                    value: e.to_string(),
                    takes_arg: false,
                });
            }
        }
        List::new(Kind::History, "history", all)
    }

    /// The provider picker's screen as a list: rows to pick from, a field to type in, or a
    /// wait for wizard.
    pub fn from_picker(view: &agent_core::provider_flow::View) -> List {
        use agent_core::provider_flow::Body;
        let mut l = match &view.body {
            Body::Rows { rows, sel } => {
                let items = rows
                    .iter()
                    .map(|r| Item {
                        label: r.label.clone(),
                        detail: match r.current {
                            true if r.detail.is_empty() => "current".to_string(),
                            true => format!("{} · current", r.detail),
                            false => r.detail.clone(),
                        },
                        value: r.label.clone(),
                        takes_arg: false,
                    })
                    .collect();
                let mut l = List::new(Kind::Providers, view.title, items);
                l.sel = *sel;
                l
            }
            Body::Field { text } => {
                let mut l = List::new(Kind::Field, "", Vec::new());
                l.query = text.clone();
                l
            }
            Body::Wait => {
                let mut l = List::new(Kind::Providers, view.title, Vec::new());
                l.loading = true;
                l
            }
        };
        l.note = view.note.clone();
        l
    }

    /// The user's messages this session, newest first, to rewind to. `value` is the turn.
    pub fn rewind(turns: &[String]) -> List {
        let all = turns
            .iter()
            .enumerate()
            .rev()
            .map(|(i, t)| Item {
                label: crate::text::clean(t.lines().next().unwrap_or("")),
                detail: if i + 1 == turns.len() {
                    "last".into()
                } else {
                    format!("{} back", turns.len() - i)
                },
                value: i.to_string(),
                takes_arg: false,
            })
            .collect();
        List::new(Kind::Rewind, "rewind", all)
    }

    /// Show what matches `q`, best first. An empty query keeps the original order.
    pub fn filter(&mut self, q: &str) {
        self.query = q.to_string();
        if q.is_empty() {
            self.shown = self
                .all
                .iter()
                .take(200)
                .map(|i| (i.clone(), Vec::new()))
                .collect();
        } else {
            // what was typed in full comes first, then names that start with it, then the
            // fuzzy rest: `/mode` and Enter runs /mode, never /model
            let ql = q.to_lowercase();
            let tier = |hay: &str| -> u8 {
                let h = hay.to_lowercase();
                if h == ql {
                    0
                } else if h.starts_with(&ql) {
                    1
                } else {
                    2
                }
            };
            let mut scored: Vec<(u8, i32, usize, Item, Vec<usize>)> = self
                .all
                .iter()
                .enumerate()
                .filter_map(|(n, i)| {
                    let hay = match self.kind {
                        Kind::Slash => &i.label[1..],
                        _ => &i.label,
                    };
                    tuikit::fuzzy::score(q, hay).map(|m| {
                        let idx = if self.kind == Kind::Slash {
                            m.indices.iter().map(|x| x + 1).collect()
                        } else {
                            m.indices
                        };
                        (tier(hay), m.score, n, i.clone(), idx)
                    })
                })
                .collect();
            scored.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
            self.shown = scored
                .into_iter()
                .take(200)
                .map(|(_, _, _, i, x)| (i, x))
                .collect();
            let there = |(i, _): &(Item, Vec<usize>)| i.value.eq_ignore_ascii_case(q);
            let unlisted = match self.kind {
                Kind::Slash if !self.shown.first().is_some_and(there) => {
                    agent_core::commands::unlisted(q)
                }
                _ => None,
            };
            if let Some(does) = unlisted {
                let item = Item {
                    label: format!("/{ql}"),
                    detail: does.to_string(),
                    value: ql,
                    takes_arg: false,
                };
                self.shown.insert(0, (item, (1..=q.len()).collect()));
            }
        }
        self.sel = self.sel.min(self.shown.len().saturating_sub(1));
        if !q.is_empty() {
            self.sel = 0;
        }
    }

    pub fn up(&mut self) {
        if !self.shown.is_empty() {
            self.sel = (self.sel + self.shown.len() - 1) % self.shown.len();
        }
    }

    pub fn first(&mut self) {
        self.sel = 0;
    }

    pub fn last(&mut self) {
        self.sel = self.shown.len().saturating_sub(1);
    }

    pub fn down(&mut self) {
        if !self.shown.is_empty() {
            self.sel = (self.sel + 1) % self.shown.len();
        }
    }

    pub fn selected(&self) -> Option<&Item> {
        self.shown.get(self.sel).map(|(i, _)| i)
    }

    /// The window of at most `rows` rows to draw, keeping the selection in view.
    pub fn window(&self, rows: usize) -> std::ops::Range<usize> {
        let n = self.shown.len();
        if n <= rows {
            return 0..n;
        }
        let start = self.sel.saturating_sub(rows - 1).min(n - rows);
        start..start + rows
    }
}

fn ago(secs: i64) -> String {
    let s = secs.max(0);
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", s / 60),
        3600..=86_399 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86_400),
    }
}

fn short_dir(d: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    match d.strip_prefix(&home) {
        Some(rest) if !home.is_empty() => format!("~{rest}"),
        _ => d.to_string(),
    }
}

/// The `@word` the cursor is in, as (byte offset of `@`, the word after it).
pub fn at_token(text: &str, cursor: usize) -> Option<(usize, &str)> {
    let before = &text[..cursor.min(text.len())];
    let start = before
        .rfind(|c: char| c.is_whitespace())
        .map_or(0, |i| i + 1);
    let word = &before[start..];
    let rest = word.strip_prefix('@')?;
    Some((start, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_required_argument_keeps_enter_from_running() {
        let cmd = |name: &str, hint: &str| SlashCommand {
            name: name.into(),
            input_hint: hint.into(),
            ..Default::default()
        };
        let cmds = [
            cmd("ui", "[name]"),
            cmd("btw", "<question>"),
            cmd("vim", ""),
        ];
        let l = List::slash(&cmds, &[]);
        let takes: Vec<bool> = l.all.iter().map(|i| i.takes_arg).collect();
        assert_eq!(takes, [false, true, false]);
    }

    #[test]
    fn home_and_end_go_to_the_ends_of_the_list() {
        let item = |v: &str| Item {
            label: v.into(),
            detail: String::new(),
            value: v.into(),
            takes_arg: false,
        };
        let mut l = List::new(
            Kind::Models,
            "models",
            vec![item("a"), item("b"), item("c")],
        );
        l.last();
        assert_eq!(l.selected().unwrap().value, "c");
        l.first();
        assert_eq!(l.selected().unwrap().value, "a");
    }

    #[test]
    fn slash_filters_by_name() {
        let cmds = vec![
            SlashCommand {
                name: "model".into(),
                description: "switch".into(),
                input_hint: "<m>".into(),
                ..Default::default()
            },
            SlashCommand {
                name: "compact".into(),
                description: "summarize".into(),
                input_hint: String::new(),
                ..Default::default()
            },
        ];
        let mut l = List::slash(&cmds, &[("quit", "leave")]);
        l.filter("comp");
        assert_eq!(l.selected().unwrap().value, "compact");
        l.filter("mod");
        assert!(l.selected().unwrap().takes_arg);
        // a name typed in full wins over a longer one it starts
        let cmds = vec![
            SlashCommand {
                name: "model".into(),
                description: String::new(),
                input_hint: String::new(),
                ..Default::default()
            },
            SlashCommand {
                name: "mode".into(),
                description: String::new(),
                input_hint: String::new(),
                ..Default::default()
            },
        ];
        let mut l = List::slash(&cmds, &[]);
        l.filter("mode");
        assert_eq!(l.selected().unwrap().value, "mode");
    }

    #[test]
    fn the_pickers_screens_become_lists() {
        use agent_core::provider_flow::{Body, Row, View};
        let view = |body, note: &str| View {
            title: "providers",
            note: note.into(),
            body,
            hint: "",
        };
        let row = |label: &str, detail: &str, current| Row {
            label: label.into(),
            detail: detail.into(),
            current,
        };
        let rows = Body::Rows {
            rows: vec![
                row("xai", "grok · signed out", false),
                row("claude", "", true),
            ],
            sel: 1,
        };
        let l = List::from_picker(&view(rows, "del again removes xai"));
        let seen: Vec<(&str, &str)> = l
            .all
            .iter()
            .map(|i| (i.label.as_str(), i.detail.as_str()))
            .collect();
        assert_eq!(seen, [("xai", "grok · signed out"), ("claude", "current")]);
        assert_eq!(
            (l.kind, l.sel, l.note.as_str()),
            (Kind::Providers, 1, "del again removes xai")
        );

        let field = List::from_picker(&view(
            Body::Field {
                text: "•••".into()
            },
            "OpenAI key",
        ));
        assert_eq!((field.kind, field.query.as_str()), (Kind::Field, "•••"));

        let wait = List::from_picker(&view(Body::Wait, "checking OpenAI…"));
        assert!(wait.loading && wait.note == "checking OpenAI…");
    }

    #[test]
    fn the_at_token_is_found_under_the_cursor() {
        assert_eq!(at_token("read @src/ma", 12), Some((5, "src/ma")));
        assert_eq!(at_token("email a@b", 9), None);
        assert_eq!(at_token("@", 1), Some((0, "")));
    }

    #[test]
    fn history_is_newest_first_without_repeats() {
        let l = List::history(["a", "b", "a"].into_iter());
        let v: Vec<&str> = l.shown.iter().map(|(i, _)| i.value.as_str()).collect();
        assert_eq!(v, ["a", "b"]);
    }

    #[test]
    fn the_window_follows_the_selection() {
        let mut l =
            List::history((0..20).map(|i| Box::leak(i.to_string().into_boxed_str()) as &str));
        for _ in 0..10 {
            l.down();
        }
        let w = l.window(ROWS);
        assert!(w.contains(&10) && w.len() == ROWS);
    }
}
