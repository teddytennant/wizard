//! A turn that will not end must not leave the frontend busy forever, nor what it runs behind.
//! Uses a fake `wizard` that ignores `session/cancel`, like one whose tool or provider stream
//! does not return. Its own test binary: it sets `WIZARD_BIN`.
// the wizard in it is a shell script
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use agent_core::*;
use backend_wizard::WizardBackend;
use tokio::time::timeout;

/// The tool starts `kid` in a session of its own and becomes a `sleep`; `task` is a background
/// task. Each leaves its pid in a file.
const FAKE: &str = r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'wizard 1.2.3'; exit 0; fi
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}" ;;
    *'"session/new"'*|*'"session/load"'*)
      echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"sessionId\":\"s1\",\"configOptions\":[]}}" ;;
    *'"session/prompt"'*)
      echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"tool_call","toolCallId":"t1","title":"execute","kind":"execute","status":"in_progress","rawInput":{"command":"sleep 301"}}}}'
      setsid sleep 303 >/dev/null 2>&1 & echo $! > task
      setsid sh -c 'setsid sleep 302 & echo $! > kid; echo $$ > cmd; exec sleep 301' >/dev/null 2>&1 &
      ;;
  esac
done
"#;

const NAMES: [&str; 3] = ["task", "kid", "cmd"];

fn pid(dir: &Path, name: &str) -> Option<i32> {
    let text = std::fs::read_to_string(dir.join(name)).ok()?;
    text.trim().parse().ok()
}

/// Running, and not just waiting to be reaped.
fn alive(pid: i32) -> bool {
    let ps = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&ps.stdout).trim().to_string();
    !stat.is_empty() && !stat.starts_with('Z')
}

/// The three pids, once they are all there.
async fn pids(dir: &Path) -> Vec<i32> {
    let started = Instant::now();
    loop {
        let found: Vec<i32> = NAMES.iter().filter_map(|name| pid(dir, name)).collect();
        if found.len() == NAMES.len() {
            return found;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "no tool");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn next(h: &mut BackendHandle) -> Event {
    timeout(Duration::from_secs(10), h.rx.recv())
        .await
        .expect("no event in 10s")
        .expect("backend closed")
}

#[tokio::test]
async fn a_stuck_turn_restarts_wizard_and_leaves_nothing_running() {
    let dir = std::env::temp_dir().join(format!("openw-interrupt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("wizard");
    std::fs::write(&bin, FAKE).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("WIZARD_BIN", &bin);
    std::env::set_var("WIZARD_CANCEL_GRACE_MS", "2500");

    let mut h = WizardBackend::spawn(dir.clone(), None).unwrap();
    assert!(matches!(next(&mut h).await, Event::Ready { .. }));
    h.tx.send(Request::Prompt("run it".into())).unwrap();
    loop {
        if let Event::Tool(c) = next(&mut h).await {
            assert_eq!(c.status, ToolStatus::Running);
            break;
        }
    }
    let ran = pids(&dir).await;
    assert!(ran.iter().all(|p| alive(*p)));

    let t0 = Instant::now();
    h.tx.send(Request::Cancel).unwrap();

    // The fake never ends the turn; once the grace is over wizard is started again on the same
    // session and the frontend hears about it.
    let mut saw = (false, false, false);
    while !(saw.0 && saw.1 && saw.2) {
        match next(&mut h).await {
            Event::History { session_id, .. } => {
                assert_eq!(session_id, "s1");
                saw.0 = true;
            }
            Event::Ready { .. } => saw.1 = true,
            Event::Notice { level, text } => {
                assert_eq!(level, NoticeLevel::Warn);
                assert!(text.contains("restarted"), "{text}");
                saw.2 = true;
            }
            _ => {}
        }
    }
    assert!(
        t0.elapsed() >= Duration::from_millis(2400),
        "restarted too early"
    );
    // its background task too: nothing would own it any more
    assert!(!ran.iter().any(|p| alive(*p)), "orphaned by the restart");

    // The new wizard takes prompts again, and one that quits leaves nothing either.
    for name in NAMES {
        std::fs::remove_file(dir.join(name)).unwrap();
    }
    h.tx.send(Request::Prompt("again".into())).unwrap();
    let ran = pids(&dir).await;
    h.tx.send(Request::Shutdown).unwrap();
    while h.rx.recv().await.is_some() {}
    assert!(!ran.iter().any(|p| alive(*p)), "outlived the look");
    let _ = std::fs::remove_dir_all(&dir);
}
