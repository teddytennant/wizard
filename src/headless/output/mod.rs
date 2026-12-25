//! Headless output sinks: how a sovereign (`-p`) run reports its events.
//!
//! The agent loop emits [`AgentEvent`]s; [`crate::headless::run`] forwards
//! them to one
//! [`EventSink`] selected by `--output-format`:
//!
//! - `text` (default), stdout is the model's answer, once, when the run ends,
//!   the way `claude -p` prints it. Everything else (banner, tool one-liners,
//!   what the model said between tool calls, status, a spinner on terminals)
//!   goes to stderr as it happens.
//! - `json`, silent until the run ends, then one JSON object: Claude Code's
//!   `result` keys plus Wizard's steps, usage, and tool calls.
//! - `stream-json`, one JSON object per line as events arrive, in Claude
//!   Code's message shapes, closed by the `result` object. See
//!   [`crate::claude::stream`].
//!
//! The run outcome also becomes the process exit code (see [`exit_code`]),
//! so scripts can branch on *why* a run ended without parsing output.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::json;

use crate::agent::images::ImageRef;
use crate::agent::{AgentEvent, DoneReason, ImageSource, PlanVerdict};
use crate::platform::progress::TurnSpinner;

pub use crate::cli::OutputFormat;

pub use crate::platform::stdio::{eprint_line, eprint_str, print_str};

/// One line per image announced by [`AgentEvent::Images`]: what produced it and
/// where it was written. A headless run has no canvas, so the path is the
/// deliverable, it is printed, not the pixels.
fn image_lines(source: &ImageSource, images: &[ImageRef]) -> Vec<String> {
    images
        .iter()
        .map(|image| {
            let from = match source.tool() {
                Some(tool) => format!("image from `{tool}`"),
                None => "image".to_string(),
            };
            format!(
                "⏺ {from}: {} ({}, {} KB)",
                image.path.display(),
                image.mime,
                image.bytes.div_ceil(1024)
            )
        })
        .collect()
}

/// The `stream-json` frame for announced images. `run` is set when they came
/// from inside a subagent run.
pub(super) fn image_json(
    run: Option<u64>,
    source: &ImageSource,
    images: &[ImageRef],
) -> serde_json::Value {
    json!({
        "type": "images",
        "run": run,
        "source": source.as_str(),
        "tool": source.tool(),
        "images": images,
    })
}

pub use crate::agent::{exit_code, reason_str};

/// Consumes the agent-event stream of one headless run.
///
/// `event` is called for every [`AgentEvent`] in order; `finish` exactly once
/// after the run loop ends (and only for runs that did not hard-error), with
/// the final outcome. Implementations own their output destination and must
/// leave stdout flushed when `finish` returns.
pub trait EventSink: Send {
    /// Called once before the first event, so a stream can open with its
    /// init line even if the run produces no events before it fails.
    fn start(&mut self) {}
    fn event(&mut self, event: AgentEvent);
    fn finish(&mut self, reason: DoneReason);
    /// The run died of `error`. Close the output the way this format closes a
    /// failed run; `false` when nothing has said so yet and the caller must.
    fn fail(&mut self, error: &str) -> bool;
    /// Add a field to the closing `result` object (the structured sinks;
    /// the text sink has nowhere to put it).
    fn annotate(&mut self, _key: &str, _value: serde_json::Value) {}
    /// Whether `--max-budget-usd` stopped the run.
    fn budget_exceeded(&self) -> bool {
        false
    }
}

/// Wraps a sink that does not count cost itself (the text sink) so
/// `--max-budget-usd` still stops the run.
pub struct BudgetSink {
    inner: Box<dyn EventSink>,
    meter: crate::claude::stream::meter::Meter,
}

impl BudgetSink {
    pub fn new(inner: Box<dyn EventSink>, meter: crate::claude::stream::meter::Meter) -> Self {
        Self { inner, meter }
    }
}

impl EventSink for BudgetSink {
    fn start(&mut self) {
        self.inner.start();
    }

    fn event(&mut self, event: AgentEvent) {
        if let Some((tokens, billed_by)) = crate::claude::stream::meter::usage(&event) {
            self.meter.add(tokens, billed_by);
        }
        self.inner.event(event);
    }

    fn finish(&mut self, reason: DoneReason) {
        self.inner.finish(reason);
    }

    fn fail(&mut self, error: &str) -> bool {
        self.inner.fail(error)
    }

    fn annotate(&mut self, key: &str, value: serde_json::Value) {
        self.inner.annotate(key, value);
    }

    fn budget_exceeded(&self) -> bool {
        self.meter.exceeded()
    }
}

// ---------------------------------------------------------------------------
// text
// ---------------------------------------------------------------------------

/// The default printer. stdout gets the model's answer and nothing else, so
/// `answer=$(wizard -p "...")` and `wizard -p "..." > out.txt` hold exactly
/// what `claude -p` would hold. Progress goes to stderr as it happens, but
/// only when asked for (`--verbose`) or when nobody is at the other end of a
/// one-shot answer (a loop, a mission, a deadline): tool one-liners, what the
/// model said before a tool call, reasoning, turn and run status. A plain
/// `wizard -p` leaves stderr to errors and warnings, as `claude -p` and `pi -p`
/// do. It auto-approves plans and shares the run's busy spinner so lines never
/// tear it.
///
/// The answer is the text of the last model reply, held back until the run
/// ends because nothing before that says it is the last. A reply followed by a
/// tool call or by another reply (the loop asked again, a review sent the run
/// back, the next cycle) was narration, and is written to stderr at that point instead. A reply that a
/// retry throws away is dropped, so it can neither be printed twice nor reach
/// stdout half-finished.
pub struct TextSink {
    spinner: Arc<TurnSpinner>,
    prompt_tokens: u64,
    completion_tokens: u64,
    /// Run id -> subagent name, so a subagent's tool calls can still be
    /// printed as `<name> ▸ <tool>`. The TUI routes these into the run's pane
    /// instead; headless has no rail, so it keeps the inline log.
    subagents: HashMap<u64, String>,
    /// The model reply in flight, or the last one of a finished turn.
    reply: String,
    /// `reply` is complete, so it is the answer unless something new starts
    /// before the run ends.
    reply_over: bool,
    /// How that turn ended. Said only if another follows it; the last one is
    /// said once, by `finish`.
    ended: Option<DoneReason>,
    /// Reasoning was written to stderr and its last line is still open.
    mid_line: bool,
    /// The tool call in flight was refused by policy, not run.
    denied: bool,
    /// Progress goes to stderr; without it only errors and warnings do.
    progress: bool,
    /// The last error, so the run's own is not printed again.
    last_error: Option<String>,
    /// An error that arrived while a reply was still held. The reply goes
    /// first when the run ends here, the error first when it goes on.
    held_error: Option<String>,
}

impl TextSink {
    pub fn new(spinner: Arc<TurnSpinner>, progress: bool) -> Self {
        Self {
            progress,
            spinner,
            prompt_tokens: 0,
            completion_tokens: 0,
            subagents: HashMap::new(),
            reply: String::new(),
            reply_over: false,
            ended: None,
            mid_line: false,
            denied: false,
            last_error: None,
            held_error: None,
        }
    }

    fn say_held_error(&mut self) {
        if let Some(message) = self.held_error.take() {
            eprint_line(&error_line(&message));
        }
    }

    /// Name of the subagent driving `run`. Falls back to `"subagent"` if the
    /// start event was missed (it never should be, it is emitted before the
    /// run can produce anything).
    fn subagent_name(&self, run: u64) -> &str {
        self.subagents
            .get(&run)
            .map(String::as_str)
            .unwrap_or("subagent")
    }

    /// The model is about to say or do something new. A reply held over after
    /// it was complete was not the last word after all.
    fn model_active(&mut self) {
        if std::mem::take(&mut self.reply_over) {
            self.narrate();
        }
        if let Some(reason) = self.ended.take() {
            self.note(&format!("[{}]", reason.ending()));
        }
    }

    /// One line of progress.
    fn note(&self, line: &str) {
        if self.progress {
            self.spinner.println(line);
        }
    }

    /// Move the held reply to stderr, where progress goes.
    fn narrate(&mut self) {
        let text = std::mem::take(&mut self.reply);
        if self.progress {
            self.say(&text);
        }
    }

    fn say(&self, text: &str) {
        if !text.trim().is_empty() {
            self.spinner.println(text.trim_end_matches('\n'));
        }
    }
}

impl Drop for TextSink {
    /// A run that dies before `finish` (a hard error) still shows what the
    /// model had said, on stderr: it is no answer, but it is not nothing.
    fn drop(&mut self) {
        let text = std::mem::take(&mut self.reply);
        self.say(&text);
        self.say_held_error();
    }
}

impl EventSink for TextSink {
    fn event(&mut self, event: AgentEvent) {
        if self.mid_line && !matches!(event, AgentEvent::ThinkingDelta(_)) {
            eprint_str("\n");
            self.mid_line = false;
        }
        // These print nothing, so they do not settle whether the run goes on.
        if !matches!(
            event,
            AgentEvent::Done { .. }
                | AgentEvent::ReplyEnded
                | AgentEvent::Usage { .. }
                | AgentEvent::Reasoning { .. }
                | AgentEvent::ContextSize { .. }
                | AgentEvent::ServedBy(_)
        ) {
            self.say_held_error();
        }
        match event {
            AgentEvent::TextDelta(delta) => {
                self.model_active();
                self.reply.push_str(&delta);
            }
            AgentEvent::ThinkingDelta(_) if !self.progress => self.model_active(),
            AgentEvent::ThinkingDelta(delta) => {
                self.model_active();
                self.spinner.hide();
                self.mid_line = !delta.ends_with('\n');
                // ANSI faint so reasoning reads as background noise, on a
                // terminal only.
                if self.spinner.color() {
                    eprint_str(&format!("\x1b[2m{delta}\x1b[0m"));
                } else {
                    eprint_str(&delta);
                }
            }
            AgentEvent::ToolStarted { name, args } => {
                self.model_active();
                // Said before a tool call: narration, not the answer.
                self.narrate();
                self.note(&format!("→ {name} {args}"));
                // The tool may run for a while: keep the verb spinning.
                self.spinner.show();
            }
            AgentEvent::ToolDenied { .. } => self.denied = true,
            AgentEvent::ToolFinished { name, output } => {
                let status = if std::mem::take(&mut self.denied) {
                    "denied"
                } else if output.is_error {
                    "error"
                } else {
                    "ok"
                };
                self.note(&format!("← {name} [{status}]"));
                // Back to the model: it is thinking about the result.
                self.spinner.show();
            }
            AgentEvent::Images { source, images } => {
                for line in image_lines(&source, &images) {
                    self.note(&line);
                }
            }
            AgentEvent::SubagentRunStarted { run, name, .. } => {
                self.subagents.insert(run, name);
            }
            AgentEvent::SubagentRunImages {
                run,
                source,
                images,
            } => {
                let who = self.subagent_name(run).to_string();
                for line in image_lines(&source, &images) {
                    self.note(&format!("{who} ▸ {line}"));
                }
            }
            AgentEvent::SubagentRunToolStarted { run, name, args } => {
                let who = self.subagent_name(run);
                self.note(&format!("→ {who} ▸ {name} {args}"));
                self.spinner.show();
            }
            AgentEvent::SubagentRunToolFinished { run, name, output } => {
                let who = self.subagent_name(run);
                let status = if output.is_error { "error" } else { "ok" };
                self.note(&format!("← {who} ▸ {name} [{status}]"));
                self.spinner.show();
            }
            AgentEvent::SubagentRunDone { run, .. } => {
                self.subagents.remove(&run);
            }
            // The subagent's intermediate messages and step ticks stay quiet:
            // its report is printed when it lands in the parent's context.
            AgentEvent::SubagentRunText { .. } | AgentEvent::SubagentRunStep { .. } => {}
            AgentEvent::StepCompleted { step } => {
                tracing::debug!("step {step} completed");
            }
            AgentEvent::StreamRetrying => {
                // The response restarts from the top. Nothing of the failed
                // attempt was written to stdout, so dropping it is enough.
                self.reply.clear();
            }
            AgentEvent::Error(message) => {
                self.spinner.hide();
                self.last_error = Some(message.clone());
                if self.reply.trim().is_empty() {
                    eprint_line(&error_line(&message));
                } else {
                    self.held_error = Some(message);
                }
            }
            AgentEvent::Notice(message) => {
                self.spinner.println(&format!("~ {message}"));
            }
            AgentEvent::HookFired {
                event,
                command,
                outcome,
            } => {
                self.note(&format!("~ hook {event}: {outcome} ({command})"));
            }
            AgentEvent::PlanReady { plan, gate } => {
                // Headless: print the plan and approve it, so the turn moves
                // from planning to execution on its own.
                self.note(&format!("\n=== plan ===\n{plan}\n=== plan approved ==="));
                gate.answer(PlanVerdict::approve());
                self.spinner.show();
            }
            AgentEvent::PermissionRequest { gate, .. } => {
                // Nobody here to ask; the call is refused.
                gate.answer(crate::agent::PermissionAnswer::Unavailable);
            }
            AgentEvent::Interview { gate, .. } => {
                // Headless: no interactive user, decline so the model
                // proceeds with its best judgment.
                gate.decline();
            }
            AgentEvent::OmakaseProceeding { plan } => {
                self.note(&format!(
                    "\n=== plan (omakase — chef's choice) ===\n{plan}\n=== proceeding ==="
                ));
                self.spinner.show();
            }
            // The drafts themselves are the TUI's to render (it can fold them
            // into a card the reader opens on demand); a stream of plain text
            // can only bury the answer under them. Say that the phase ran, and
            // what it cost, because that is the part a headless reader cannot
            // otherwise see.
            AgentEvent::UltraGuidance { label, .. } => {
                self.note(&format!("~ {label}"));
            }
            AgentEvent::Usage {
                prompt_tokens,
                completion_tokens,
                ..
            } => {
                self.prompt_tokens += prompt_tokens;
                self.completion_tokens += completion_tokens;
            }
            // Context-meter update (TUI only); headless has no live meter.
            AgentEvent::ContextSize { .. } | AgentEvent::Reasoning { .. } => {}
            // The notice that came with it already said so.
            AgentEvent::ServedBy(_) => {}
            AgentEvent::TodoUpdated(items) => {
                self.note(&crate::tools::todo::summary_line(&items));
            }
            AgentEvent::TaskStarted { .. }
            | AgentEvent::UserMessageRead(_)
            | AgentEvent::ToolOutputTail(_) => {}
            AgentEvent::TaskFinished {
                id,
                command,
                status,
            } => {
                self.note(&format!(
                    "⏺ background task #{id} finished ({}): {command}",
                    status.describe()
                ));
            }
            AgentEvent::SubagentStarted { .. } => {}
            AgentEvent::SubagentFinished {
                id,
                name,
                task,
                completed,
                ..
            } => {
                let kind = if name == crate::agent::subagent::FORK_NAME {
                    "fork"
                } else {
                    "background subagent"
                };
                self.note(&format!(
                    "⏺ {kind} #{id} '{name}' {}: {task}",
                    if completed {
                        "finished"
                    } else {
                        "hit its step budget"
                    }
                ));
            }
            AgentEvent::CommandRequested(line) => {
                // No interactive menu to drive in a headless run: report the
                // request but make clear it isn't applied.
                self.note(&format!(
                    "~ agent requested {line} (slash commands apply only in the interactive TUI)"
                ));
            }
            // A shell command's console. A headless run has nobody at the
            // keyboard, so it leaves `ConsoleAccess` at `None` and every
            // command keeps `/dev/null` on fd 0, it reads EOF and moves on
            // rather than parking on a question this printer could show but
            // nobody could answer. Named rather than wildcarded so that the day
            // headless grows an answerer, somebody has to decide here.
            AgentEvent::ConsoleOpened { .. }
            | AgentEvent::ConsoleWaiting { .. }
            | AgentEvent::ConsoleOutput { .. }
            | AgentEvent::ConsoleClosed { .. } => {}
            AgentEvent::ReplyEnded => self.reply_over = true,
            AgentEvent::Done { reason } => {
                self.spinner.hide();
                self.ended = Some(reason);
                self.reply_over = true;
            }
        }
    }

    fn fail(&mut self, error: &str) -> bool {
        self.last_error
            .as_deref()
            .is_some_and(|shown| shown.starts_with(error))
    }

    fn finish(&mut self, reason: DoneReason) {
        let mut answer = std::mem::take(&mut self.reply);
        if !answer.trim().is_empty() {
            if !answer.ends_with('\n') {
                answer.push('\n');
            }
            print_str(&answer);
        }
        self.say_held_error();
        // A run that ended any way but finishing is news even to a quiet one.
        if !self.progress && reason == DoneReason::Completed {
            return;
        }
        if self.prompt_tokens > 0 || self.completion_tokens > 0 {
            eprint_line(&format!(
                "[{}: {} prompt + {} completion tokens]",
                reason.ending(),
                self.prompt_tokens,
                self.completion_tokens
            ));
        } else {
            eprint_line(&format!("[{}]", reason.ending()));
        }
    }
}

/// A retry notice is news, not an error, and only an error is labelled one.
fn error_line(message: &str) -> String {
    if message.starts_with("LLM unavailable") {
        format!("wizard: {message}")
    } else {
        format!("error: {message}")
    }
}

mod structured;
pub use structured::{JsonSink, StreamJsonSink, write_failure};

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::platform::stdio::write_chunk;
    use crate::tools::ToolOutput;
    use crate::tools::todo::{TodoItem, TodoStatus};
    use std::io::Write;

    /// A `Write` whose buffer outlives the sink, so tests can assert on what
    /// a moved-in sink wrote. Shared with the agent-loop integration test.
    #[derive(Clone, Default)]
    pub(crate) struct SharedBuf(pub(crate) Arc<Mutex<Vec<u8>>>);

    impl SharedBuf {
        pub(crate) fn contents(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).expect("utf-8 output")
        }
    }

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A destination that has hung up, what stdout becomes the instant the
    /// next process in the pipeline exits (`wizard -p … | head`).
    struct BrokenPipe;

    impl Write for BrokenPipe {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "broken pipe",
            ))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "broken pipe",
            ))
        }
    }

    #[test]
    fn a_reader_that_hung_up_does_not_take_the_run_with_it() {
        // `println!` panics on this error, and the panic lands inside the
        // headless printer task, which drops the event receiver and stops the
        // run partway through. Reaching the end of this test is the assertion:
        // the writes are dropped, nothing unwinds.
        let _ = write_chunk(&mut BrokenPipe, "a streamed delta", false);
        let _ = write_chunk(&mut BrokenPipe, "[run finished: Completed]", true);

        // The structured sinks write through the same kind of destination, and
        // must survive it far enough to run their own `finish`.
        let mut sink = JsonSink::new(BrokenPipe);
        sink.event(AgentEvent::TextDelta("answer".to_string()));
        sink.finish(DoneReason::Completed);

        let mut sink = StreamJsonSink::new(BrokenPipe);
        sink.event(AgentEvent::TextDelta("answer".to_string()));
        sink.finish(DoneReason::Completed);
    }

    fn synthetic_events() -> Vec<AgentEvent> {
        vec![
            AgentEvent::ToolStarted {
                name: "execute".to_string(),
                args: json!({"command": "ls"}),
            },
            AgentEvent::ToolFinished {
                name: "execute".to_string(),
                output: ToolOutput::ok("file.txt"),
            },
            AgentEvent::StepCompleted { step: 1 },
            AgentEvent::ToolStarted {
                name: "execute".to_string(),
                args: json!({"command": "false"}),
            },
            AgentEvent::ToolFinished {
                name: "execute".to_string(),
                output: ToolOutput::error("exit 1"),
            },
            AgentEvent::StepCompleted { step: 2 },
            AgentEvent::TextDelta("all ".to_string()),
            AgentEvent::TextDelta("done".to_string()),
            AgentEvent::Usage {
                prompt_tokens: 100,
                completion_tokens: 20,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cache_write_1h_tokens: 0,
                billed_by: None,
                api_ms: 0,
            },
            AgentEvent::TodoUpdated(vec![TodoItem {
                content: "ship it".to_string(),
                status: TodoStatus::InProgress,
                active_form: None,
            }]),
            AgentEvent::TaskFinished {
                id: 1,
                command: "sleep 1".to_string(),
                status: crate::tools::tasks::TaskStatus::Done(0),
            },
            AgentEvent::Done {
                reason: DoneReason::Completed,
            },
        ]
    }

    // --- exit codes ---

    #[test]
    fn exit_codes_map_run_outcomes() {
        assert_eq!(exit_code(DoneReason::Completed), 0);
        assert_eq!(exit_code(DoneReason::Stopped), 0);
        assert_eq!(exit_code(DoneReason::MaxSteps), 2);
        assert_eq!(exit_code(DoneReason::CircuitBreaker), 3);
        assert_eq!(exit_code(DoneReason::TimeLimit), 4);
    }

    // --- json ---

    #[test]
    fn json_sink_emits_one_final_summary_object() {
        let buf = SharedBuf::default();
        let mut sink = JsonSink::new(buf.clone());
        for event in synthetic_events() {
            sink.event(event);
        }
        // Nothing until finish.
        assert!(buf.contents().is_empty());
        sink.finish(DoneReason::Completed);

        let out = buf.contents();
        assert_eq!(out.lines().count(), 1, "exactly one line: {out}");
        let value: serde_json::Value = serde_json::from_str(out.trim()).expect("valid JSON");
        assert_eq!(value["result"], "all done");
        assert_eq!(value["reason"], "completed");
        assert_eq!(value["turns"], 1);
        assert_eq!(value["steps"], 2);
        assert_eq!(value["usage"]["prompt_tokens"], 100);
        assert_eq!(value["usage"]["completion_tokens"], 20);
        assert_eq!(value["tool_calls"][0]["name"], "execute");
        assert_eq!(value["tool_calls"][0]["calls"], 2);
        assert_eq!(value["tool_calls"][0]["errors"], 1);
        assert_eq!(value["errors"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn json_sink_drops_a_retried_attempts_partial_text() {
        let buf = SharedBuf::default();
        let mut sink = JsonSink::new(buf.clone());
        sink.event(AgentEvent::TextDelta("looked around. ".to_string()));
        sink.event(AgentEvent::StepCompleted { step: 1 });
        // A second completion streams half an answer, dies, and is retried.
        sink.event(AgentEvent::TextDelta("the ans".to_string()));
        sink.event(AgentEvent::StreamRetrying);
        sink.event(AgentEvent::TextDelta("the answer is 42".to_string()));
        sink.finish(DoneReason::Completed);
        let value: serde_json::Value =
            serde_json::from_str(buf.contents().trim()).expect("valid JSON");
        assert_eq!(value["result"], "the answer is 42");
        assert_eq!(value["text"], "looked around. \n\nthe answer is 42");
    }

    #[test]
    fn json_sink_collects_errors() {
        let buf = SharedBuf::default();
        let mut sink = JsonSink::new(buf.clone());
        sink.event(AgentEvent::Error("model unreachable".to_string()));
        sink.finish(DoneReason::CircuitBreaker);
        let value: serde_json::Value =
            serde_json::from_str(buf.contents().trim()).expect("valid JSON");
        assert_eq!(value["errors"][0], "model unreachable");
        assert_eq!(value["reason"], "circuit_breaker");
    }

    // --- stream-json ---

    #[test]
    fn stream_json_sink_emits_one_parseable_object_per_event() {
        let buf = SharedBuf::default();
        let mut sink = StreamJsonSink::new(buf.clone());
        for event in synthetic_events() {
            sink.event(event);
        }
        sink.finish(DoneReason::Completed);

        let out = buf.contents();
        let values: Vec<serde_json::Value> = out
            .lines()
            .map(|line| serde_json::from_str(line).expect("every line parses as JSON"))
            .collect();
        let types: Vec<&str> = values
            .iter()
            .map(|value| value["type"].as_str().expect("typed"))
            .collect();
        assert_eq!(
            types,
            [
                "system",
                "assistant",
                "user",
                "assistant",
                "user",
                "assistant",
                "todo",
                "task_finished",
                "result",
            ]
        );
        assert_eq!(values[0]["subtype"], "init");
        assert_eq!(values[1]["message"]["content"][0]["name"], "Bash");
        assert_eq!(values[2]["message"]["content"][0]["is_error"], false);
        assert_eq!(values[4]["message"]["content"][0]["is_error"], true);
        assert_eq!(values[5]["message"]["content"][0]["text"], "all done");
        assert_eq!(values[6]["items"][0]["content"], "ship it");
        let result = values.last().unwrap();
        assert_eq!(result["reason"], "completed");
        assert_eq!(result["subtype"], "success");
        assert_eq!(result["result"], "all done");
        assert_eq!(result["usage"]["prompt_tokens"], 100);
    }

    #[test]
    fn stream_json_plan_is_reported_and_auto_approved() {
        let buf = SharedBuf::default();
        let mut sink = StreamJsonSink::new(buf.clone());
        let (gate, mut verdict) = crate::agent::PlanGate::open();
        sink.event(AgentEvent::PlanReady {
            plan: "1. do it".to_string(),
            gate,
        });
        let verdict = verdict.try_recv().expect("verdict sent synchronously");
        assert!(verdict.approved);
        let out = buf.contents();
        let value: serde_json::Value =
            serde_json::from_str(out.lines().last().expect("a line")).expect("valid JSON");
        assert_eq!(value["type"], "plan");
        assert_eq!(value["approved"], true);
    }

    // --- text ---

    fn held_after(events: Vec<AgentEvent>) -> String {
        let mut sink = TextSink::new(Arc::new(TurnSpinner::new()), true);
        for event in events {
            sink.event(event);
        }
        std::mem::take(&mut sink.reply)
    }

    #[test]
    fn the_answer_is_the_last_reply_not_what_came_before_a_tool_call() {
        let held = held_after(vec![
            AgentEvent::TextDelta("looking around. ".to_string()),
            AgentEvent::ToolStarted {
                name: "execute".to_string(),
                args: json!({"command": "ls"}),
            },
            AgentEvent::ToolFinished {
                name: "execute".to_string(),
                output: crate::tools::ToolOutput::ok("a"),
            },
            AgentEvent::TextDelta("the ".to_string()),
            AgentEvent::TextDelta("answer".to_string()),
            AgentEvent::Done {
                reason: DoneReason::Completed,
            },
        ]);
        assert_eq!(held, "the answer");
    }

    #[test]
    fn a_retried_reply_replaces_the_partial_one() {
        let held = held_after(vec![
            AgentEvent::TextDelta("half an ans".to_string()),
            AgentEvent::StreamRetrying,
            AgentEvent::TextDelta("the answer".to_string()),
        ]);
        assert_eq!(held, "the answer");
    }

    #[test]
    fn a_later_turn_supersedes_the_reply_of_one_a_review_sent_back() {
        let held = held_after(vec![
            AgentEvent::TextDelta("done, I think".to_string()),
            AgentEvent::Done {
                reason: DoneReason::Completed,
            },
            AgentEvent::Notice("review: it is not".to_string()),
            AgentEvent::TextDelta("now it is done".to_string()),
            AgentEvent::Done {
                reason: DoneReason::Completed,
            },
        ]);
        assert_eq!(held, "now it is done");
    }

    #[test]
    fn text_sink_accumulates_usage_and_approves_plans() {
        // The text sink prints to the real stdout (it shares the run's
        // spinner), so this asserts its event handling, not captured bytes.
        let mut sink = TextSink::new(Arc::new(TurnSpinner::new()), true);
        sink.event(AgentEvent::Usage {
            prompt_tokens: 7,
            completion_tokens: 3,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cache_write_1h_tokens: 0,
            billed_by: None,
            api_ms: 0,
        });
        sink.event(AgentEvent::Usage {
            prompt_tokens: 5,
            completion_tokens: 1,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cache_write_1h_tokens: 0,
            billed_by: None,
            api_ms: 0,
        });
        assert_eq!(sink.prompt_tokens, 12);
        assert_eq!(sink.completion_tokens, 4);

        let (gate, mut verdict) = crate::agent::PlanGate::open();
        sink.event(AgentEvent::PlanReady {
            plan: "plan".to_string(),
            gate,
        });
        assert!(verdict.try_recv().expect("verdict sent").approved);
        sink.finish(DoneReason::Completed);
    }
}
