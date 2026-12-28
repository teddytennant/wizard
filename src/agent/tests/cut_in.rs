//! A message the user wants read now is not held behind the rest of the step's calls.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// A step's call during which the user sends a message and, when `now`, asks for it to be
/// read at once.
struct SentDuring {
    now: bool,
    runs: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl crate::tools::Tool for SentDuring {
    fn name(&self) -> &str {
        "slow_work"
    }

    fn description(&self) -> &str {
        "Work the user types during (test tool)."
    }

    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(
        &self,
        _args: Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, crate::tools::ToolError> {
        if self.runs.fetch_add(1, Ordering::SeqCst) == 0 {
            ctx.inbox
                .push(crate::tools::subagent_tasks::FROM_USER, "stop there");
            if self.now {
                ctx.inbox.urge();
            }
        }
        Ok(ToolOutput::ok("the work's result"))
    }
}

#[tokio::test]
async fn a_message_to_be_read_now_is_not_held_behind_the_steps_other_calls() {
    for (now, ran) in [(true, 1), (false, 2)] {
        let tmp = TempDir::new();
        let runs = Arc::new(AtomicUsize::new(0));
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(SentDuring {
            now,
            runs: Arc::clone(&runs),
        }));
        let mut two = tool_call_chunk("slow_work", json!({}));
        let calls = two.message.as_mut().expect("a message");
        calls.content.extend(
            tool_call_chunk("slow_work", json!({ "again": true }))
                .message
                .expect("a message")
                .content,
        );
        let (mut agent, provider) = test_agent_in(
            &tmp,
            vec![vec![two], vec![final_chunk("stopping")]],
            Vec::new(),
            registry,
        );
        let (tx, mut rx) = mpsc::channel(64);
        agent.run_turn("do both", tx).await.expect("turn ok");

        // the call left out is shown too, and as what it was
        let (mut started, mut finished) = (0, Vec::new());
        while let Ok(event) = rx.try_recv() {
            match event {
                AgentEvent::ToolStarted { .. } => started += 1,
                AgentEvent::ToolFinished { output, .. } => finished.push(output.content),
                _ => {}
            }
        }
        assert_eq!((started, finished.len()), (2, 2), "now: {now}");
        assert_eq!(finished[1].starts_with("not run"), now, "{finished:?}");

        assert_eq!(runs.load(Ordering::SeqCst), ran, "now: {now}");
        let requests = provider.requests.lock().unwrap();
        let messages = &requests[1].messages;
        let answered = messages
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|block| match block {
                ContentBlock::ToolResult(result) => Some(result.content.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(answered.len(), 2, "both calls are answered: {answered:?}");
        assert_eq!(
            answered[1].contains("asked for it to be read"),
            now,
            "{answered:?}"
        );
        assert_eq!(messages.last().expect("messages").text(), "stop there");
    }
}
