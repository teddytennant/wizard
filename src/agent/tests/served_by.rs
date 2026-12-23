//! A reply from another model than the one asked for, and one safeguards refused.

use super::*;

/// A turn tells its surface when another model takes over and when the chosen
/// one is back, and not on the replies in between.
#[tokio::test]
async fn a_fallback_model_is_reported_when_it_changes() {
    let reply = |served_by: Option<&str>| {
        vec![ChatChunk {
            served_by: served_by.map(str::to_string),
            notice: served_by.map(|model| format!("switched to {model}")),
            ..final_chunk("ok")
        }]
    };
    let (mut agent, _provider, _tmp) = test_agent(vec![
        reply(Some("opus")),
        reply(Some("opus")),
        reply(None),
        reply(None),
    ]);
    let (tx, mut rx) = mpsc::channel(256);
    for _ in 0..4 {
        agent.run_turn("go", tx.clone()).await.expect("turn");
    }
    let (mut served, mut notices) = (Vec::new(), 0);
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::ServedBy(model) => served.push(model),
            AgentEvent::Notice(text) if text == "switched to opus" => notices += 1,
            _ => {}
        }
    }
    assert_eq!(served, [Some("opus".to_string()), None]);
    assert_eq!(notices, 2);
}

/// A flagged request is asked once: the same prompt is only flagged again.
#[tokio::test]
async fn a_refusal_is_not_asked_again() {
    let refusal = vec![ChatChunk {
        done_reason: Some("refusal".to_string()),
        ..final_chunk("")
    }];
    let (mut agent, provider, _tmp) = test_agent(vec![refusal, vec![final_chunk("late")]]);
    let (tx, _rx) = mpsc::channel(256);
    let err = agent.run_turn("go", tx).await.expect_err("refused");
    assert!(err.to_string().contains("declined"), "{err:#}");
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}
