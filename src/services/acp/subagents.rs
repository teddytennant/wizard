//! Subagent runs, as rows a client can draw.
//!
//! ACP has no shape for a subagent, so the rows go out as an extension
//! notification, [`METHOD`], and only to a client that asked for it with
//! `"_meta": {"wizard": {"subagents": true}}` in `initialize`. Every
//! notification carries all of the session's rows, so a client keeps the
//! newest one and nothing else:
//!
//! ```json
//! {"sessionId": "…", "subagents": [{"run": 7, "name": "worker", "task": "…",
//!   "background": true, "activity": "execute: cargo test", "started": 1796000000,
//!   "ended": null, "failed": null}]}
//! ```
//!
//! `started` and `ended` are Unix seconds. A row that has `ended` stays for
//! [`KEEP_ENDED_SECS`], so the client can say that it finished and how.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Value, json};

use crate::agent::AgentEvent;
use crate::tools::subagent_tasks::SubagentTaskRegistry;

pub(super) const METHOD: &str = "_wizard/subagents";

/// How long a finished row is kept once another run starts.
const KEEP_ENDED_SECS: u64 = 10;

/// What a row says between tool calls.
const THINKING: &str = "thinking";

#[derive(Clone, Debug, PartialEq, Serialize)]
struct Row {
    run: u64,
    /// The background registry's id, to tell whether a detached run is alive.
    #[serde(skip)]
    bg: Option<u32>,
    name: String,
    task: String,
    background: bool,
    /// The tool it is running, or [`THINKING`].
    activity: String,
    /// Last few completed tools, oldest first.
    recent: Vec<String>,
    started: u64,
    ended: Option<u64>,
    /// Why it did not finish its task, when it did not.
    failed: Option<String>,
}

/// One session's rows. Shared by the turns of a session, because a background
/// run outlives the turn that started it.
#[derive(Default)]
pub(super) struct Board(Mutex<Vec<Row>>);

impl Board {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Row>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Fold one event in. The rows to send, when it changed any.
    pub(super) fn apply(&self, event: &AgentEvent) -> Option<Value> {
        let now = now();
        let mut rows = self.lock();
        let before = rows.clone();
        match event {
            AgentEvent::SubagentRunStarted {
                run,
                bg,
                name,
                task,
            } => {
                rows.retain(|row| row.ended.is_none_or(|at| at + KEEP_ENDED_SECS > now));
                rows.push(Row {
                    run: *run,
                    bg: *bg,
                    name: name.clone(),
                    task: task.lines().next().unwrap_or_default().to_string(),
                    background: bg.is_some(),
                    activity: THINKING.to_string(),
                    recent: Vec::new(),
                    started: now,
                    ended: None,
                    failed: None,
                });
            }
            AgentEvent::SubagentRunToolStarted { run, name, args } => {
                if let Some(row) = rows.iter_mut().find(|row| row.run == *run) {
                    row.activity = super::tool_title(name, args);
                }
            }
            AgentEvent::SubagentRunToolFinished { run, .. } => {
                if let Some(row) = rows.iter_mut().find(|row| row.run == *run)
                    && row.activity != THINKING
                {
                    if row.recent.len() == 3 {
                        row.recent.remove(0);
                    }
                    row.recent.push(super::truncate(&row.activity, 256));
                    row.activity = THINKING.to_string();
                }
            }
            AgentEvent::SubagentRunDone {
                run,
                completed,
                error,
                ..
            } => {
                if let Some(row) = rows.iter_mut().find(|row| row.run == *run) {
                    row.ended = Some(now);
                    row.failed = match error {
                        Some(error) => Some(error.clone()),
                        None if *completed => None,
                        None => Some("hit its step budget".to_string()),
                    };
                }
            }
            _ => {}
        }
        (*rows != before).then(|| json!(*rows))
    }

    /// Close every row whose run cannot still be going: called when no turn
    /// runs, so only a background run the registry still holds is alive. A run
    /// that was killed, or that died with a rebuilt agent, never said it was
    /// done. The rows to send, when any changed.
    pub(super) fn settle(&self, live: &SubagentTaskRegistry) -> Option<Value> {
        let now = now();
        let mut rows = self.lock();
        let before = rows.clone();
        for row in rows.iter_mut().filter(|row| row.ended.is_none()) {
            let alive = row
                .bg
                .and_then(|id| live.get(id))
                .is_some_and(|run| run.result.is_none());
            if !alive {
                row.ended = Some(now);
                row.failed = Some("stopped".to_string());
            }
        }
        (*rows != before).then(|| json!(*rows))
    }

    pub(super) fn running(&self) -> bool {
        self.lock().iter().any(|row| row.ended.is_none())
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(run: u64, bg: Option<u32>, name: &str) -> AgentEvent {
        AgentEvent::SubagentRunStarted {
            run,
            bg,
            name: name.to_string(),
            task: "look into it\nwith care".to_string(),
        }
    }

    fn done(run: u64, completed: bool, error: Option<&str>) -> AgentEvent {
        AgentEvent::SubagentRunDone {
            run,
            completed,
            output: "report".to_string(),
            steps_used: 2,
            error: error.map(str::to_string),
        }
    }

    #[test]
    fn several_runs_at_once_each_keep_their_own_row() {
        let board = Board::default();
        board.apply(&started(1, None, "worker"));
        board.apply(&started(2, Some(1), "reviewer"));
        let rows = board
            .apply(&AgentEvent::SubagentRunToolStarted {
                run: 2,
                name: "execute".to_string(),
                args: json!({ "command": "cargo test" }),
            })
            .expect("a tool start changes the row");
        assert_eq!(rows[0]["name"], "worker");
        assert_eq!(rows[0]["activity"], THINKING);
        assert_eq!(rows[0]["background"], false);
        assert_eq!(rows[0]["task"], "look into it");
        assert_eq!(rows[1]["name"], "reviewer");
        assert_eq!(rows[1]["background"], true);
        assert!(rows[1]["activity"].as_str().unwrap().contains("cargo test"));

        let rows = board
            .apply(&AgentEvent::SubagentRunToolFinished {
                run: 2,
                name: "execute".to_string(),
                output: crate::tools::ToolOutput::ok(""),
            })
            .unwrap();
        assert_eq!(rows[1]["recent"][0], "execute: cargo test");
        assert_eq!(rows[1]["activity"], THINKING);
        let rows = board.apply(&done(1, true, None)).unwrap();
        assert!(rows[0]["ended"].is_u64());
        assert!(rows[0]["failed"].is_null());
        assert!(rows[1]["ended"].is_null(), "the other run is still going");
        assert!(board.running());
    }

    #[test]
    fn a_failed_run_and_a_spent_budget_say_why() {
        let board = Board::default();
        board.apply(&started(1, None, "worker"));
        board.apply(&started(2, None, "worker"));
        board.apply(&done(1, false, Some("401 Unauthorized")));
        let rows = board.apply(&done(2, false, None)).unwrap();
        assert_eq!(rows[0]["failed"], "401 Unauthorized");
        assert_eq!(rows[1]["failed"], "hit its step budget");
        assert!(!board.running());
    }

    #[test]
    fn an_event_that_changes_no_row_sends_nothing() {
        let board = Board::default();
        board.apply(&started(1, None, "worker"));
        let text = AgentEvent::SubagentRunText {
            run: 1,
            text: "looking".to_string(),
        };
        assert_eq!(board.apply(&text), None);
        assert_eq!(board.apply(&AgentEvent::TextDelta("hi".to_string())), None);
        assert_eq!(board.apply(&done(9, true, None)), None, "an unknown run");
    }

    #[tokio::test]
    async fn settling_closes_what_cannot_still_be_running() {
        let registry = std::sync::Arc::new(SubagentTaskRegistry::new());
        let alive = registry.reserve("worker", "slow");
        let killed = registry.reserve("worker", "doomed");
        registry.kill(killed);

        let board = Board::default();
        board.apply(&started(1, None, "worker"));
        board.apply(&started(2, Some(alive), "worker"));
        board.apply(&started(3, Some(killed), "worker"));
        let rows = board.settle(&registry).expect("two rows close");
        assert_eq!(
            rows[0]["failed"], "stopped",
            "a foreground run ends with its turn"
        );
        assert!(rows[1]["ended"].is_null(), "the live background run stays");
        assert_eq!(rows[2]["failed"], "stopped");
        assert_eq!(board.settle(&registry), None, "nothing left to close");

        // A rebuilt agent brings an empty registry: its old runs died with it.
        assert!(board.settle(&SubagentTaskRegistry::new()).is_some());
        assert!(!board.running());
    }
}
