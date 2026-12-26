//! Background work a session started and never heard the end of. The process that ran it has
//! quit, so it is over, and the model, which was told it would be notified, has to hear that.
//!
//! Read off the saved transcript: what the tools that start background work answer, and the
//! notes and results that report one ended. Ids start at 1 again in every process, so the
//! history is read in order.

use std::collections::HashSet;

use anyhow::Result;

use crate::agent::session::Session;
use crate::llm::{ChatMessage, ContentBlock, Role};
use crate::tools::shell::moved_to_background;

/// What a replayed call that was ended this way says in place of "you will be notified".
pub const ENDED: &str = "ended when Wizard quit";

/// First line of the note.
const ELSEWHERE: &str = "This session is also open in another Wizard, and these are still running \
                         there. They cannot be read or stopped from here, and how they end is \
                         reported there:";

/// First line of the note.
const NOTE: &str = "Wizard quit while these were running. They have ended and you will not be \
                    notified:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Task,
    Subagent,
}

impl Kind {
    fn noun(self) -> &'static str {
        match self {
            Kind::Task => "background task",
            Kind::Subagent => "background subagent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Started {
    kind: Kind,
    id: u32,
    what: String,
    /// The tool call that started it, or [`shell_call`] for a `!` command.
    call: String,
}

#[derive(Default)]
struct Scan {
    open: Vec<Started>,
    /// Calls whose work a note says ended with Wizard.
    quit: HashSet<String>,
    /// All of `open` was said to be running in another Wizard.
    elsewhere: bool,
}

impl Scan {
    fn start(&mut self, kind: Kind, id: u32, what: &str, call: &str) {
        // the same id again is a new process's: the old one is gone either way
        self.end(kind, id);
        let line = what.lines().next().unwrap_or_default();
        let what = match line.char_indices().nth(80) {
            Some((cut, _)) => format!("{}...", &line[..cut]),
            None => line.to_string(),
        };
        self.elsewhere = false;
        self.open.push(Started {
            kind,
            id,
            what,
            call: call.to_string(),
        });
    }

    fn end(&mut self, kind: Kind, id: u32) -> Option<Started> {
        let at = self
            .open
            .iter()
            .position(|started| started.kind == kind && started.id == id)?;
        Some(self.open.remove(at))
    }

    fn note(&mut self, text: &str) {
        let mut lines = text.lines();
        let first = lines.next().unwrap_or_default();
        if first == NOTE {
            for line in lines {
                for kind in [Kind::Task, Kind::Subagent] {
                    if let Some(id) = numbered(line, &format!("[{} #", kind.noun()))
                        && let Some(started) = self.end(kind, id)
                    {
                        self.quit.insert(started.call);
                    }
                }
            }
        } else if first == ELSEWHERE {
            self.elsewhere = true;
        } else if let Some(id) = numbered(first, "[background task #") {
            self.end(Kind::Task, id);
        } else if let Some(id) =
            numbered(first, "[background subagent #").or_else(|| numbered(first, "[fork #"))
        {
            self.end(Kind::Subagent, id);
        }
    }

    fn result(&mut self, name: &str, content: &str, call: &str, args: &serde_json::Value) {
        let arg = |key: &str| args.get(key).and_then(serde_json::Value::as_str);
        match name {
            "execute" | "Bash" => {
                let id = numbered(content, "Background task #")
                    .filter(|_| content.contains(" started. You will be notified"))
                    .or_else(|| moved_to_background(content));
                if let Some(id) = id {
                    let what = arg("command").unwrap_or_default();
                    self.start(Kind::Task, id, what, call);
                }
            }
            "Monitor" => {
                if let Some(id) = numbered(content, "Monitor #") {
                    let what = arg("command").unwrap_or_default();
                    self.start(Kind::Task, id, what, call);
                }
            }
            "workflow" | "Workflow" => {
                if let Some(id) = numbered(content, "Workflow launched in background. Task ID: ") {
                    self.start(Kind::Task, id, "workflow", call);
                }
            }
            "spawn_subagent" | "Agent" | "Task" => {
                let first = content.lines().next().unwrap_or_default();
                let id = if first.starts_with("Delegated to subagent '")
                    && content.contains("\nRunning in the background.")
                {
                    after(first, "' (#")
                } else {
                    after(first, "moved to the background as #")
                        .or_else(|| after(first, "to the background (ctrl+b) as #"))
                };
                if let Some(id) = id {
                    let what = arg("task").or_else(|| arg("prompt")).unwrap_or_default();
                    self.start(Kind::Subagent, id, what, call);
                }
            }
            "task_output" | "TaskOutput" => {
                let first = content.lines().next().unwrap_or_default();
                if let Some(id) = numbered(first, "Background task #")
                    && !first.ends_with("[running]")
                {
                    self.end(Kind::Task, id);
                }
            }
            "task_kill" => {
                let said = content.strip_prefix("Error: ").unwrap_or(content);
                let id = numbered(said, "kill signal sent to background task #").or_else(|| {
                    numbered(said, "background task #")
                        .filter(|_| said.contains(" already finished"))
                });
                if let Some(id) = id {
                    self.end(Kind::Task, id);
                }
            }
            "TaskStop" => {
                if let Some(id) = numbered(content, "Successfully stopped task: ") {
                    self.end(Kind::Task, id);
                } else if let Some(id) = numbered(content, "Successfully stopped task: agent:") {
                    self.end(Kind::Subagent, id);
                }
            }
            "subagent_status" => {
                // one run, or one line for each
                for line in content.lines() {
                    let line = line.strip_prefix("Background subagent ").unwrap_or(line);
                    if let Some(id) = numbered(line, "#")
                        && line.contains("' [")
                        && !line.contains("' [running]")
                    {
                        self.end(Kind::Subagent, id);
                    }
                }
            }
            "subagent_kill" => {
                if let Some(id) = numbered(content, "background subagent #") {
                    self.end(Kind::Subagent, id);
                }
            }
            _ => {}
        }
    }
}

/// The number right after `prefix` at the start of `text`.
fn numbered(text: &str, prefix: &str) -> Option<u32> {
    let rest = text.strip_prefix(prefix)?;
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// The number right after the first `marker` in `text`.
fn after(text: &str, marker: &str) -> Option<u32> {
    let at = text.find(marker)?;
    numbered(&text[at..], marker)
}

fn scan(history: &[ChatMessage]) -> Scan {
    let mut scan = Scan::default();
    let mut args = std::collections::HashMap::new();
    let mut records = 0;
    for message in history {
        match message.role {
            Role::System => scan.note(&message.text()),
            Role::User => {
                let text = message.text();
                if let Some((command, output)) = crate::agent::parse_bash_record(&text) {
                    if let Some(id) = moved_to_background(output) {
                        scan.start(Kind::Task, id, command, &shell_call(records));
                    }
                    records += 1;
                }
            }
            Role::Assistant => {
                for block in &message.content {
                    if let ContentBlock::ToolUse(call) = block {
                        args.insert(call.id.as_str(), &call.function.arguments);
                    }
                }
            }
            Role::Tool => {
                for block in &message.content {
                    if let ContentBlock::ToolResult(result) = block {
                        let call = result.tool_use_id.as_str();
                        let none = serde_json::Value::Null;
                        let args = args.get(call).copied().unwrap_or(&none);
                        scan.result(&result.name, &result.content, call, args);
                    }
                }
            }
        }
    }
    scan
}

/// Tell `session`, which this process is about to open, that what it left in the background has
/// ended, or that it runs on in the other Wizard that has the session open.
/// Once: the note is what the next look at the history goes by.
pub fn close(session: &Session) -> Result<()> {
    let found = scan(&session.load_full_history()?);
    if found.open.is_empty() {
        return Ok(());
    }
    let (first, state) = match session.open_elsewhere() {
        true if found.elsewhere => return Ok(()),
        true => (ELSEWHERE, "running in another Wizard"),
        false => (NOTE, ENDED),
    };
    let mut note = first.to_string();
    for started in found.open {
        note.push_str(&format!(
            "\n[{} #{} {state}] {}",
            started.kind.noun(),
            started.id,
            started.what
        ));
    }
    session.append_system_note(&ChatMessage::system(note))
}

/// What [`ended_calls`] calls the `n`th `!` command of the history, which has no
/// call of its own.
pub fn shell_call(n: usize) -> String {
    format!("shell-{n}")
}

/// The calls in `history` whose background work ended because Wizard quit.
pub fn ended_calls(history: &[ChatMessage]) -> HashSet<String> {
    scan(history).quit
}

/// What a surface replays for one of [`ended_calls`]: the output without the promise of a
/// notification, saying how it ended on its last line, which is what the looks read.
pub fn ended_output(output: &str) -> String {
    let (above, last) = output.rsplit_once('\n').unwrap_or(("", output));
    let kept = if output.starts_with("Delegated to subagent ") {
        output.lines().next().unwrap_or_default()
    } else if last.starts_with('[') {
        // a command moved to the background: what it had printed by then
        above
    } else {
        // nothing but the promise; not in its words, which the looks say as "running"
        "started in the background"
    };
    match kept.trim_end() {
        "" => ENDED.to_string(),
        kept => format!("{kept}\n{ENDED}"),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::llm::ToolCall;

    fn call(id: &str, name: &str, args: Value, result: &str) -> [ChatMessage; 2] {
        let mut call = ToolCall::new(name, args);
        call.id = id.to_string();
        [
            ChatMessage::assistant_turn("", Vec::new(), vec![call]),
            ChatMessage::tool_result(id, name, result),
        ]
    }

    fn started(id: u32) -> String {
        format!(
            "Background task #{id} started. You will be notified when it finishes; \
             task_output({id}, wait=true) blocks until it does, task_kill({id}) stops it."
        )
    }

    fn session() -> (std::path::PathBuf, Session) {
        let dir = std::env::temp_dir().join(format!(
            "wizard-left-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let session = Session::create(&dir).expect("session");
        (dir, session)
    }

    #[test]
    fn what_never_reported_back_is_told_once_and_what_did_is_not() {
        let (dir, session) = session();
        let mut history = Vec::new();
        history.extend(call(
            "a",
            "execute",
            json!({"command": "make one"}),
            &started(1),
        ));
        history.extend(call(
            "b",
            "execute",
            json!({"command": "make two"}),
            &started(2),
        ));
        history.extend(call(
            "c",
            "Bash",
            json!({"command": "make three"}),
            &started(3),
        ));
        history.extend(call(
            "d",
            "execute",
            json!({"command": "make four"}),
            &started(4),
        ));
        history.push(ChatMessage::system(
            "[background task #1 finished (exit 0)] make one",
        ));
        history.extend(call(
            "e",
            "task_output",
            json!({"id": 3}),
            "Background task #3 [exit 0]\nok",
        ));
        history.extend(call(
            "f",
            "task_kill",
            json!({"id": 4}),
            "kill signal sent to background task #4",
        ));
        history.extend(call(
            "g",
            "spawn_subagent",
            json!({"task": "read the docs"}),
            "Delegated to subagent 'worker' (#1): read the docs.\nRunning in the background. \
             Its report is added to your context when it finishes.",
        ));
        for message in &history {
            match message.role {
                Role::System => session.append_system_note(message),
                _ => session.append(message),
            }
            .expect("append");
        }

        close(&session).expect("close");
        close(&session).expect("close again");

        let history = session.load_full_history().expect("history");
        let notes: Vec<String> = history
            .iter()
            .filter(|m| m.role == Role::System && m.text().starts_with(NOTE))
            .map(ChatMessage::text)
            .collect();
        assert_eq!(notes.len(), 1, "{notes:?}");
        let lines: Vec<&str> = notes[0].lines().skip(1).collect();
        assert_eq!(
            lines,
            [
                "[background task #2 ended when Wizard quit] make two",
                "[background subagent #1 ended when Wizard quit] read the docs",
            ]
        );
        let ended = ended_calls(&history);
        assert_eq!(ended, ["b", "g"].map(String::from).into());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_replayed_call_says_how_it_ended() {
        assert_eq!(
            ended_output(&started(1)),
            "started in the background\nended when Wizard quit"
        );
        let moved = "building\n[still running after 120s; moved to background task #2. Output \
                     above is what it had produced by then. task_kill(2) stops it.]";
        assert_eq!(ended_output(moved), "building\nended when Wizard quit");
    }
}
