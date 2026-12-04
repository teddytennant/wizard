//! The provider picker as a state machine, so every look draws the same flow in its own
//! style: the configured providers (enter uses one, delete twice removes it), the add menu,
//! a field for what a row needs, and the check. A look turns its keys into [`Key`], feeds
//! wizard's events to [`Flow::intercept`], sends what [`Flow::next_send`] hands out as a
//! prompt that is not echoed, and draws [`Flow::view`]. Wizard does the checking and the
//! storing; the line with a key in it is sent to wizard and nowhere else.

use crate::providers::{self, Addable, Configured, Needs};
use crate::Event;
use std::collections::VecDeque;

/// The keys the picker answers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Enter,
    Esc,
    Delete,
    Backspace,
    Char(char),
}

/// A typed line that opens the picker instead of printing wizard's text list.
pub fn opens(text: &str) -> bool {
    matches!(
        text.split_whitespace().collect::<Vec<_>>().as_slice(),
        ["/provider" | "/providers"] | ["/provider" | "/providers", "list"]
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Url,
    Account,
    Key,
}

#[derive(Clone, Debug)]
struct Form {
    item: Addable,
    url: String,
    account: String,
    field: Field,
}

#[derive(Clone, Debug)]
enum Stage {
    /// Wizard's answer is on its way, under `note`.
    Loading,
    List(Vec<Configured>),
    Add(Vec<Addable>),
    Field(Form),
}

/// What wizard's next answer is for.
#[derive(Clone, Debug)]
enum Wait {
    List,
    Add,
    Check(Form),
    Use,
    Remove,
}

/// One row of what [`Flow::view`] draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub label: String,
    pub detail: String,
    pub current: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    /// Waiting on wizard.
    Wait,
    Rows {
        rows: Vec<Row>,
        sel: usize,
    },
    /// What is typed so far: dots when it is a key.
    Field {
        text: String,
    },
}

/// What a look draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub title: &'static str,
    /// A line above the body: what a field asks for, what a check waits on, what went wrong.
    pub note: String,
    pub body: Body,
    pub hint: &'static str,
}

#[derive(Debug)]
pub struct Flow {
    stage: Stage,
    sel: usize,
    text: String,
    note: String,
    wait: Option<Wait>,
    sent: bool,
    queue: VecDeque<(Wait, String)>,
    open: bool,
    said: Option<String>,
}

impl Default for Flow {
    fn default() -> Self {
        Self::new()
    }
}

impl Flow {
    /// The picker, asking wizard for the provider list.
    pub fn new() -> Flow {
        let mut flow = Flow {
            stage: Stage::Loading,
            sel: 0,
            text: String::new(),
            note: String::new(),
            wait: None,
            sent: false,
            queue: VecDeque::new(),
            open: true,
            said: None,
        };
        flow.ask(Wait::List, "/provider".into(), "");
        flow
    }

    fn ask(&mut self, wait: Wait, line: String, note: &str) {
        self.stage = Stage::Loading;
        self.note = note.to_string();
        self.queue.push_back((wait, line));
    }

    /// The screen is up. After Esc it is not, while the flow still swallows the end of a
    /// command that is with wizard.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Nothing left to draw or to swallow: the look drops the flow.
    pub fn is_done(&self) -> bool {
        !self.open && !self.sent && self.queue.is_empty()
    }

    /// What wizard said when a provider was switched or the flow could not go on, for the
    /// look to show as its own notice. Held until the command's turn has ended, so the look
    /// does not feed it back into the flow that is still swallowing that turn.
    pub fn take_said(&mut self) -> Option<String> {
        if self.sent {
            return None;
        }
        self.said.take()
    }

    /// The next command for wizard, a prompt that is not echoed. Only one is out at a time:
    /// the next goes when the turn of the last has ended.
    pub fn next_send(&mut self) -> Option<String> {
        if self.sent {
            return None;
        }
        let (wait, line) = self.queue.pop_front()?;
        self.wait = Some(wait);
        self.sent = true;
        Some(line)
    }

    /// A backend event. True when it was the flow's: the turn of its own command, and
    /// wizard's answer to it.
    pub fn intercept(&mut self, ev: &Event) -> bool {
        if !self.sent {
            return false;
        }
        match ev {
            Event::TurnStart => true,
            Event::Notice { text, .. } => {
                self.answer(text);
                true
            }
            Event::TurnEnd(_) => {
                self.sent = false;
                if self.wait.take().is_some() && self.open {
                    // no answer came: say so rather than wait for ever
                    self.stage = Stage::Loading;
                    self.note = "wizard did not answer".into();
                }
                true
            }
            _ => false,
        }
    }

    fn answer(&mut self, text: &str) {
        let Some(wait) = self.wait.take() else {
            return;
        };
        match wait {
            Wait::List => match providers::configured(text) {
                Some(rows) => {
                    self.sel = rows.iter().position(|r| r.current).unwrap_or(0);
                    self.note.clear();
                    self.stage = Stage::List(rows);
                }
                None => self.fail(text),
            },
            Wait::Add => match providers::add_menu(text) {
                Some(rows) => {
                    self.sel = 0;
                    self.note.clear();
                    self.stage = Stage::Add(rows);
                }
                None => self.fail(text),
            },
            Wait::Check(_) if providers::added(text) => {
                self.ask(Wait::List, "/provider".into(), "");
            }
            Wait::Check(mut form) => {
                let error = text.lines().next().unwrap_or("").trim_end_matches('.');
                let error = error.trim_end_matches(". Nothing was added").to_string();
                match form.item.needs {
                    Needs::Nothing => {
                        self.open = false;
                        self.said = Some(error);
                        return;
                    }
                    // a refused key is typed again; anything else was the URL
                    Needs::Url if !error.contains("rejected") => form.field = Field::Url,
                    _ => {}
                }
                self.field(form, &error);
            }
            Wait::Use => {
                self.open = false;
                self.said = Some(text.to_string());
            }
            Wait::Remove => self.ask(Wait::List, "/provider".into(), ""),
        }
    }

    /// Wizard answered with something the picker cannot read.
    fn fail(&mut self, text: &str) {
        self.open = false;
        self.said = Some(text.to_string());
    }

    fn field(&mut self, form: Form, error: &str) {
        let label = &form.item.label;
        let what = match (form.field, form.item.needs) {
            (Field::Url, _) => "the server's base URL, like http://127.0.0.1:8080/v1".to_string(),
            (Field::Account, _) => format!("{label} account id"),
            (Field::Key, Needs::Url) => "its key, or enter alone if it takes none".to_string(),
            (Field::Key, _) => format!("{label} key"),
        };
        self.note = match error {
            "" => what,
            error => format!("{error} · {what}"),
        };
        self.text.clear();
        self.stage = Stage::Field(form);
    }

    pub fn key(&mut self, key: Key) {
        if !self.open {
            return;
        }
        if key == Key::Esc {
            return self.back();
        }
        match &self.stage {
            Stage::Loading => {}
            Stage::List(rows) => self.list_key(rows.clone(), key),
            Stage::Add(rows) => self.add_key(rows.clone(), key),
            Stage::Field(form) => self.field_key(form.clone(), key),
        }
    }

    /// Esc: one screen back, and out of the first.
    fn back(&mut self) {
        match &self.stage {
            Stage::Add(_) | Stage::Field(_) => {
                self.ask(Wait::List, "/provider".into(), "");
            }
            _ => self.open = false,
        }
    }

    fn step(&mut self, len: usize, key: Key) {
        match key {
            Key::Up if len > 0 => self.sel = (self.sel + len - 1) % len,
            Key::Down if len > 0 => self.sel = (self.sel + 1) % len,
            _ => {}
        }
    }

    fn list_key(&mut self, rows: Vec<Configured>, key: Key) {
        // the last row opens what can be added
        let len = rows.len() + 1;
        self.step(len, key);
        let Some(row) = rows.get(self.sel) else {
            if key == Key::Enter {
                self.ask(Wait::Add, "/provider add".into(), "");
            }
            return;
        };
        match key {
            Key::Enter => {
                let line = format!("/provider use {}", row.name);
                self.ask(Wait::Use, line, "");
            }
            Key::Delete => {
                let question = format!("del again removes {} · esc keeps it", row.name);
                if self.note == question {
                    let line = format!("/provider remove {}", row.name);
                    self.ask(Wait::Remove, line, "");
                } else {
                    self.note = question;
                }
            }
            Key::Up | Key::Down => self.note.clear(),
            _ => {}
        }
    }

    fn add_key(&mut self, rows: Vec<Addable>, key: Key) {
        self.step(rows.len(), key);
        let (Key::Enter, Some(item)) = (key, rows.get(self.sel)) else {
            return;
        };
        let field = match item.needs {
            Needs::Nothing => None,
            Needs::Key => Some(Field::Key),
            Needs::AccountAndKey => Some(Field::Account),
            Needs::Url => Some(Field::Url),
        };
        let form = Form {
            item: item.clone(),
            url: String::new(),
            account: String::new(),
            field: field.unwrap_or(Field::Key),
        };
        match field {
            Some(_) => self.field(form, ""),
            None => self.check(form, ""),
        }
    }

    fn field_key(&mut self, mut form: Form, key: Key) {
        match key {
            Key::Char(c) => self.text.push(c),
            Key::Backspace => {
                self.text.pop();
            }
            Key::Enter => {
                let typed = self.text.trim().to_string();
                let may_be_empty = form.field == Field::Key && form.item.needs == Needs::Url;
                // an empty answer is not one: the field stays
                if typed.is_empty() && !may_be_empty {
                    return;
                }
                match form.field {
                    Field::Url => form.url = typed,
                    Field::Account => form.account = typed,
                    Field::Key => return self.check(form, &typed),
                }
                form.field = Field::Key;
                self.field(form, "");
            }
            _ => {}
        }
    }

    /// Hand the provider to wizard, which asks it one thing before it stores anything.
    fn check(&mut self, form: Form, key: &str) {
        let line = providers::add_command(&form.item, &form.url, &form.account, key);
        let note = format!("checking {}…", form.item.label);
        self.ask(Wait::Check(form), line, &note);
    }

    /// Text typed or pasted into a field.
    pub fn paste(&mut self, text: &str) {
        if self.open && matches!(self.stage, Stage::Field(_)) {
            self.text.extend(text.chars().filter(|c| !c.is_control()));
        }
    }

    pub fn view(&self) -> View {
        let (title, hint, body) = match &self.stage {
            Stage::Loading => ("providers", "esc closes", Body::Wait),
            Stage::List(rows) => {
                let mut shown: Vec<Row> = rows
                    .iter()
                    .map(|r| Row {
                        label: r.name.clone(),
                        detail: format!("{} · {}", r.model, r.state),
                        current: r.current,
                    })
                    .collect();
                shown.push(Row {
                    label: "+ add a provider".into(),
                    detail: String::new(),
                    current: false,
                });
                (
                    "providers",
                    "enter uses · del removes · esc closes",
                    Body::Rows {
                        rows: shown,
                        sel: self.sel,
                    },
                )
            }
            Stage::Add(rows) => {
                let shown = rows
                    .iter()
                    .map(|r| Row {
                        label: r.label.clone(),
                        detail: match (r.found.as_str(), r.needs) {
                            ("", _) => needs_word(r.needs).to_string(),
                            (found, _) => found.to_string(),
                        },
                        current: false,
                    })
                    .collect();
                (
                    "add a provider",
                    "enter picks · esc goes back",
                    Body::Rows {
                        rows: shown,
                        sel: self.sel,
                    },
                )
            }
            Stage::Field(form) => {
                let text = match form.field {
                    Field::Key => "•".repeat(self.text.chars().count()),
                    _ => self.text.clone(),
                };
                (
                    "add a provider",
                    "enter sends · esc goes back",
                    Body::Field { text },
                )
            }
        };
        View {
            title,
            note: self.note.clone(),
            body,
            hint,
        }
    }
}

fn needs_word(needs: Needs) -> &'static str {
    match needs {
        Needs::Nothing => "nothing to type",
        Needs::Key => "needs a key",
        Needs::AccountAndKey => "needs an account id and a key",
        Needs::Url => "needs the server's URL",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NoticeLevel, StopReason};

    const LIST: &str = "configured providers:\n- xai (xaioauth) grok-4.7 @ https://api.x.ai/v1 · signed out: wizard --login xai\n- claude (anthropic) sonnet @ https://api.anthropic.com · ready (current)\n";
    const MENU: &str = "providers to add:\n- groq · Groq · nothing · $GROQ_API_KEY is set\n- openai · OpenAI · key\n- url · OpenAI-compatible server · url\n";

    /// Run the command the flow sent through wizard's turn: start, one notice, end.
    fn reply(flow: &mut Flow, text: &str) -> String {
        let line = flow.next_send().expect("a command to send");
        assert!(flow.intercept(&Event::TurnStart));
        assert!(flow.intercept(&Event::Notice {
            level: NoticeLevel::Info,
            text: text.into(),
        }));
        assert!(flow.intercept(&Event::TurnEnd(StopReason::EndTurn)));
        line
    }

    fn open(flow: &mut Flow) {
        assert_eq!(reply(flow, LIST), "/provider");
    }

    fn type_str(flow: &mut Flow, s: &str) {
        s.chars().for_each(|c| flow.key(Key::Char(c)));
    }

    fn rows(flow: &Flow) -> (Vec<String>, usize) {
        match flow.view().body {
            Body::Rows { rows, sel } => (rows.into_iter().map(|r| r.label).collect(), sel),
            other => panic!("not a list: {other:?}"),
        }
    }

    #[test]
    fn typed_provider_commands_open_the_picker_only_bare() {
        assert!(opens("/provider"));
        assert!(opens(" /providers "));
        assert!(opens("/provider list"));
        assert!(!opens("/provider use xai"));
        assert!(!opens("/provider add openai sk-key"));
        assert!(!opens("/providers remove x"));
    }

    #[test]
    fn the_list_opens_on_the_provider_in_use() {
        let mut flow = Flow::new();
        assert_eq!(flow.view().body, Body::Wait);
        open(&mut flow);
        let (labels, sel) = rows(&flow);
        assert_eq!(labels, ["xai", "claude", "+ add a provider"]);
        assert_eq!(sel, 1);
    }

    #[test]
    fn enter_on_a_provider_uses_it_and_closes() {
        let mut flow = Flow::new();
        open(&mut flow);
        flow.key(Key::Up);
        flow.key(Key::Enter);
        assert_eq!(reply(&mut flow, "switched to xai"), "/provider use xai");
        assert!(!flow.is_open() && flow.is_done());
        assert_eq!(flow.take_said().as_deref(), Some("switched to xai"));
    }

    #[test]
    fn delete_asks_once_then_removes_and_the_list_comes_back() {
        let mut flow = Flow::new();
        open(&mut flow);
        flow.key(Key::Delete);
        assert!(flow.next_send().is_none(), "the first del only asks");
        assert!(flow.view().note.contains("removes claude"));
        flow.key(Key::Delete);
        assert_eq!(
            reply(&mut flow, "removed claude"),
            "/provider remove claude"
        );
        let after = "configured providers:\n- xai (xaioauth) grok-4.7 @ x · ready (current)";
        assert_eq!(reply(&mut flow, after), "/provider");
        assert_eq!(rows(&flow).0, ["xai", "+ add a provider"]);
    }

    #[test]
    fn a_key_is_added_through_the_menu_and_masked_while_typed() {
        let mut flow = Flow::new();
        open(&mut flow);
        flow.key(Key::Down);
        flow.key(Key::Enter);
        assert_eq!(reply(&mut flow, MENU), "/provider add");
        flow.key(Key::Down);
        flow.key(Key::Enter);
        assert!(flow.view().note.contains("OpenAI key"));
        type_str(&mut flow, "sk-secret");
        assert_eq!(
            flow.view().body,
            Body::Field {
                text: "•".repeat(9)
            }
        );
        flow.key(Key::Enter);
        assert_eq!(
            reply(&mut flow, "added openai\n\nswitched to model openai/gpt-x"),
            "/provider add openai sk-secret"
        );
        let after = "configured providers:\n- openai (openai) gpt-x @ x · ready (current)";
        assert_eq!(reply(&mut flow, after), "/provider");
        assert_eq!(rows(&flow).0, ["openai", "+ add a provider"]);
    }

    #[test]
    fn a_refused_key_asks_again_under_wizards_words() {
        let mut flow = Flow::new();
        open(&mut flow);
        flow.key(Key::Down);
        flow.key(Key::Enter);
        reply(&mut flow, MENU);
        flow.key(Key::Down);
        flow.key(Key::Enter);
        type_str(&mut flow, "bad");
        flow.key(Key::Enter);
        reply(
            &mut flow,
            "api.openai.com rejected that key (401). Nothing was added.",
        );
        let view = flow.view();
        assert!(view
            .note
            .starts_with("api.openai.com rejected that key (401) · OpenAI key"));
        assert_eq!(
            view.body,
            Body::Field {
                text: String::new()
            }
        );
    }

    #[test]
    fn a_server_asks_its_url_first_and_may_take_no_key() {
        let mut flow = Flow::new();
        open(&mut flow);
        flow.key(Key::Down);
        flow.key(Key::Enter);
        reply(&mut flow, MENU);
        flow.key(Key::Up);
        flow.key(Key::Enter);
        flow.key(Key::Enter);
        assert!(flow.view().note.contains("base URL"), "an empty URL stays");
        type_str(&mut flow, "http://127.0.0.1:8080/v1");
        flow.key(Key::Enter);
        assert!(flow.view().note.contains("enter alone"));
        flow.key(Key::Enter);
        assert_eq!(
            flow.next_send().as_deref(),
            Some("/provider add http://127.0.0.1:8080/v1")
        );
    }

    #[test]
    fn a_provider_that_needs_nothing_is_added_at_once() {
        let mut flow = Flow::new();
        open(&mut flow);
        flow.key(Key::Down);
        flow.key(Key::Enter);
        reply(&mut flow, MENU);
        flow.key(Key::Enter);
        assert_eq!(flow.next_send().as_deref(), Some("/provider add groq"));
    }

    #[test]
    fn esc_goes_back_one_screen_then_closes() {
        let mut flow = Flow::new();
        open(&mut flow);
        flow.key(Key::Down);
        flow.key(Key::Enter);
        reply(&mut flow, MENU);
        flow.key(Key::Esc);
        assert_eq!(reply(&mut flow, LIST), "/provider");
        flow.key(Key::Esc);
        assert!(!flow.is_open() && flow.is_done());
    }

    #[test]
    fn esc_while_loading_still_swallows_the_commands_turn() {
        let mut flow = Flow::new();
        assert_eq!(flow.next_send().as_deref(), Some("/provider"));
        flow.key(Key::Esc);
        assert!(!flow.is_done());
        assert!(flow.intercept(&Event::Notice {
            level: NoticeLevel::Info,
            text: LIST.into()
        }));
        assert!(flow.intercept(&Event::TurnEnd(StopReason::EndTurn)));
        assert!(flow.is_done());
        assert!(
            !flow.intercept(&Event::TurnStart),
            "later turns are the look's"
        );
    }
}
