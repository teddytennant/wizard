//! Esc has to stop the command that is running whatever `ps` calls it. `sh -c` becomes the
//! program it runs when that is all there is to do, without the quotes and the environment of
//! the command, and a program can start others in groups of their own. Its own test binary: it
//! sets `OPENW_WIZARD_BIN`.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use agent_core::*;
use backend_wizard::WizardBackend;
use tokio::time::timeout;

/// Ignores a cancel, as wizard does while its command runs. Something it keeps in the
/// background (`old`) is there before the turn; the tool is `cmd`, which starts `kid` in a
/// session of its own and becomes a `sleep`.
const FAKE: &str = r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'wizard 1.2.3'; exit 0; fi
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}" ;;
    *'"session/new"'*|*'"session/load"'*)
      [ -e old ] || { setsid sleep 300 >/dev/null 2>&1 & echo $! > old; }
      echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"sessionId\":\"s1\",\"configOptions\":[]}}" ;;
    *'"session/prompt"'*)
      echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"tool_call","toolCallId":"t1","title":"execute","kind":"execute","status":"in_progress","rawInput":{"command":"LOG=debug sleep \"301\""}}}}'
      setsid sh -c 'setsid sleep 302 & echo $! > kid; echo $$ > cmd; LOG=debug exec sleep "301"' >/dev/null 2>&1 &
      ;;
  esac
done
"#;

fn pid(dir: &Path, name: &str) -> Option<i32> {
    std::fs::read_to_string(dir.join(name))
        .ok()?
        .trim()
        .parse()
        .ok()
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

async fn next(h: &mut BackendHandle) -> Event {
    timeout(Duration::from_secs(15), h.rx.recv())
        .await
        .expect("no event in 15s")
        .expect("backend closed")
}

#[tokio::test]
async fn esc_stops_a_command_whose_text_ps_does_not_have_and_all_it_started() {
    let dir = std::env::temp_dir().join(format!("wizard-exec-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("wizard");
    std::fs::write(&bin, FAKE).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("OPENW_WIZARD_BIN", &bin);
    std::env::set_var("OPENW_CANCEL_GRACE_MS", "8000");

    let mut h = WizardBackend::spawn(dir.clone(), None).unwrap();
    while !matches!(next(&mut h).await, Event::Ready { .. }) {}
    // long enough that what runs between tools is known to be no tool's
    tokio::time::sleep(Duration::from_secs(13)).await;
    h.tx.send(Request::Prompt("run it".into())).unwrap();
    while !matches!(next(&mut h).await, Event::Tool(_)) {}
    let t0 = Instant::now();
    let (cmd, kid) = loop {
        if let (Some(c), Some(k)) = (pid(&dir, "cmd"), pid(&dir, "kid")) {
            break (c, k);
        }
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "the tool did not start"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let old = pid(&dir, "old").unwrap();
    assert!(alive(cmd) && alive(kid) && alive(old));

    h.tx.send(Request::Cancel).unwrap();
    let t0 = Instant::now();
    while alive(cmd) || alive(kid) {
        let left = (alive(cmd), alive(kid));
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "still running: {left:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(alive(old), "a background task is not the turn's to stop");

    // a wizard that has to be restarted leaves nothing behind, that task included: nothing
    // would own it any more
    while !matches!(next(&mut h).await, Event::Notice { text, .. } if text.contains("restarted")) {}
    assert!(!alive(old), "orphaned by the restart");
    h.tx.send(Request::Shutdown).unwrap();
    while h.rx.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&dir);
}
