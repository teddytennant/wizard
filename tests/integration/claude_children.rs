//! A `claude` child kept for the next step of a conversation must not outlive
//! the run: not when it ends, and not when a signal cuts it short. The fake
//! `claude` here lingers after its input closes, the way a real one can, so
//! only being killed ends it in time.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const ANSWER: &str = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Plinth."}}}
{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":2,"output_tokens":3}}}
{"type":"result","is_error":false,"stop_reason":"end_turn","usage":{"input_tokens":2,"output_tokens":3}}
"#;

const SLOW_CALL: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"mcp__wizard__execute","input":{"command":"sleep 20"}}]}}
{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"input_tokens":2,"output_tokens":3}}}
"#;

struct Home(PathBuf);

impl Home {
    fn new(tag: &str, call_events: &str, call: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("wizard-children-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let fake = dir.join("fake");
        std::fs::create_dir_all(&fake).unwrap();
        std::fs::create_dir_all(dir.join("project")).unwrap();
        std::fs::create_dir_all(dir.join(".wizard")).unwrap();
        std::os::unix::fs::symlink(
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude"),
            fake.join("claude"),
        )
        .unwrap();
        for (name, contents) in [
            ("signed-in", ""),
            ("linger", ""),
            ("events", ANSWER),
            ("call-events", call_events),
            ("call", call),
        ] {
            std::fs::write(fake.join(name), contents).unwrap();
        }
        std::fs::write(
            dir.join(".wizard/config.toml"),
            "active_provider = \"claude\"\n[[providers]]\nname = \"claude\"\nkind = \"claudecode\"\nbase_url = \"\"\nmodel = \"sonnet\"\napi_key_env = \"\"\n",
        )
        .unwrap();
        Self(dir)
    }

    fn command(&self) -> Command {
        let path = format!(
            "{}:{}",
            self.0.join("fake").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = Command::new(env!("CARGO_BIN_EXE_wizard"));
        command
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("WIZARD_HOME", self.0.join(".wizard"))
            .env("PATH", path)
            .env_remove("CLAUDE_CONFIG_DIR")
            .current_dir(self.0.join("project"))
            .args(["--permission-mode", "bypassPermissions", "-p"]);
        command
    }

    /// Every session child the fake was started as.
    fn children(&self) -> Vec<u32> {
        std::fs::read_to_string(self.0.join("fake/pids"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        for pid in self.children() {
            let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Running, as opposed to gone or a zombie waiting to be reaped.
fn running(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| Some(stat.rsplit_once(") ")?.1.starts_with('Z')))
        .is_some_and(|zombie| !zombie)
}

fn gone_within(pids: &[u32], limit: Duration) -> Vec<u32> {
    let start = Instant::now();
    loop {
        let left: Vec<u32> = pids.iter().copied().filter(|pid| running(*pid)).collect();
        if left.is_empty() || start.elapsed() > limit {
            return left;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for(path: &Path, limit: Duration) {
    let start = Instant::now();
    while !path.exists() {
        assert!(start.elapsed() < limit, "{} never appeared", path.display());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn an_idle_claude_child_ends_with_the_run() {
    let home = Home::new("exit", "", "{}");
    let out = home.command().arg("say hi").output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let children = home.children();
    assert!(!children.is_empty(), "the run started a claude session");
    let left = gone_within(&children, Duration::from_secs(3));
    assert!(left.is_empty(), "still running after the run: {left:?}");
}

#[test]
fn a_signal_that_cuts_the_run_takes_its_claude_children_too() {
    let call = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"execute","arguments":{"command":"sleep 20"},"_meta":{"claudecode/toolUseId":"toolu_1"}}}"#;
    let home = Home::new("signal", SLOW_CALL, call);
    let mut wizard = home
        .command()
        .arg("run the slow command")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // The child has asked for the tool and waits on it, idle, while the
    // twenty-second command runs.
    wait_for(&home.0.join("fake/pids"), Duration::from_secs(20));
    std::thread::sleep(Duration::from_millis(500));
    let _ = Command::new("kill")
        .args(["-TERM", &wizard.id().to_string()])
        .status();
    let start = Instant::now();
    while wizard.try_wait().unwrap().is_none() {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "the run ignored SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let left = gone_within(&home.children(), Duration::from_secs(3));
    assert!(left.is_empty(), "still running after the signal: {left:?}");
}

/// `--provider claude` checks the install first, and said so on stdout, in
/// front of the result a script was about to parse.
#[test]
fn stdout_is_the_result_alone_when_the_run_names_claude() {
    let home = Home::new("stdout", ANSWER, ANSWER);
    let out = home
        .command()
        .args(["hi", "--provider", "claude", "--output-format", "json"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("Found claude"), "{said}");
    serde_json::from_str::<serde_json::Value>(stdout.trim()).unwrap_or_else(|err| {
        panic!("{err}: {stdout}");
    });
}

/// A pipe that stays open and silent is left alone. The thread still reading it
/// held stdin's lock, which the check of the install then waited for.
#[test]
fn an_open_silent_stdin_does_not_hold_the_run_up() {
    let home = Home::new("silent", ANSWER, ANSWER);
    let mut wizard = home
        .command()
        .args(["say hi", "--provider", "claude"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let held = wizard.stdin.take();
    let start = Instant::now();
    let status = loop {
        if let Some(status) = wizard.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > Duration::from_secs(30) {
            let _ = wizard.kill();
            panic!("still waiting on stdin after 30s");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    drop(held);
    assert!(status.success(), "{status}");
}

/// A subscription has no address of its own, and the banner named none after
/// its `@`.
#[test]
fn the_verbose_banner_has_no_bare_at_sign() {
    let home = Home::new("banner", "", "{}");
    let out = home
        .command()
        .args(["say hi", "--verbose"])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
    assert!(said.contains("model sonnet — task: say hi"), "{said}");
}

/// The prompt of an interrupted reply was read and billed all the same.
#[test]
fn an_interrupted_reply_is_still_counted() {
    // The reply starts and never finishes.
    let started = r#"{"type":"stream_event","event":{"type":"message_start","message":{"model":"claude-sonnet-5-6","usage":{"input_tokens":2,"cache_read_input_tokens":4000,"cache_creation_input_tokens":300,"output_tokens":1}}}}
{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Pli"}}}
"#;
    let home = Home::new("cut", "", "{}");
    std::fs::write(home.0.join("fake/events"), started).unwrap();
    let mut wizard = home
        .command()
        .arg("say hi")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // The fake writes what it reads before it answers. Headless output holds
    // the reply until it ends, so give the two events time to arrive.
    wait_for(&home.0.join("fake/stdin"), Duration::from_secs(20));
    std::thread::sleep(Duration::from_secs(1));
    let _ = Command::new("kill")
        .args(["-INT", &wizard.id().to_string()])
        .status();
    wizard.wait().unwrap();

    let log = std::fs::read_to_string(home.0.join(".wizard/usage.jsonl")).unwrap_or_default();
    let lines: Vec<serde_json::Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert_eq!(lines[0]["prompt_tokens"], 4302, "{log}");
    assert_eq!(lines[0]["cache_read_tokens"], 4000, "{log}");
    // no count ever came, so it is estimated from the "Pli" that did
    assert_eq!(lines[0]["completion_tokens"], 1, "{log}");
}
