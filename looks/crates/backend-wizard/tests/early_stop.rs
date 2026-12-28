//! Wizard answers one request at a time, so one that is slow holds up the prompt and the cancel
//! behind it, and a cancel it reads before a turn has begun is forgotten when that turn begins.
//! Its own test binary: it sets `WIZARD_BIN`.
// the wizard in it is a shell script
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use agent_core::*;
use backend_wizard::WizardBackend;
use tokio::time::timeout;

/// Listing sessions takes 6 seconds. The first cancel of a turn is forgotten, and the second
/// ends it. `fast` as a prompt is answered at once.
const FAKE: &str = r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'wizard 1.2.3'; exit 0; fi
cancels=0
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}" ;;
    *'"session/new"'*) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"sessionId\":\"s1\",\"configOptions\":[]}}" ;;
    *'"session/list"'*)
      sleep 6
      echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"sessions\":[{\"sessionId\":\"old\",\"cwd\":\"/w\",\"title\":\"t\"}]}}" ;;
    *'"session/prompt"'*fast*) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"stopReason\":\"end_turn\"}}" ;;
    *'"session/prompt"'*) prompt=$id ;;
    *'"session/cancel"'*)
      cancels=$((cancels+1))
      [ $cancels -ge 2 ] && echo "{\"jsonrpc\":\"2.0\",\"id\":$prompt,\"result\":{\"stopReason\":\"cancelled\"}}" ;;
  esac
done
"#;

async fn next(h: &mut BackendHandle) -> Event {
    timeout(Duration::from_secs(12), h.rx.recv())
        .await
        .expect("no event in 12s")
        .expect("backend closed")
}

#[tokio::test]
async fn a_slow_list_holds_nothing_up_and_a_forgotten_cancel_is_sent_again() {
    let dir = std::env::temp_dir().join(format!("wizard-early-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("wizard");
    std::fs::write(&bin, FAKE).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("WIZARD_BIN", &bin);
    std::env::set_var("WIZARD_CANCEL_GRACE_MS", "9000");

    let mut h = WizardBackend::spawn(dir.clone(), None).unwrap();
    while !matches!(next(&mut h).await, Event::Ready { .. }) {}

    let asked = Instant::now();
    h.tx.send(Request::ListSessions).unwrap();
    h.tx.send(Request::Prompt("fast".into())).unwrap();
    while !matches!(next(&mut h).await, Event::TurnEnd(StopReason::EndTurn)) {}
    let took = asked.elapsed();
    assert!(
        took < Duration::from_secs(3),
        "the prompt waited {took:?} for the list"
    );

    // still while the list is being made
    h.tx.send(Request::Prompt("slow".into())).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let stopped = Instant::now();
    h.tx.send(Request::Cancel).unwrap();
    let mut listed = None;
    loop {
        match next(&mut h).await {
            Event::TurnEnd(reason) => {
                assert_eq!(reason, StopReason::Cancelled);
                break;
            }
            Event::Sessions(s) => listed = Some(s),
            Event::Notice { text, .. } => assert!(!text.contains("restarted"), "{text}"),
            _ => {}
        }
    }
    let took = stopped.elapsed();
    assert!(took < Duration::from_secs(3), "it took {took:?} to stop");

    // and the list does come
    while listed.is_none() {
        if let Event::Sessions(s) = next(&mut h).await {
            listed = Some(s);
        }
    }
    assert_eq!(listed.unwrap()[0].id, "old");
    h.tx.send(Request::Shutdown).unwrap();
    while h.rx.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&dir);
}
