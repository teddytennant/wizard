//! What ends, interrupts or outlasts a long run: the tool breakers across
//! turns, the deadline and the interrupt inside a call, a provider outage,
//! an empty reply, and background work at the finish.

use super::*;

/// A tool that reports failure every time, the way a failing test suite does.
struct FailingTool;

#[async_trait::async_trait]
impl crate::tools::Tool for FailingTool {
    fn name(&self) -> &str {
        "suite"
    }
    fn description(&self) -> &str {
        "Run the suite (test tool; always fails)."
    }
    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }
    async fn execute(
        &self,
        _args: Value,
        _ctx: &ToolContext,
    ) -> Result<ToolOutput, crate::tools::ToolError> {
        Ok(ToolOutput::error("FAIL: 3 tests failed"))
    }
}

/// A tool that takes a minute and never looks at the cancel handle.
struct SlowTool;

#[async_trait::async_trait]
impl crate::tools::Tool for SlowTool {
    fn name(&self) -> &str {
        "slow"
    }
    fn description(&self) -> &str {
        "Take a minute (test tool)."
    }
    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }
    async fn execute(
        &self,
        _args: Value,
        _ctx: &ToolContext,
    ) -> Result<ToolOutput, crate::tools::ToolError> {
        tokio::time::sleep(Duration::from_secs(60)).await;
        Ok(ToolOutput::ok("finished"))
    }
}

fn registry_of(tool: Arc<dyn crate::tools::Tool>) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register(tool);
    registry
}

fn budget_of(total: Duration) -> Option<budget::TimeBudget> {
    Some(budget::TimeBudget::new(
        Instant::now(),
        total,
        budget::DEFAULT_WRAP_UP_AT,
        budget::DEFAULT_FINISH_AT,
    ))
}

/// Every tool call in history has its result, by id.
fn calls_are_paired(history: &[ChatMessage]) -> bool {
    let answered: Vec<String> = history
        .iter()
        .flat_map(|message| message.tool_results())
        .map(|result| result.tool_use_id.clone())
        .collect();
    history
        .iter()
        .flat_map(|message| message.tool_calls())
        .all(|call| answered.contains(&call.id))
}

/// The breaker that ended one cycle of a continuous run ended every later
/// cycle on its first failing command, because nothing reset the count.
#[tokio::test]
async fn a_tripped_tool_breaker_does_not_carry_into_the_next_turn() {
    let tmp = TempDir::new();
    let trip = crate::dispatch::TOOL_FAILURE_TRIP as usize;
    let mut script: Vec<Vec<ChatChunk>> = (0..trip)
        .map(|_| vec![tool_call_chunk("suite", json!({}))])
        .collect();
    // The next turn: one failing run, then the model moves on.
    script.push(vec![tool_call_chunk("suite", json!({}))]);
    script.push(vec![final_chunk("The suite still fails; here is why.")]);
    let (mut agent, provider) =
        test_agent_in(&tmp, script, Vec::new(), registry_of(Arc::new(FailingTool)));

    let (tx, _rx) = mpsc::channel(256);
    let first = agent.run_turn("make it pass", tx).await.expect("turn ok");
    assert_eq!(
        first,
        DoneReason::CircuitBreaker,
        "a real loop inside one turn still trips"
    );
    assert_eq!(provider.requests.lock().unwrap().len(), trip);

    let (tx, _rx) = mpsc::channel(256);
    let second = agent.run_turn("try again", tx).await.expect("turn ok");
    assert_eq!(
        second,
        DoneReason::Completed,
        "one failing command must not end the turn after the trip"
    );
}

