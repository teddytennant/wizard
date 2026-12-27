//! Integration test for `wizard acp`: its stdout is the JSON-RPC transport,
//! so nothing else may ever be written there.
//!
//! The ACP server frames newline-delimited JSON-RPC on stdout (`wizard::services::acp`
//! hands `tokio::io::stdout()` straight to the protocol crate). Every surface
//! shares one agent-construction path (`agent::build_headless_agent_*`), and
//! that path used to `println!` two different things: the "using the JSON tool
//! protocol" notice, and the local-server progress reporter's off-terminal
//! fallback lines. Either one lands between two JSON-RPC frames and the
//! editor's parser gives up on the connection.
//!
//! The test drives a real `wizard acp` process through `initialize` and
//! `session/new` against a fake Ollama server whose answers force *both* of
//! those code paths: a model that is not pulled yet (progress lines) which
//! advertises no `tools` capability (the JSON-protocol notice). Every byte on
//! stdout must still be JSON-RPC.
//!
//! The whole file needs `provider-ollama`: the fake backend is served to a
//! `kind = "ollama"` entry, and without the plugin that kind resolves to
//! nothing, so the session fails at `build()` and never reaches the transport
//! this is watching. That degrade is asserted in
//! `plugins::a_kind_is_installed_exactly_when_its_plugin_is_compiled_in`.
//!
//! And it needs `acp`, because the server is a plugin too: without it the
//! subprocess this drives prints one sentence about the missing feature and
//! exits, so every assertion below would be about the wrong program. That
//! degrade has its own assertion in
//! `cli::tests::an_optional_subcommand_is_listed_exactly_when_built`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// How long the test waits for the two JSON-RPC responses. Generous: the
/// child builds a whole agent (tool registry, skills, session) on the way.
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

/// Temp dir removed on drop. Serves as both fake `$HOME` and project root.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "wizard-acp-itest-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The child process, killed on drop so a failing assertion never leaks a
/// `wizard acp` that is still holding a pipe open.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A fake Ollama server on loopback, answering the three endpoints
/// `build_headless_agent` hits before the agent exists.
///
/// The answers are chosen to make the startup path as loud as it can be:
/// `/api/tags` reports nothing installed (so the configured tag is "pulled",
/// which drives the progress reporter) and `/api/show` advertises no
/// capabilities (so the tool-protocol probe comes back false).
fn spawn_fake_ollama() -> u16 {
    spawn_recording_ollama().0
}

/// The request bodies of every `/api/chat` call, i.e. every model turn.
type Chats = Arc<Mutex<Vec<String>>>;

/// [`spawn_fake_ollama`], also answering `/api/chat` with a one-line reply and
/// keeping each chat request body, so a test can tell whether a prompt reached
/// the model.
fn spawn_recording_ollama() -> (u16, Chats) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let chats = Chats::default();
    let recorded = Arc::clone(&chats);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let chats = Arc::clone(&recorded);
            std::thread::spawn(move || serve_connection(stream, chats));
        }
    });
    (port, chats)
}

/// Answer requests on one keep-alive connection until the client hangs up.
fn serve_connection(stream: TcpStream, chats: Chats) {
    let mut writer = stream.try_clone().expect("clone socket");
    let mut reader = BufReader::new(stream);
    loop {
        let mut request_line = String::new();
        match reader.read_line(&mut request_line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let mut headers = HashMap::new();
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
            }
        }
        // Drain the body so the next request on this connection starts at a
        // request line rather than in the middle of JSON.
        let mut request = Vec::new();
        if let Some(len) = headers.get("content-length").and_then(|v| v.parse().ok()) {
            request = vec![0u8; len];
            if reader.read_exact(&mut request).is_err() {
                return;
            }
        }

        let path = request_line.split_whitespace().nth(1).unwrap_or("");
        let body = match path {
            // Nothing installed: the configured tag has to be pulled.
            "/api/tags" => "{\"models\":[]}".to_string(),
            // NDJSON pull transcript: two milestones then success. Every
            // non-success line is a status line on the progress reporter.
            "/api/pull" => "{\"status\":\"pulling manifest\"}\n\
                            {\"status\":\"verifying sha256 digest\"}\n\
                            {\"status\":\"success\"}\n"
                .to_string(),
            // No `tools` capability: the agent falls back to the JSON tool
            // protocol and says so.
            "/api/show" => "{\"capabilities\":[]}".to_string(),
            // An OpenAI-compatible endpoint's catalog.
            "/v1/models" => {
                "{\"object\":\"list\",\"data\":[{\"id\":\"grok-4.6\",\"object\":\"model\"}]}"
                    .to_string()
            }
            // A model turn: one line of text, then done.
            "/api/chat" => {
                chats
                    .lock()
                    .expect("chats lock")
                    .push(String::from_utf8_lossy(&request).into_owned());
                "{\"message\":{\"role\":\"assistant\",\"content\":\"the model answered\"},\
                  \"done\":false}\n\
                 {\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\
                  \"done_reason\":\"stop\"}\n"
                    .to_string()
            }
            _ => String::new(),
        };
        // a pull of this one starts and never goes on
        if path == "/api/pull" && String::from_utf8_lossy(&request).contains("stuck") {
            let _ = writer.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n\
                  {\"status\":\"pulling manifest\"}\n",
            );
            let _ = writer.flush();
            std::thread::sleep(REPLY_TIMEOUT * 2);
            return;
        }
        let status = if body.is_empty() {
            "404 Not Found"
        } else {
            "200 OK"
        };
        let response = format!(
            "HTTP/1.1 {status}\r\n\
             content-type: application/json\r\n\
             content-length: {}\r\n\
             \r\n{body}",
            body.len()
        );
        if writer.write_all(response.as_bytes()).is_err() || writer.flush().is_err() {
            return;
        }
    }
}

/// Point the fake home's config at the fake Ollama server.
fn write_config(home: &Path, port: u16) {
    let dir = home.join(".wizard");
    std::fs::create_dir_all(&dir).expect("create .wizard dir");
    std::fs::write(
        dir.join("config.toml"),
        format!(
            "[[providers]]\n\
             name = \"fake\"\n\
             kind = \"ollama\"\n\
             base_url = \"http://127.0.0.1:{port}\"\n\
             model = \"fake-model:test\"\n"
        ),
    )
    .expect("write config.toml");
}

#[test]
fn acp_writes_nothing_to_stdout_that_is_not_json_rpc() {
    let home = TempDir::new();
    let port = spawn_fake_ollama();
    write_config(&home.0, port);

    let mut child = Command::new(env!("CARGO_BIN_EXE_wizard"))
        .arg("acp")
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env_remove("WIZARD_MODEL")
        .env_remove("WIZARD_OLLAMA_HOST")
        .env_remove("WIZARD_LLAMACPP_HOST")
        .env_remove("WIZARD_GGUF_PATH")
        .env_remove("WIZARD_SYSTEM_PROMPT")
        .env_remove("WIZARD_HARNESS_DIR")
        .current_dir(&home.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("wizard acp starts");

    // Read stdout on its own thread: the child stays alive (its stdin is
    // still open) so nothing here may block on EOF.
    let stdout = child.stdout.take().expect("piped stdout");
    let (lines_tx, lines_rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { return };
            if lines_tx.send(line).is_err() {
                return;
            }
        }
    });
    // Killed on drop from here on, however the assertions below go.
    let mut server = Server(child);

    let cwd = home.0.display().to_string().replace('\\', "\\\\");
    let mut stdin = server.0.stdin.take().expect("piped stdin");
    stdin
        .write_all(
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\
                  \"params\":{{\"protocolVersion\":1,\"clientCapabilities\":{{}}}}}}\n\
                 {{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/new\",\
                  \"params\":{{\"cwd\":\"{cwd}\",\"mcpServers\":[]}}}}\n"
            )
            .as_bytes(),
        )
        .expect("write requests");
    stdin.flush().expect("flush requests");

    // Collect until both responses have landed. A bare line is not a
    // response, so a corrupting `println!` shows up here as an extra entry
    // rather than as a timeout.
    let mut lines = Vec::new();
    let mut replies = HashMap::new();
    while replies.len() < 2 {
        let line = lines_rx.recv_timeout(REPLY_TIMEOUT).unwrap_or_else(|err| {
            panic!(
                "no reply from `wizard acp` ({err}); stdout so far:\n{}",
                lines.join("\n")
            )
        });
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line)
            && let Some(id) = value.get("id").and_then(serde_json::Value::as_u64)
            && (value.get("result").is_some() || value.get("error").is_some())
        {
            replies.insert(id, value);
        }
        lines.push(line);
    }

    // Every line is a JSON-RPC frame: parseable, an object, `jsonrpc: "2.0"`.
    for line in &lines {
        let value: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|err| panic!("stdout carried a non-JSON line ({err}): {line:?}"));
        assert_eq!(
            value.get("jsonrpc").and_then(serde_json::Value::as_str),
            Some("2.0"),
            "stdout carried JSON that is not a JSON-RPC frame: {line}"
        );
    }

    // And the run really did reach the agent build, so the two `println!`s
    // this test exists to catch were both on the path it just walked.
    let session = replies.get(&2).expect("session/new answered");
    assert!(
        session.get("result").is_some(),
        "session/new must succeed against the fake provider, got: {session}"
    );

    // The notices did not vanish — they moved to stderr.
    let _ = server.0.kill();
    let mut stderr = String::new();
    if let Some(mut pipe) = server.0.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    assert!(
        stderr.contains("using the JSON tool protocol"),
        "the tool-protocol notice belongs on stderr, not stdout:\n{stderr}"
    );
}

/// Send one JSON-RPC request and wait for the reply with its id, skipping
/// notifications and any other reply in between.
fn request(
    stdin: &mut impl Write,
    lines: &mpsc::Receiver<String>,
    id: u64,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let frame = serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    writeln!(stdin, "{frame}").expect("write request");
    stdin.flush().expect("flush request");
    loop {
        let line = lines
            .recv_timeout(REPLY_TIMEOUT)
            .unwrap_or_else(|err| panic!("no reply to {method} ({err})"));
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if value.get("id").and_then(serde_json::Value::as_u64) == Some(id) {
            return value;
        }
    }
}

/// The option with `id` out of a `configOptions` array.
fn option<'a>(options: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    options
        .as_array()
        .and_then(|options| options.iter().find(|option| option["id"] == id))
        .unwrap_or_else(|| panic!("no {id} option in {options}"))
}

/// `wizard --permission-mode default` starts the look, and the look's `wizard acp` has to ask:
/// the flag reaches it as `WIZARD_RUN_PERMISSION_MODE`. Without it permissions are off and the
/// session offers no `permission_mode` option at all.
#[cfg(unix)]
#[test]
fn acp_asks_when_the_run_names_a_permission_mode() {
    let home = TempDir::new();
    let port = spawn_fake_ollama();
    write_config(&home.0, port);
    let mut modes = Vec::new();
    let mut afterwards = None;
    for run_mode in [None, Some("default")] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_wizard"));
        cmd.arg("acp")
            .env("HOME", &home.0)
            .env("USERPROFILE", &home.0)
            .env_remove("WIZARD_HOME")
            .env_remove("WIZARD_RUN_PERMISSION_MODE")
            .current_dir(&home.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(mode) = run_mode {
            cmd.env("WIZARD_RUN_PERMISSION_MODE", mode);
        }
        let mut child = cmd.spawn().expect("wizard acp starts");
        let stdout = child.stdout.take().expect("piped stdout");
        let (lines_tx, lines) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if lines_tx.send(line).is_err() {
                    return;
                }
            }
        });
        let mut server = Server(child);
        let mut stdin = server.0.stdin.take().expect("piped stdin");
        request(
            &mut stdin,
            &lines,
            1,
            "initialize",
            serde_json::json!({"protocolVersion": 1, "clientCapabilities": {}}),
        );
        let session = request(
            &mut stdin,
            &lines,
            2,
            "session/new",
            serde_json::json!({"cwd": home.0.display().to_string(), "mcpServers": []}),
        );
        let options = session["result"]["configOptions"]
            .as_array()
            .expect("config options");
        modes.push(
            options
                .iter()
                .find(|o| o["id"] == "permission_mode")
                .map(|o| o["currentValue"].clone()),
        );
        if run_mode.is_none() {
            // Shift+Tab's first stop in a look: asking is turned on from the session
            let set = request(
                &mut stdin,
                &lines,
                3,
                "session/set_config_option",
                serde_json::json!({"sessionId": session["result"]["sessionId"], "configId": "permission_mode", "value": "default"}),
            );
            afterwards = Some(
                option(&set["result"]["configOptions"], "permission_mode")["currentValue"].clone(),
            );
        }
    }
    assert_eq!(modes, [None, Some(serde_json::json!("default"))]);
    assert_eq!(afterwards, Some(serde_json::json!("default")));
}

/// With rules and no mode named, a call no rule matches runs without asking, so the mode a
/// look shows must not be the one that asks, and `/permissions` says the same.
#[cfg(unix)]
#[test]
fn acp_names_a_rules_only_session_by_what_it_does() {
    let home = TempDir::new();
    let port = spawn_fake_ollama();
    write_config(&home.0, port);
    std::fs::write(
        home.0.join(".wizard").join("settings.json"),
        r#"{"permissions":{"deny":["Bash(git push:*)"]}}"#,
    )
    .expect("settings");
    let mut child = Command::new(env!("CARGO_BIN_EXE_wizard"))
        .arg("acp")
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env_remove("WIZARD_HOME")
        .env_remove("WIZARD_RUN_PERMISSION_MODE")
        .current_dir(&home.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("wizard acp starts");
    let stdout = child.stdout.take().expect("piped stdout");
    let (lines_tx, lines) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { return };
            if lines_tx.send(line).is_err() {
                return;
            }
        }
    });
    let mut server = Server(child);
    let mut stdin = server.0.stdin.take().expect("piped stdin");
    request(
        &mut stdin,
        &lines,
        1,
        "initialize",
        serde_json::json!({"protocolVersion": 1, "clientCapabilities": {}}),
    );
    let session = request(
        &mut stdin,
        &lines,
        2,
        "session/new",
        serde_json::json!({"cwd": home.0.display().to_string(), "mcpServers": []}),
    );
    assert_eq!(
        option(&session["result"]["configOptions"], "permission_mode")["currentValue"],
        "bypassPermissions"
    );
}

/// A client picks the model and effort per session through config
/// options, and a session it only opened to read them leaves no file behind
/// when the server is stopped the way Zeron stops it (SIGTERM).
#[cfg(unix)]
#[test]
fn acp_sessions_offer_model_options_and_probes_leave_no_file() {
    let home = TempDir::new();
    let port = spawn_fake_ollama();
    write_config(&home.0, port);

    let mut child = Command::new(env!("CARGO_BIN_EXE_wizard"))
        .arg("acp")
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env_remove("WIZARD_HOME")
        .env_remove("WIZARD_MODEL")
        .env_remove("WIZARD_OLLAMA_HOST")
        .env_remove("WIZARD_LLAMACPP_HOST")
        .env_remove("WIZARD_GGUF_PATH")
        .env_remove("WIZARD_SYSTEM_PROMPT")
        .env_remove("WIZARD_HARNESS_DIR")
        .current_dir(&home.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("wizard acp starts");
    let stdout = child.stdout.take().expect("piped stdout");
    let (lines_tx, lines) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { return };
            if lines_tx.send(line).is_err() {
                return;
            }
        }
    });
    let mut server = Server(child);
    let mut stdin = server.0.stdin.take().expect("piped stdin");
    let cwd = home.0.display().to_string();

    request(
        &mut stdin,
        &lines,
        1,
        "initialize",
        serde_json::json!({"protocolVersion": 1, "clientCapabilities": {}}),
    );
    let session = request(
        &mut stdin,
        &lines,
        2,
        "session/new",
        serde_json::json!({"cwd": cwd, "mcpServers": []}),
    );
    let result = &session["result"];
    let session_id = result["sessionId"]
        .as_str()
        .expect("a session id")
        .to_string();
    let options = &result["configOptions"];
    let model = option(options, "model");
    assert_eq!(model["category"], "model");
    assert_eq!(model["currentValue"], "fake/fake-model:test");
    assert_eq!(model["options"][0]["value"], "fake/fake-model:test");
    let effort = option(options, "thought_level");
    assert_eq!(effort["category"], "thought_level");
    assert_eq!(effort["currentValue"], "default");
    assert!(
        !options
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["id"] == "wizard_mode")
    );

    let sessions = home.0.join(".wizard").join("sessions");
    let files = || {
        std::fs::read_dir(&sessions)
            .map(|dir| dir.flatten().count())
            .unwrap_or(0)
    };
    assert_eq!(files(), 1, "session/new creates its file");

    // Effort applies in place; the answer carries the new state.
    let set = request(
        &mut stdin,
        &lines,
        3,
        "session/set_config_option",
        serde_json::json!({"sessionId": session_id, "configId": "thought_level", "value": "high"}),
    );
    assert_eq!(
        option(&set["result"]["configOptions"], "thought_level")["currentValue"],
        "high"
    );

    // A model on a configured provider rebuilds the session's agent onto it,
    // even one the provider never listed.
    let set = request(
        &mut stdin,
        &lines,
        4,
        "session/set_config_option",
        serde_json::json!({"sessionId": session_id, "configId": "model", "value": "fake/other-model:test"}),
    );
    let model = option(&set["result"]["configOptions"], "model");
    assert_eq!(model["currentValue"], "fake/other-model:test");
    assert_eq!(
        option(&set["result"]["configOptions"], "thought_level")["currentValue"],
        "high",
        "a model switch keeps the effort"
    );

    // A provider that is not configured is refused.
    let refused = request(
        &mut stdin,
        &lines,
        5,
        "session/set_config_option",
        serde_json::json!({"sessionId": session_id, "configId": "model", "value": "nowhere/gpt-5"}),
    );
    assert!(refused.get("error").is_some(), "{refused}");

    // Stopped the way process supervisors stop it: the session nothing was
    // said in is removed on the way out.
    // SAFETY: signalling our own child by pid.
    unsafe { libc::kill(server.0.id() as i32, libc::SIGTERM) };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if server.0.try_wait().expect("wait").is_some() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "wizard acp did not exit on SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(files(), 0, "an unprompted session leaves no file");
}

fn initialized_server(
    home: &TempDir,
) -> (Server, std::process::ChildStdin, mpsc::Receiver<String>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_wizard"))
        .arg("acp")
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env_remove("WIZARD_HOME")
        .env_remove("WIZARD_MODEL")
        .env_remove("WIZARD_SYSTEM_PROMPT")
        .env_remove("WIZARD_HARNESS_DIR")
        .current_dir(&home.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("wizard acp starts");
    let stdout = child.stdout.take().expect("piped stdout");
    let (lines_tx, lines) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { return };
            if lines_tx.send(line).is_err() {
                return;
            }
        }
    });
    let mut server = Server(child);
    let mut stdin = server.0.stdin.take().expect("piped stdin");

    request(
        &mut stdin,
        &lines,
        1,
        "initialize",
        serde_json::json!({"protocolVersion": 1, "clientCapabilities": {}}),
    );
    (server, stdin, lines)
}

#[cfg(unix)]
#[test]
fn listing_sessions_skips_mcp() {
    let home = TempDir::new();
    write_config(&home.0, spawn_fake_ollama());
    std::fs::write(
        home.0.join(".wizard/mcp.toml"),
        r#"[[server]]
name = "probe"
transport = "stdio"
command = "sh"
args = ["-c", "touch mcp-started"]
"#,
    )
    .unwrap();
    let (_server, mut stdin, lines) = initialized_server(&home);
    let cwd = &home.0;
    let list = request(
        &mut stdin,
        &lines,
        2,
        "session/list",
        serde_json::json!({"cwd": cwd}),
    );
    assert!(list["result"]["sessions"].is_array(), "{list}");
    let marker = cwd.join("mcp-started");
    assert!(!marker.exists(), "listing sessions started a tool server");
    let new = request(
        &mut stdin,
        &lines,
        3,
        "session/new",
        serde_json::json!({"cwd": cwd, "mcpServers": []}),
    );
    assert!(new["result"]["sessionId"].is_string(), "{new}");
    assert!(marker.exists(), "a real session must still connect MCP");
}

/// Start `wizard acp` in `home`, initialize it and ask for a session:
/// the server, its pipes, and the reply to `session/new`.
fn new_session_in(
    home: &TempDir,
) -> (
    Server,
    std::process::ChildStdin,
    mpsc::Receiver<String>,
    serde_json::Value,
) {
    let (server, mut stdin, lines) = initialized_server(home);
    let cwd = home.0.display().to_string();
    let session = request(
        &mut stdin,
        &lines,
        2,
        "session/new",
        serde_json::json!({"cwd": cwd, "mcpServers": []}),
    );
    (server, stdin, lines, session)
}

/// A model that has to be downloaded first is said to the client, which can give up on it and
/// still gets its session.
#[test]
fn acp_tells_the_client_about_a_download_and_stops_it_when_asked() {
    let home = TempDir::new();
    write_config(&home.0, spawn_fake_ollama());
    let path = home.0.join(".wizard").join("config.toml");
    let config = std::fs::read_to_string(&path).expect("config");
    std::fs::write(&path, config.replace("fake-model:test", "stuck:test")).expect("config");
    let (_server, mut stdin, lines) = initialized_server(&home);
    let new = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
        "params": {"cwd": home.0, "mcpServers": []}});
    writeln!(stdin, "{new}").expect("write request");

    let next = || -> serde_json::Value {
        let line = lines.recv_timeout(REPLY_TIMEOUT).expect("a line in time");
        serde_json::from_str(&line).expect("JSON-RPC")
    };
    loop {
        let message = next();
        assert_ne!(message["id"], 2, "answered while it was downloading");
        if message["method"] == "_wizard/loading" && message["params"]["text"] == "pulling manifest"
        {
            break;
        }
    }
    let stop =
        serde_json::json!({"jsonrpc": "2.0", "method": "_wizard/stop_loading", "params": {}});
    writeln!(stdin, "{stop}").expect("write notification");
    let mut told = false;
    loop {
        let message = next();
        let text = message["params"]["text"].as_str().unwrap_or_default();
        told |= text.starts_with("stopped getting the local model ready");
        if message["id"] == 2 {
            assert!(message["result"]["sessionId"].is_string(), "{message}");
            break;
        }
    }
    assert!(told);
}

/// So is one picked in an open session: giving up keeps the model it had, and a prompt sent
/// behind the pick waits for that.
#[test]
fn acp_stops_a_change_to_a_model_that_is_downloading() {
    let home = TempDir::new();
    write_config(&home.0, spawn_fake_ollama());
    let (_server, mut stdin, lines, opened) = new_session_in(&home);
    let session = opened["result"]["sessionId"].clone();
    let pick = serde_json::json!({"jsonrpc": "2.0", "id": 10, "method": "session/set_config_option",
        "params": {"sessionId": session, "configId": "model", "value": "fake/stuck:test"}});
    let command = serde_json::json!({"jsonrpc": "2.0", "id": 20, "method": "session/prompt",
        "params": {"sessionId": session, "prompt": [{"type": "text", "text": "/model stuck:test"}]}});
    for change in [pick, command] {
        writeln!(stdin, "{change}").expect("write request");
        if change["id"] == 10 {
            let prompt = serde_json::json!({"jsonrpc": "2.0", "id": 11, "method": "session/prompt",
                "params": {"sessionId": session, "prompt": [{"type": "text", "text": "hello"}]}});
            writeln!(stdin, "{prompt}").expect("write request");
        }
        let last = if change["id"] == 10 { 11 } else { 20 };
        let mut said = String::new();
        loop {
            let line = lines.recv_timeout(REPLY_TIMEOUT).expect("a line in time");
            let message: serde_json::Value = serde_json::from_str(&line).expect("JSON-RPC");
            if message["params"]["text"] == "pulling manifest" {
                assert!(said.is_empty(), "answered while it was downloading: {said}");
                let stop = serde_json::json!({"jsonrpc": "2.0",
                    "method": "_wizard/stop_loading", "params": {}});
                writeln!(stdin, "{stop}").expect("write notification");
            }
            if message["id"] == 10 {
                said.push_str(&message["error"].to_string());
            }
            if let Some(text) = message["params"]["update"]["content"]["text"].as_str() {
                said.push_str(text);
            }
            if message["id"] == last {
                assert!(message["result"].is_object(), "{message}");
                break;
            }
        }
        assert!(
            said.contains("stopped getting the local model ready"),
            "{said}"
        );
        assert_eq!(said.contains("the model answered"), last == 11, "{said}");
    }
}

/// A mistyped `active_provider` falls back to another provider, and the
/// session says so before anything is sent.
#[test]
fn acp_says_when_the_active_provider_is_not_configured() {
    let home = TempDir::new();
    write_config(&home.0, spawn_fake_ollama());
    let path = home.0.join(".wizard").join("config.toml");
    let config = std::fs::read_to_string(&path).expect("config");
    std::fs::write(&path, format!("active_provider = \"fkae\"\n{config}")).expect("config");

    let (_server, _stdin, lines, _session) = new_session_in(&home);
    let update = loop {
        let line = lines.recv_timeout(REPLY_TIMEOUT).expect("a warning");
        let value: serde_json::Value = serde_json::from_str(&line).expect("a JSON frame");
        let update = value["params"]["update"].clone();
        if update["sessionUpdate"] == "agent_message_chunk" {
            break update;
        }
    };
    assert_eq!(
        update["content"]["text"],
        "[wizard] active_provider \"fkae\" is not a provider in config.toml, using \"fake\" \
         (there are: fake)"
    );
    assert_eq!(update["_meta"]["wizard"]["level"], "warning");
}

/// A provider whose sign-in is gone still gets its session, and the first
/// prompt is answered with what is wrong and how to fix it. `session/new`
/// used to fail there, which left a look with a dead screen: no session, so
/// no `/provider` to switch away with.
#[test]
fn acp_a_signed_out_provider_gets_a_session_that_says_what_to_do() {
    let home = TempDir::new();
    let dir = home.0.join(".wizard");
    std::fs::create_dir_all(&dir).expect("create .wizard dir");
    // An account sign-in with no `xai_oauth.json` beside it: signed out.
    std::fs::write(
        dir.join("config.toml"),
        "[[providers]]\n\
         name = \"xai-oauth\"\n\
         kind = \"xaioauth\"\n\
         base_url = \"https://api.x.ai/v1\"\n\
         model = \"grok-4.6\"\n",
    )
    .expect("write config.toml");

    let (_server, mut stdin, lines, session) = new_session_in(&home);
    let session_id = session["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("session/new must succeed while signed out, got: {session}"));

    let frame = serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": {
        "sessionId": session_id,
        "prompt": [{"type": "text", "text": "hello"}],
    }});
    writeln!(stdin, "{frame}").expect("write request");
    stdin.flush().expect("flush request");
    let mut said = String::new();
    loop {
        let line = lines
            .recv_timeout(REPLY_TIMEOUT)
            .expect("an answer to the prompt");
        let value: serde_json::Value = serde_json::from_str(&line).expect("a JSON frame");
        if value["id"] == 3 {
            assert_eq!(value["result"]["stopReason"], "end_turn", "{value}");
            break;
        }
        let update = &value["params"]["update"];
        if update["sessionUpdate"] == "agent_message_chunk" {
            said.push_str(update["content"]["text"].as_str().unwrap_or_default());
        }
    }
    assert!(
        said.starts_with("xai-oauth is signed out: wizard --login xai\n\nconfigured providers:"),
        "the answer should say what is wrong and how to fix it, got: {said}"
    );
    assert!(said.contains("/provider add <name> [key]"), "{said}");
}

/// A prompt that fails is answered with an error. It used to be logged and
/// dropped, so the editor waited on a request nothing would ever answer.
#[test]
fn acp_a_failed_prompt_is_answered_with_an_error() {
    let home = TempDir::new();
    let (_server, mut stdin, lines, _session) = new_session_in(&home);
    let frame = serde_json::json!({"jsonrpc": "2.0", "id": 7, "method": "session/prompt", "params": {
        "sessionId": "no-such-session",
        "prompt": [{"type": "text", "text": "hello"}],
    }});
    writeln!(stdin, "{frame}").expect("write request");
    stdin.flush().expect("flush request");
    loop {
        let line = lines
            .recv_timeout(REPLY_TIMEOUT)
            .expect("an answer to the prompt");
        let value: serde_json::Value = serde_json::from_str(&line).expect("a JSON frame");
        if value["id"] == 7 {
            assert!(value["error"]["code"].is_i64(), "{value}");
            break;
        }
    }
}

/// A session that cannot start says why. The client has only the error it is
/// sent: a bare "Internal error" left Wizard GUI with nothing to show but the
/// code.
#[test]
fn acp_session_new_failure_carries_the_reason() {
    let home = TempDir::new();
    let dir = home.0.join(".wizard");
    std::fs::create_dir_all(&dir).expect("create .wizard dir");
    // A kind no backend in this build answers to: nothing to build.
    std::fs::write(
        dir.join("config.toml"),
        "[[providers]]\n\
         name = \"typo\"\n\
         kind = \"opneai\"\n\
         base_url = \"https://api.openai.com/v1\"\n\
         model = \"m\"\n",
    )
    .expect("write config.toml");

    let (_server, _stdin, _lines, session) = new_session_in(&home);
    let error = session
        .get("error")
        .unwrap_or_else(|| panic!("session/new must fail on an unknown kind, got: {session}"));
    assert_eq!(error["code"], -32603, "{error}");
    let detail = error["data"].as_str().unwrap_or_default();
    assert!(
        detail.contains("unknown provider kind 'opneai'"),
        "the error should say what is wrong, got: {error}"
    );
}

/// A `wizard acp` on a fake Ollama that records model turns, initialized and
/// with one session open.
struct AcpSession {
    // Field order is drop order: stdin closes before the server is killed.
    stdin: std::process::ChildStdin,
    lines: mpsc::Receiver<String>,
    session_id: String,
    /// The `initialize` reply.
    initialized: serde_json::Value,
    chats: Chats,
    next_id: u64,
    _server: Server,
    _home: TempDir,
}

impl AcpSession {
    fn start(tag: &str) -> Self {
        Self::start_with(tag, serde_json::Value::Null)
    }

    /// [`Self::start`] with `meta` as `initialize`'s `_meta`.
    fn start_with(tag: &str, meta: serde_json::Value) -> Self {
        Self::start_in(tag, meta, |_, _| ())
    }

    /// [`Self::start_with`], with `setup` run on the home directory before wizard starts.
    fn start_in(
        tag: &str,
        meta: serde_json::Value,
        setup: impl FnOnce(&Path, &mut Command),
    ) -> Self {
        let home = TempDir(
            std::env::temp_dir().join(format!("wizard-acp-itest-{tag}-{}", std::process::id())),
        );
        std::fs::create_dir_all(&home.0).expect("create temp dir");
        let (port, chats) = spawn_recording_ollama();
        write_config(&home.0, port);
        let mut acp = Self::spawn(home, chats, meta, setup);
        let cwd = acp._home.0.display().to_string();
        let (reply, _) = acp.call(
            "session/new",
            serde_json::json!({"cwd": cwd, "mcpServers": []}),
        );
        acp.session_id = reply["result"]["sessionId"]
            .as_str()
            .expect("a session id")
            .to_string();
        acp
    }

    /// Start `wizard acp` over `home` and initialize it, with no session.
    fn spawn(
        home: TempDir,
        chats: Chats,
        meta: serde_json::Value,
        setup: impl FnOnce(&Path, &mut Command),
    ) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_wizard"));
        setup(&home.0, &mut cmd);
        let mut child = cmd
            .arg("acp")
            .env("HOME", &home.0)
            .env("USERPROFILE", &home.0)
            .env_remove("WIZARD_HOME")
            .env_remove("WIZARD_MODEL")
            .env_remove("WIZARD_OLLAMA_HOST")
            .env_remove("WIZARD_LLAMACPP_HOST")
            .env_remove("WIZARD_GGUF_PATH")
            .env_remove("WIZARD_SYSTEM_PROMPT")
            .env_remove("WIZARD_HARNESS_DIR")
            .current_dir(&home.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("wizard acp starts");
        let stdout = child.stdout.take().expect("piped stdout");
        let (lines_tx, lines) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if lines_tx.send(line).is_err() {
                    return;
                }
            }
        });
        let mut server = Server(child);
        let stdin = server.0.stdin.take().expect("piped stdin");
        let mut acp = Self {
            stdin,
            lines,
            session_id: String::new(),
            initialized: serde_json::Value::Null,
            chats,
            next_id: 1,
            _server: server,
            _home: home,
        };
        acp.initialized = acp
            .call(
                "initialize",
                serde_json::json!({"protocolVersion": 1, "clientCapabilities": {}, "_meta": meta}),
            )
            .0;
        acp
    }

    /// Quit, then open the session again in a new `wizard acp`.
    fn reopen(self) -> (Self, Vec<serde_json::Value>) {
        let Self {
            stdin,
            mut _server,
            _home,
            chats,
            session_id,
            ..
        } = self;
        drop(stdin);
        wait_until("wizard acp to exit", || {
            _server.0.try_wait().unwrap().is_some()
        });
        let mut acp = Self::spawn(_home, chats, serde_json::Value::Null, |_, _| ());
        let cwd = acp._home.0.display().to_string();
        let (reply, updates) = acp.call(
            "session/load",
            serde_json::json!({"sessionId": session_id, "cwd": cwd, "mcpServers": []}),
        );
        assert!(reply["error"].is_null(), "session/load: {reply}");
        acp.session_id = session_id;
        (acp, updates)
    }

    /// Run `command` as a `!` line and move it to the background.
    fn background(&mut self, command: &str) {
        let frame = serde_json::json!({"jsonrpc": "2.0", "id": 900, "method": "session/prompt", "params": {
            "sessionId": self.session_id,
            "prompt": [{"type": "text", "text": command}],
            "_meta": {"wizard": {"shell": true}},
        }});
        writeln!(self.stdin, "{frame}").expect("write prompt");
        assert_eq!(self.update("tool_call")["kind"], "execute");
        let press = serde_json::json!({"jsonrpc": "2.0", "method": "_wizard/background",
            "params": {"sessionId": self.session_id}});
        writeln!(self.stdin, "{press}").expect("write notification");
        while self.next_frame("the backgrounded command")["id"] != 900 {}
    }

    /// Send a request; return its reply and the notifications before it.
    fn call(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> (serde_json::Value, Vec<serde_json::Value>) {
        let id = self.next_id;
        self.next_id += 1;
        let frame =
            serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(self.stdin, "{frame}").expect("write request");
        self.stdin.flush().expect("flush request");
        let mut notifications = Vec::new();
        loop {
            let value = self.next_frame(method);
            if value.get("id").and_then(serde_json::Value::as_u64) == Some(id) {
                return (value, notifications);
            }
            notifications.push(value);
        }
    }

    fn next_frame(&self, waiting_on: &str) -> serde_json::Value {
        let line = self
            .lines
            .recv_timeout(REPLY_TIMEOUT)
            .unwrap_or_else(|err| panic!("nothing from wizard acp during {waiting_on} ({err})"));
        serde_json::from_str(&line).unwrap_or_else(|err| panic!("non-JSON line ({err}): {line}"))
    }

    /// The next `session/update` of `kind`, skipping any other frame.
    fn update(&self, kind: &str) -> serde_json::Value {
        loop {
            let value = self.next_frame(kind);
            let update = &value["params"]["update"];
            if update["sessionUpdate"] == kind {
                return update.clone();
            }
        }
    }

    /// Prompt with `text`; return the stop reason and the updates it sent.
    fn prompt(&mut self, text: &str) -> (String, Vec<serde_json::Value>) {
        let params = serde_json::json!({
            "sessionId": self.session_id,
            "prompt": [{"type": "text", "text": text}],
        });
        let (reply, notifications) = self.call("session/prompt", params);
        let stop = reply["result"]["stopReason"]
            .as_str()
            .unwrap_or_else(|| panic!("{text} was answered with {reply}"))
            .to_string();
        let updates = notifications
            .into_iter()
            .map(|value| value["params"]["update"].clone())
            .collect();
        (stop, updates)
    }

    /// Run `command` as a `!` line.
    fn shell(&mut self, command: &str) -> (serde_json::Value, Vec<serde_json::Value>) {
        let params = serde_json::json!({
            "sessionId": self.session_id,
            "prompt": [{"type": "text", "text": command}],
            "_meta": {"wizard": {"shell": true}},
        });
        self.call("session/prompt", params)
    }

    fn model_turns(&self) -> Vec<String> {
        self.chats.lock().expect("chats lock").clone()
    }
}

/// The text of every `agent_message_chunk` in `updates`, joined.
fn said(updates: &[serde_json::Value]) -> String {
    updates
        .iter()
        .filter(|update| update["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|update| update["content"]["text"].as_str())
        .collect()
}

/// A new session tells the client which slash commands it runs, and leaves
/// out the ones that need the terminal.
#[test]
fn acp_advertises_the_commands_it_runs() {
    let acp = AcpSession::start("advertise");
    let update = acp.update("available_commands_update");
    let commands = update["availableCommands"]
        .as_array()
        .expect("a command list");
    let names: Vec<&str> = commands
        .iter()
        .filter_map(|command| command["name"].as_str())
        .collect();
    for expected in [
        "model", "effort", "plan", "compact", "diff", "usage", "memory", "ultra", "fusion",
        "rewind", "todos", "agents", "provider", "help", "ui",
    ] {
        assert!(
            names.contains(&expected),
            "/{expected} not advertised: {names:?}"
        );
    }
    for terminal_only in [
        "mode",
        "genie",
        "chat",
        "sovereign",
        "vim",
        "view",
        "settings",
        "dashboard",
        "quit",
        "resume",
    ] {
        assert!(
            !names.contains(&terminal_only),
            "/{terminal_only} advertised: {names:?}"
        );
    }
    let effort = commands
        .iter()
        .find(|command| command["name"] == "effort")
        .expect("effort");
    assert_eq!(effort["input"]["hint"], "[low|medium|high|xhigh|default]");
    assert!(
        effort["description"]
            .as_str()
            .is_some_and(|d| !d.is_empty())
    );
}

/// `/ui` is how a full look gets back to the house TUI: it saves `[ui] skin`
/// without a model turn, and the `wizard` that started the look reads it when
/// the look quits.
#[test]
fn acp_ui_saves_the_look_wizard_starts_in() {
    let mut acp = AcpSession::start("ui");
    let file = acp._home.0.join(".wizard/config.toml");
    let mine = format!(
        "# keep me\nsomething_new = 1\n{}",
        std::fs::read_to_string(&file).expect("a config")
    );
    std::fs::write(&file, &mine).expect("write the config");
    let (stop, updates) = acp.prompt("/ui pi");
    assert_eq!(stop, "end_turn");
    let saved = said(&updates);
    assert!(saved.contains("[ui] skin = \"pi\""), "{saved}");
    let config = std::fs::read_to_string(acp._home.0.join(".wizard/config.toml"))
        .expect("the config is still there");
    assert!(config.contains("skin = \"pi\""), "{config}");
    assert!(
        config.starts_with(&mine),
        "the rest was rewritten:\n{config}"
    );
    assert_eq!(config[mine.len()..].trim(), "[ui]\nskin = \"pi\"");

    let (_, updates) = acp.prompt("/ui pi");
    assert_eq!(said(&updates), "already on the pi look");
    // a client that is not in a look's window is left no handoff
    let handoffs = std::fs::read_dir(acp._home.0.join(".wizard"))
        .expect("wizard dir")
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with("ui-handoff"))
        .count();
    assert_eq!(handoffs, 0);

    let (_, updates) = acp.prompt("/ui");
    let listing = said(&updates);
    assert!(listing.contains("● pi"), "{listing}");
    assert!(
        acp.model_turns().is_empty(),
        "a command is not a model turn"
    );
}

/// Another model is another agent over the same session, and what the old one left running
/// is the new one's.
#[test]
fn acp_model_switch_keeps_a_background_command() {
    let mut acp = AcpSession::start("switch-keeps");
    acp.background("sleep 119");
    let id = acp.session_id.clone();
    let (reply, _) = acp.call(
        "session/set_config_option",
        serde_json::json!({"sessionId": id, "configId": "model", "value": "fake/another"}),
    );
    assert!(reply["error"].is_null(), "{reply}");
    let (_, updates) = acp.prompt("/tasks");
    let listed = said(&updates);
    assert!(
        listed.contains("running") && listed.contains("sleep 119"),
        "{listed}"
    );
    let (_, updates) = acp.prompt("/model fake/third");
    assert!(
        said(&updates).contains("switched to model"),
        "{}",
        said(&updates)
    );
    let (_, updates) = acp.prompt("/tasks");
    assert!(said(&updates).contains("sleep 119"), "{}", said(&updates));
}

/// Switching looks ends what runs in the background, so `/ui` asks first, as
/// quitting does, and switches on the second go.
#[test]
fn acp_ui_asks_before_it_kills_a_background_command() {
    let meta = serde_json::json!({"wizard": {"tasks": true}});
    let mut acp = AcpSession::start_with("ui-kills", meta);
    acp.background("sleep 120");
    let config = acp._home.0.join(".wizard/config.toml");

    let (_, updates) = acp.prompt("/ui pi");
    let warning = said(&updates);
    assert!(
        warning.contains("kills the background command that is still running"),
        "{warning}"
    );
    assert!(
        !std::fs::read_to_string(&config).unwrap().contains("skin"),
        "nothing is saved before the second /ui"
    );

    let (_, updates) = acp.prompt("/ui pi");
    assert!(said(&updates).starts_with("saved [ui] skin = \"pi\""));
}

/// `/ui` goes by the look its window is in, not by `[ui] skin`, which every window writes, and
/// leaves the handoff where that window's `wizard` waits for it.
#[test]
fn acp_ui_is_about_the_window_it_is_typed_in() {
    let mut acp = AcpSession::start_in("ui-window", serde_json::Value::Null, |home, command| {
        let config = home.join(".wizard/config.toml");
        let mut text = std::fs::read_to_string(&config).expect("a config");
        text.push_str("[ui]\nskin = \"codex\"\n");
        std::fs::write(&config, text).expect("write the config");
        command
            .env("WIZARD_UI_LOOK", "pi")
            .env("WIZARD_UI_HANDOFF", home.join("window.json"));
    });
    let place = acp._home.0.join("window.json");

    let (_, updates) = acp.prompt("/ui pi");
    assert_eq!(said(&updates), "already on the pi look");
    let (_, updates) = acp.prompt("/ui");
    assert!(said(&updates).contains("● pi"), "{}", said(&updates));

    let (_, updates) = acp.prompt("/ui codex");
    assert!(said(&updates).starts_with("saved [ui] skin = \"codex\""));
    let left: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&place).expect("a handoff")).expect("json");
    assert_eq!(left["look"], "codex");

    // what a session runs is not another window of this wizard
    let (_, updates) = acp.shell("echo window=[$WIZARD_UI_HANDOFF$WIZARD_UI_LOOK]");
    let updates = serde_json::to_string(&updates).unwrap();
    assert!(updates.contains("window=[]"), "{updates}");
}

/// A `/ui` typed during a turn asks too: the look quits, and the turn with it.
#[test]
fn acp_ui_asks_before_it_stops_a_running_turn() {
    let meta = serde_json::json!({"wizard": {"tasks": true}});
    let mut acp = AcpSession::start_with("ui-stops", meta);
    let running = serde_json::json!({"jsonrpc": "2.0", "id": 900, "method": "session/prompt", "params": {
        "sessionId": acp.session_id,
        "prompt": [{"type": "text", "text": "sleep 121"}],
        "_meta": {"wizard": {"shell": true}},
    }});
    writeln!(acp.stdin, "{running}").expect("write prompt");
    assert_eq!(acp.update("tool_call")["kind"], "execute");
    let (_, updates) = acp.prompt("/ui pi");
    assert_eq!(
        said(&updates).trim(),
        "switching to pi stops the reply in progress. /ui pi again to switch."
    );
    let (_, updates) = acp.prompt("/ui pi");
    assert!(said(&updates).starts_with("saved [ui] skin = \"pi\""));
}

/// A background command the earlier process never reported is over: the
/// replay says so, and the model is told once.
#[test]
fn acp_load_says_a_background_command_ended_with_wizard() {
    let mut acp = AcpSession::start("left-running");
    acp.background("sleep 120");

    let (acp, replayed) = acp.reopen();
    let replayed = serde_json::to_string(&replayed).unwrap();
    assert!(replayed.contains("ended when Wizard quit"), "{replayed}");

    let (mut acp, _) = acp.reopen();
    acp.prompt("hello");
    let turns = acp.model_turns();
    let turn = turns.last().expect("a model turn");
    assert_eq!(
        turn.matches("[background task #1 ended when Wizard quit] sleep 120")
            .count(),
        1,
        "{turn}"
    );
}

/// While another Wizard has the session open, its background work goes on, and whoever opens the
/// session a second time is not told that it ended. Not until it has.
#[test]
fn acp_load_beside_the_wizard_that_runs_the_work_says_so() {
    let mut acp = AcpSession::start("open-twice");
    acp.background("sleep 122");
    let home = acp._home.0.clone();
    let load = |id: &str| {
        let home = TempDir(home.clone());
        let mut beside =
            AcpSession::spawn(home, Chats::default(), serde_json::Value::Null, |_, _| ());
        let cwd = beside._home.0.display().to_string();
        let (reply, updates) = beside.call(
            "session/load",
            serde_json::json!({"sessionId": id, "cwd": cwd, "mcpServers": []}),
        );
        assert!(reply["error"].is_null(), "session/load: {reply}");
        // the directory is still the first one's
        std::mem::forget(std::mem::replace(
            &mut beside._home,
            TempDir(PathBuf::new()),
        ));
        serde_json::to_string(&updates).unwrap()
    };
    let file = home.join(format!(".wizard/sessions/{}.jsonl", acp.session_id));
    let count = |what: &str| {
        std::fs::read_to_string(&file)
            .unwrap()
            .matches(what)
            .count()
    };
    for _ in 0..2 {
        assert!(!load(&acp.session_id).contains("ended when Wizard quit"));
    }
    assert_eq!(
        count("[background task #1 running in another Wizard when last heard of] sleep 122"),
        1
    );
    assert_eq!(count("ended when Wizard quit"), 0);

    let (_acp, replayed) = acp.reopen();
    assert!(
        serde_json::to_string(&replayed)
            .unwrap()
            .contains("ended when Wizard quit")
    );
    assert_eq!(
        count("[background task #1 ended when Wizard quit] sleep 122"),
        1
    );
}

/// The Wizard that runs the work ends it when it quits, and writes that down, whether or not
/// another still has the session open.
#[test]
fn acp_quitting_says_its_work_ended_though_the_session_is_open_elsewhere() {
    let mut owner = AcpSession::start("owner-quits");
    owner.background("sleep 123");
    let id = owner.session_id.clone();
    let home = owner._home.0.clone();
    let mut beside = AcpSession::spawn(
        TempDir(home.clone()),
        Chats::default(),
        serde_json::Value::Null,
        |_, _| (),
    );
    let cwd = home.display().to_string();
    let (reply, _) = beside.call(
        "session/load",
        serde_json::json!({"sessionId": id, "cwd": cwd, "mcpServers": []}),
    );
    assert!(reply["error"].is_null(), "session/load: {reply}");

    let AcpSession {
        stdin,
        mut _server,
        _home,
        ..
    } = owner;
    drop(stdin);
    wait_until("wizard acp to exit", || {
        _server.0.try_wait().unwrap().is_some()
    });
    let text = std::fs::read_to_string(home.join(format!(".wizard/sessions/{id}.jsonl"))).unwrap();
    assert_eq!(
        text.matches("[background task #1 ended when Wizard quit] sleep 123")
            .count(),
        1,
        "{text}"
    );
    // the directory is the owner's to remove
    std::mem::forget(std::mem::replace(
        &mut beside._home,
        TempDir(PathBuf::new()),
    ));
}

/// An OpenAI-compatible server that takes the key "good" alone. A prompt with "slowly" in it gets
/// the start of a reply and nothing more. Gives the port and the key of each chat request.
fn spawn_keyed_server() -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let keys = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&keys);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let seen = Arc::clone(&seen);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let (mut first, mut key, mut length) = (String::new(), String::new(), 0);
                reader.read_line(&mut first).expect("request line");
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).expect("header");
                    let (name, value) = line.split_once(':').unwrap_or((line.as_str(), ""));
                    match name.trim().to_ascii_lowercase().as_str() {
                        "" => break,
                        "content-length" => length = value.trim().parse().expect("a length"),
                        "authorization" => key = value.replace("Bearer", "").trim().to_string(),
                        _ => {}
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).expect("body");
                let body = String::from_utf8_lossy(&body).into_owned();
                let chat = first.contains("/chat/completions");
                if chat {
                    seen.lock().unwrap().push(key.clone());
                }
                let (status, kind, body) = if key != "good" {
                    let refusal = r#"{"error":{"message":"bad key","code":"invalid_api_key"}}"#;
                    ("401 Unauthorized", "application/json", refusal.to_string())
                } else if chat {
                    let text = match body.contains("slowly") {
                        true => "Once upon a time",
                        false => "done",
                    };
                    let mut sse = format!(
                        "data: {{\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\
                         \"model\":\"m\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{text}\"}},\
                         \"finish_reason\":null}}]}}\n\n"
                    );
                    if text == "done" {
                        sse.push_str("data: [DONE]\n\n");
                    }
                    ("200 OK", "text/event-stream", sse)
                } else {
                    let models = r#"{"object":"list","data":[{"id":"m","object":"model"}]}"#;
                    ("200 OK", "application/json", models.to_string())
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nConnection: close\r\n\r\n{body}"
                );
                let _ = stream.flush();
                if body.contains("Once upon") {
                    std::thread::sleep(Duration::from_secs(60));
                }
            });
        }
    });
    (port, keys)
}

/// A session on [`spawn_keyed_server`], which Wizard has the key `key` for.
fn start_keyed(tag: &str, port: u16, key: &str) -> AcpSession {
    AcpSession::start_in(tag, serde_json::Value::Null, |home, command| {
        std::fs::write(
            home.join(".wizard/config.toml"),
            format!(
                "model = \"m\"\nactive_provider = \"keyed\"\n\n[[providers]]\nname = \"keyed\"\n\
                 kind = \"openai\"\nbase_url = \"http://127.0.0.1:{port}/v1\"\n\
                 model = \"m\"\napi_key_env = \"KEYED_TEST_KEY\"\n\n\
                 [update]\nnotify = false\nauto = false\n"
            ),
        )
        .expect("config");
        command.env("KEYED_TEST_KEY", key);
    })
}

/// The advice a refused key gets, `/provider add <name> <key>`, mends the conversation it is
/// given in.
#[test]
fn acp_a_new_key_is_used_in_the_open_conversation() {
    let (port, keys) = spawn_keyed_server();
    let mut acp = start_keyed("new-key", port, "stale");
    let refused = acp.call(
        "session/prompt",
        serde_json::json!({"sessionId": acp.session_id, "prompt": [{"type": "text", "text": "hi"}]}),
    );
    let refused = format!("{refused:?}");
    assert!(refused.contains("/provider add keyed"), "{refused}");

    let (_, updates) = acp.prompt("/provider add keyed good");
    assert_eq!(
        said(&updates),
        "new key for keyed\n\nthis conversation uses it from now on"
    );
    let (stop, updates) = acp.prompt("hi again");
    assert_eq!(
        (stop.as_str(), said(&updates).as_str()),
        ("end_turn", "done")
    );
    assert_eq!(keys.lock().unwrap().last().unwrap(), "good");
}

#[cfg(unix)]
/// What the user had read of a reply is still there when its client went away before the end,
/// however it went.
#[test]
fn acp_keeps_a_reply_that_its_client_left_half_way() {
    let (port, _keys) = spawn_keyed_server();
    for hang_up in [false, true] {
        let mut acp = start_keyed(&format!("half-way-{hang_up}"), port, "good");
        let frame = serde_json::json!({"jsonrpc": "2.0", "id": 900, "method": "session/prompt", "params": {
            "sessionId": acp.session_id,
            "prompt": [{"type": "text", "text": "tell it slowly"}],
        }});
        writeln!(acp.stdin, "{frame}").expect("write prompt");
        let shown = acp.update("agent_message_chunk");
        assert_eq!(shown["content"]["text"], "Once upon a time");
        let file = acp
            ._home
            .0
            .join(format!(".wizard/sessions/{}.jsonl", acp.session_id));
        if hang_up {
            // SAFETY: signalling our own child by pid.
            unsafe { libc::kill(acp._server.0.id() as i32, libc::SIGHUP) };
            wait_until("wizard acp to exit", || {
                acp._server.0.try_wait().unwrap().is_some()
            });
        } else {
            let (_acp, replayed) = acp.reopen();
            let replayed = serde_json::to_string(&replayed).unwrap();
            assert!(replayed.contains("Once upon a time"), "{replayed}");
            assert_eq!(
                std::fs::read_to_string(&file)
                    .unwrap()
                    .matches("Once upon")
                    .count(),
                1
            );
            continue;
        }
        let saved = std::fs::read_to_string(&file).unwrap();
        assert_eq!(saved.matches("Once upon a time").count(), 1, "{saved}");
        assert!(
            saved.contains("(interrupted: the run stopped while this reply"),
            "{saved}"
        );
    }
}

/// A first save writes what was chosen, not every default beside it.
#[test]
fn acp_first_save_writes_only_what_was_chosen() {
    let mut acp = AcpSession::start_in("first-save", serde_json::Value::Null, |home, _| {
        std::fs::remove_file(home.join(".wizard/config.toml")).expect("remove config.toml");
    });
    acp.prompt("/ui pi");
    let written = std::fs::read_to_string(acp._home.0.join(".wizard/config.toml")).unwrap();
    assert_eq!(written, "[ui]\nskin = \"pi\"\n");
}

#[test]
fn acp_provider_takes_a_bare_name_as_use() {
    let mut acp = AcpSession::start("bare-provider");
    let (_, updates) = acp.prompt("/provider fake");
    let bare = said(&updates);
    let (_, updates) = acp.prompt("/provider use fake");
    assert_eq!(bare, said(&updates));
}

/// `/provider` over ACP lists, adds, switches and removes like the terminal's,
/// and `/providers` is the same command. An add or remove is written to
/// `config.toml`; a switch lasts as long as the session.
#[test]
fn acp_provider_adds_switches_and_removes() {
    let mut acp = AcpSession::start("provider");
    let path = acp._home.0.join(".wizard/config.toml");
    let config = std::fs::read_to_string(&path).expect("config.toml");
    let base_url = config
        .lines()
        .find_map(|line| line.strip_prefix("base_url = "))
        .expect("a base_url")
        .trim_matches('"')
        .to_string();

    let (_, updates) = acp.prompt("/providers");
    let list = said(&updates);
    assert!(
        list.starts_with("configured providers:\n- fake (ollama)"),
        "{list}"
    );
    assert!(list.contains("· ready (current)"), "{list}");

    let (_, updates) = acp.prompt(&format!(
        "/provider add other ollama {base_url} other-model:test"
    ));
    assert_eq!(said(&updates), "switched to model other/other-model:test");
    let options = updates
        .iter()
        .find(|update| update["sessionUpdate"] == "config_option_update")
        .map(|update| &update["configOptions"])
        .unwrap_or_else(|| panic!("no config_option_update in {updates:?}"));
    assert_eq!(
        option(options, "model")["currentValue"],
        "other/other-model:test"
    );
    let config = std::fs::read_to_string(&path).expect("config.toml");
    assert!(config.contains("name = \"other\""), "{config}");

    // Removing the session's own provider moves the session to the one left.
    let (_, updates) = acp.prompt("/provider remove other");
    assert_eq!(
        said(&updates),
        "removed other\n\nswitched to model fake/fake-model:test"
    );
    let menu = updates
        .iter()
        .find(|update| update["sessionUpdate"] == "config_option_update")
        .map(|update| option(&update["configOptions"], "model").to_string())
        .unwrap_or_else(|| panic!("the model menu was not refreshed: {updates:?}"));
    assert!(!menu.contains("other/"), "{menu}");
    let config = std::fs::read_to_string(&path).expect("config.toml");
    assert!(!config.contains("other"), "{config}");

    // The short form: a server's URL, a key and a model. Nothing listens on
    // port 1, so it is saved unchecked and the session stays where it is.
    let (_, updates) = acp.prompt("/provider add http://127.0.0.1:1/v1 sk-test some-model");
    let added = said(&updates);
    assert!(
        added.starts_with("added local, unchecked: cannot reach 127.0.0.1:1"),
        "{added}"
    );
    assert!(
        added.contains("could not switch to local/some-model"),
        "{added}"
    );
    let credentials = acp._home.0.join(".wizard/credentials.toml");
    let stored = std::fs::read_to_string(&credentials).expect("credentials.toml");
    assert!(
        stored.contains("local = \"sk-test\""),
        "the key is stored under the name"
    );
    let config = std::fs::read_to_string(&path).expect("config.toml");
    assert!(config.contains("name = \"local\""), "{config}");
    assert!(
        !config.contains("sk-test"),
        "the key never reaches config.toml"
    );

    // Removing a provider forgets its key too.
    let (_, updates) = acp.prompt("/provider remove local");
    assert_eq!(said(&updates), "removed local and its stored key");
    let stored = std::fs::read_to_string(&credentials).expect("credentials.toml");
    assert!(!stored.contains("sk-test"), "the key outlived its provider");

    let (_, updates) = acp.prompt("/provider add nope");
    assert!(
        said(&updates).starts_with("no provider called 'nope'\nusage: /provider add <name>"),
        "{updates:?}"
    );
    assert!(
        acp.model_turns().is_empty(),
        "a command is not a model turn"
    );
}

/// `/effort high` changes the session's effort through the command path and
/// tells the client's picker, without a model turn.
#[test]
fn acp_effort_command_updates_the_session_and_its_picker() {
    let mut acp = AcpSession::start("effort");
    let (stop, updates) = acp.prompt("/effort high");
    assert_eq!(stop, "end_turn");
    assert_eq!(said(&updates), "reasoning effort: high");
    let options = updates
        .iter()
        .find(|update| update["sessionUpdate"] == "config_option_update")
        .map(|update| &update["configOptions"])
        .unwrap_or_else(|| panic!("no config_option_update in {updates:?}"));
    assert_eq!(option(options, "thought_level")["currentValue"], "high");
    assert_eq!(
        option(options, "model")["currentValue"],
        "fake/fake-model:test"
    );

    // The session holds it: the next option read starts from `high`.
    let session_id = acp.session_id.clone();
    let (set, _) = acp.call(
        "session/set_config_option",
        serde_json::json!({"sessionId": session_id, "configId": "search_backend", "value": "auto"}),
    );
    assert_eq!(
        option(&set["result"]["configOptions"], "thought_level")["currentValue"],
        "high"
    );
    assert!(
        acp.model_turns().is_empty(),
        "a command is not a model turn"
    );
}

/// A model, effort or provider the client marks as the user's pick is the
/// default: in `config.toml`, and for the sessions opened after it. The same
/// change without the mark is for its session only, because editors and
/// Wizard GUI set a thread's options again whenever they open it.
#[test]
fn acp_saves_a_pick_as_the_default_only_when_asked() {
    let mut acp = AcpSession::start("save-default");
    let path = acp._home.0.join(".wizard/config.toml");
    let before = format!(
        "# mine\n{}",
        std::fs::read_to_string(&path).expect("config.toml")
    );
    std::fs::write(&path, &before).expect("write config.toml");
    let saved = || std::fs::read_to_string(&path).expect("config.toml");
    let mark = serde_json::json!({"wizard": {"saveDefault": true}});
    let session_id = acp.session_id.clone();
    let set = |id: &str, value: &str, meta: &serde_json::Value| {
        serde_json::json!({
            "sessionId": session_id, "configId": id, "value": value, "_meta": meta,
        })
    };
    let prompt = |text: &str| {
        serde_json::json!({
            "sessionId": session_id, "_meta": mark, "prompt": [{"type": "text", "text": text}],
        })
    };
    let cwd = acp._home.0.display().to_string();
    let new_session = serde_json::json!({"cwd": cwd, "mcpServers": []});
    let runs = |reply: &serde_json::Value| {
        let options = &reply["result"]["configOptions"];
        let current = |id| {
            option(options, id)["currentValue"]
                .as_str()
                .map(String::from)
        };
        (current("model").unwrap(), current("thought_level").unwrap())
    };
    let method = "session/set_config_option";

    let none = serde_json::Value::Null;
    acp.call(method, set("model", "fake/other:test", &none));
    acp.call(method, set("thought_level", "low", &none));
    acp.prompt("/effort high");
    acp.prompt("/model another:test");
    assert_eq!(saved(), before, "none of those asked to be saved");
    let (reply, _) = acp.call("session/new", new_session.clone());
    assert_eq!(
        runs(&reply),
        ("fake/fake-model:test".into(), "default".into())
    );

    acp.call(method, set("model", "fake/other:test", &mark));
    let (reply, _) = acp.call(method, set("thought_level", "low", &mark));
    assert!(reply["result"]["_meta"].is_null(), "{reply}");
    let config = saved();
    assert!(config.contains("# mine\n[[providers]]"), "{config}");
    for line in [
        "active_provider = \"fake\"",
        "model = \"other:test\"\nmodel_pinned = true",
        "reasoning_effort = \"low\"",
    ] {
        assert!(config.contains(line), "no {line} in {config}");
    }
    let (reply, _) = acp.call("session/new", new_session.clone());
    assert_eq!(runs(&reply), ("fake/other:test".into(), "low".into()));

    // The commands are picks as well, one that changes nothing included.
    acp.call("session/prompt", prompt("/effort high"));
    acp.call("session/prompt", prompt("/model another:test"));
    let (reply, _) = acp.call("session/new", new_session.clone());
    assert_eq!(runs(&reply), ("fake/another:test".into(), "high".into()));
    std::fs::write(&path, &before).expect("write config.toml");
    acp.call("session/prompt", prompt("/provider use fake"));
    assert!(
        saved().contains("active_provider = \"fake\""),
        "{}",
        saved()
    );

    // One that cannot be saved still applies here, and says so.
    std::fs::write(&path, "model = \"m\"\n[[providers]]\nname = \"x\"\n").expect("write");
    let (reply, _) = acp.call(method, set("model", "fake/last:test", &mark));
    assert_eq!(runs(&reply).0, "fake/last:test");
    let error = reply["result"]["_meta"]["wizard"]["saveError"].as_str();
    assert!(
        error.is_some_and(|e| e.contains("no provider named 'fake'")),
        "{reply}"
    );
    let (_, updates) = acp.call("session/prompt", prompt("/model fake/more:test"));
    let updates: Vec<_> = updates
        .iter()
        .map(|value| value["params"]["update"].clone())
        .collect();
    let answer = said(&updates);
    assert!(
        answer.contains("switched to model fake/more:test"),
        "{answer}"
    );
    assert!(answer.contains("not saved as your default"), "{answer}");
}

/// `/help` and `/usage` answer with text from the command code, not the
/// model.
#[test]
fn acp_help_and_usage_answer_without_a_model_call() {
    let mut acp = AcpSession::start("help");
    let (stop, updates) = acp.prompt("/help");
    assert_eq!(stop, "end_turn");
    let help = said(&updates);
    assert!(help.starts_with("commands:"), "{help}");
    assert!(help.contains("/effort"), "{help}");
    assert!(help.contains("not available over ACP"), "{help}");
    assert!(
        !updates
            .iter()
            .any(|update| update["sessionUpdate"] == "config_option_update"),
        "/help changes nothing: {updates:?}"
    );

    let (stop, updates) = acp.prompt("/usage");
    assert_eq!(stop, "end_turn");
    let usage = said(&updates);
    // A fresh home has no sign-in, and the fake provider is keyed, so the
    // answer is how to sign in plus the session's own token rollup.
    assert!(usage.starts_with("no subscription signed in"), "{usage}");
    assert!(usage.contains("/login xai"), "{usage}");
    assert!(usage.contains("session usage:"), "{usage}");

    assert!(
        acp.model_turns().is_empty(),
        "no /api/chat call: {:?}",
        acp.model_turns()
    );
}

/// A client that did not ask for unknown commands to be answered gets the old behavior: the
/// prompt goes to the model as typed.
#[test]
fn acp_unknown_slash_command_goes_to_the_model_unless_asked() {
    let mut acp = AcpSession::start("unknown-default");
    let (_, updates) = acp.prompt("/frobnicate the widget");
    assert!(said(&updates).contains("the model answered"), "{updates:?}");
    assert!(
        acp.model_turns()
            .iter()
            .any(|body| body.contains("/frobnicate the widget"))
    );
}

/// A path is an ordinary prompt, slash and all.
#[test]
fn acp_a_path_goes_to_the_model() {
    let mut acp = AcpSession::start("unknown");
    let (stop, updates) = acp.prompt("/etc/hosts is wrong");
    assert_eq!(stop, "end_turn");
    assert!(said(&updates).contains("the model answered"), "{updates:?}");
    let turns = acp.model_turns();
    assert!(
        turns
            .iter()
            .any(|body| body.contains("/etc/hosts is wrong")),
        "the prompt reached the model as typed: {turns:?}"
    );
}

/// `token_profile` in `config.toml` reaches an editor session too, not only
/// the TUI: `min` swaps the system prompt for the short one.
#[test]
fn acp_applies_the_configured_token_profile() {
    let min =
        "You are Wizard, a coding agent in the user's terminal. Tool calls are auto-approved.";
    let system_prompt_has_min = |tag: &str, profile: Option<&str>| {
        let mut acp = AcpSession::start_in(tag, serde_json::Value::Null, |home, cmd| {
            // Fast mode has its own prompt regardless of token profile.
            cmd.env("WIZARD_FAST", "0")
                .env_remove("WIZARD_TOKEN_PROFILE");
            let path = home.join(".wizard/config.toml");
            let rest = std::fs::read_to_string(&path).unwrap();
            let top = profile.map_or(String::new(), |p| format!("token_profile = \"{p}\"\n"));
            std::fs::write(&path, format!("{top}{rest}")).unwrap();
        });
        acp.prompt("hello");
        acp.model_turns().iter().any(|body| body.contains(min))
    };
    assert!(!system_prompt_has_min("profile-default", None));
    assert!(system_prompt_has_min("profile-min", Some("min")));
}

/// A client with no terminal to run `wizard --login` in signs in over ACP:
/// `initialize` lists the methods, and `api-key` makes the key's provider the
/// active one, with the key in `credentials.toml` and not in `config.toml`.
#[test]
fn acp_api_key_sign_in_makes_its_provider_active() {
    let mut acp = AcpSession::start("auth");
    let methods: Vec<String> = acp.initialized["result"]["authMethods"]
        .as_array()
        .expect("initialize lists auth methods")
        .iter()
        .filter_map(|method| method["id"].as_str().map(str::to_string))
        .collect();
    assert!(methods.iter().any(|id| id == "api-key"), "{methods:?}");

    let (reply, _) = acp.call(
        "authenticate",
        serde_json::json!({
            "methodId": "api-key",
            "_meta": {
                "provider": "openai",
                "apiKey": "sk-itest-5f3a",
                "model": "grok-4.6",
                "baseUrl": "http://127.0.0.1:9/v1",
            },
        }),
    );
    assert!(reply.get("error").is_none(), "{reply}");
    let dir = acp._home.0.join(".wizard");
    let config = std::fs::read_to_string(dir.join("config.toml")).expect("config.toml");
    assert!(config.contains("active_provider = \"openai\""), "{config}");
    assert!(config.contains("http://127.0.0.1:9/v1"), "{config}");
    assert!(
        !config.contains("sk-itest-5f3a"),
        "the key leaked into {config}"
    );
    let credentials =
        std::fs::read_to_string(dir.join("credentials.toml")).expect("credentials.toml");
    assert!(credentials.contains("sk-itest-5f3a"), "{credentials}");

    let (reply, _) = acp.call(
        "authenticate",
        serde_json::json!({ "methodId": "no-such-method" }),
    );
    assert!(reply.get("error").is_some(), "{reply}");
}

/// A project's own `/command` expands over ACP as it does in `-p`, and so does an `@file`
/// reference; a `/name` nothing runs is answered without a model call.
#[test]
fn acp_expands_custom_commands_and_answers_unknown_ones() {
    let mut acp = AcpSession::start_with(
        "custom",
        serde_json::json!({"wizard": {"unknownCommands": true}}),
    );
    let commands = acp._home.0.join(".wizard/commands");
    std::fs::create_dir_all(&commands).expect("commands dir");
    std::fs::write(commands.join("greet.md"), "Say hello to $ARGUMENTS warmly.").expect("write");
    std::fs::write(acp._home.0.join("notes.txt"), "the secret word is plum").expect("write");

    let (_, updates) = acp.prompt("/zzzfoo now");
    assert_eq!(said(&updates), "Unknown slash command: zzzfoo");
    assert!(acp.model_turns().is_empty(), "no model call for it");

    acp.prompt("/greet bob");
    let turns = acp.model_turns();
    let sent = turns.last().expect("a model turn");
    assert!(sent.contains("Say hello to bob warmly."), "{sent}");
    assert!(!sent.contains("/greet bob"), "{sent}");

    acp.prompt("what is in @notes.txt");
    let turns = acp.model_turns();
    assert!(turns.last().expect("a model turn").contains("plum"));
}

/// A steer that arrives between turns was read by none of them. The client
/// saw that and sends it again as a prompt of its own, so the copy left here
/// must not reach the model as well. A notification nobody defined is ignored.
#[test]
fn acp_a_steer_that_missed_its_turn_is_not_delivered_later() {
    let meta = serde_json::json!({"wizard": {"subagents": true}});
    let mut acp = AcpSession::start_with("steer", meta);
    assert_eq!(acp.prompt("one").0, "end_turn");
    for (method, params) in [
        (
            "_wizard/steer",
            serde_json::json!({"sessionId": acp.session_id, "text": "a late steer"}),
        ),
        ("_made/up", serde_json::json!({})),
    ] {
        let frame = serde_json::json!({"jsonrpc": "2.0", "method": method, "params": params});
        writeln!(acp.stdin, "{frame}").expect("write notification");
    }
    let (stop, updates) = acp.prompt("two");
    assert_eq!(stop, "end_turn");
    assert_eq!(said(&updates), "the model answered");
    assert!(
        !updates
            .iter()
            .any(|update| update["sessionUpdate"] == "user_message_chunk"),
        "{updates:?}"
    );
    let turns = acp.model_turns();
    assert_eq!(turns.len(), 2);
    assert!(turns.iter().all(|body| !body.contains("a late steer")));
}

/// `!cmd` from a look comes as a prompt marked `_meta.wizard.shell`: wizard runs it as the
/// user's own `execute` call, shows it as a tool call, makes no model call for it, and the
/// next turn's model sees the command and what it printed.
#[test]
fn acp_a_shell_prompt_runs_the_command_through_wizard() {
    let mut acp = AcpSession::start("shell");
    let params = serde_json::json!({
        "sessionId": acp.session_id,
        "prompt": [{"type": "text", "text": "echo bang-$((40 + 2))"}],
        "_meta": {"wizard": {"shell": true}},
    });
    let (reply, notifications) = acp.call("session/prompt", params);
    assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
    let updates: Vec<_> = notifications
        .iter()
        .map(|value| &value["params"]["update"])
        .collect();
    assert!(
        updates
            .iter()
            .any(|update| update["sessionUpdate"] == "tool_call" && update["kind"] == "execute"),
        "{updates:?}"
    );
    assert!(
        acp.model_turns().is_empty(),
        "no model call for a shell command"
    );

    acp.prompt("what did it print");
    let turns = acp.model_turns();
    let sent = turns.last().expect("a model turn");
    assert!(sent.contains("bang-42"), "{sent}");
}

/// Ctrl+B in a look sends `_wizard/background`: the command the turn is waiting on becomes a
/// background task and the prompt is answered while it still runs.
#[test]
fn acp_background_moves_the_running_command_to_a_task() {
    let mut acp = AcpSession::start("background");
    let frame = serde_json::json!({"jsonrpc": "2.0", "id": 900, "method": "session/prompt", "params": {
        "sessionId": acp.session_id,
        "prompt": [{"type": "text", "text": "echo before; sleep 120"}],
        "_meta": {"wizard": {"shell": true}},
    }});
    writeln!(acp.stdin, "{frame}").expect("write prompt");
    assert_eq!(acp.update("tool_call")["kind"], "execute");
    let press = serde_json::json!({"jsonrpc": "2.0", "method": "_wizard/background",
        "params": {"sessionId": acp.session_id}});
    writeln!(acp.stdin, "{press}").expect("write notification");
    let mut result = String::new();
    loop {
        let value = acp.next_frame("the backgrounded command");
        if value["id"] == 900 {
            assert_eq!(value["result"]["stopReason"], "end_turn", "{value}");
            break;
        }
        result.push_str(&value["params"]["update"].to_string());
    }
    assert!(
        result.contains("moved it to the background (ctrl+b)"),
        "{result}"
    );
}

/// A client that goes, by closing stdin or by a signal, takes what its sessions were running
/// with it: a background command, or the command of a turn still running. A `wizard acp` that
/// is killed outright does too, a little later.
#[cfg(unix)]
#[test]
fn acp_leaving_ends_what_it_was_running() {
    let gone = |pid: &str| {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .map_or_else(|_| !alive(pid), |stat| stat.contains(") Z "))
    };
    for background in [true, false] {
        for leave in ["eof", "TERM", "HUP", "KILL"] {
            let mut acp = AcpSession::start(&format!("leave-{leave}-{background}"));
            let pidfile = acp._home.0.join("pid");
            let frame = serde_json::json!({"jsonrpc": "2.0", "id": 900, "method": "session/prompt", "params": {
                "sessionId": acp.session_id,
                "prompt": [{"type": "text", "text": "sleep 120 & echo $! > pid.tmp; mv pid.tmp pid; wait"}],
                "_meta": {"wizard": {"shell": true}},
            }});
            writeln!(acp.stdin, "{frame}").expect("write prompt");
            assert_eq!(acp.update("tool_call")["kind"], "execute");
            wait_until("the command to start", || pidfile.exists());
            if background {
                let press = serde_json::json!({"jsonrpc": "2.0", "method": "_wizard/background",
                    "params": {"sessionId": acp.session_id}});
                writeln!(acp.stdin, "{press}").expect("write notification");
                while acp.next_frame("the backgrounded command")["id"] != 900 {}
            }
            let pid = std::fs::read_to_string(&pidfile)
                .unwrap()
                .trim()
                .to_string();
            let AcpSession {
                stdin,
                mut _server,
                _home,
                ..
            } = acp;
            let server = _server.0.id().to_string();
            if leave == "eof" {
                drop(stdin);
            } else {
                signal(leave, &server);
            }
            wait_until("wizard acp to exit", || {
                _server.0.try_wait().unwrap().is_some()
            });
            let left = format!("{leave}, background: {background}: the command is still running");
            if leave == "KILL" {
                wait_until(&left, || gone(&pid));
            } else {
                // ended before wizard was, not some time after
                let ended = gone(&pid);
                if !ended {
                    signal("KILL", &pid);
                }
                assert!(ended, "{left}");
            }
        }
    }
}

#[cfg(unix)]
fn signal(name: &str, pid: &str) {
    let _ = Command::new("kill").args(["-s", name, pid]).status();
}

#[cfg(unix)]
fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-s", "0", pid])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + REPLY_TIMEOUT;
    while !done() {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A client that opted in hears that a background command ended without asking, with no turn
/// running to carry the news.
#[test]
fn acp_says_when_a_background_command_ends() {
    let meta = serde_json::json!({"wizard": {"tasks": true}});
    let mut acp = AcpSession::start_with("tasks", meta);
    let frame = serde_json::json!({"jsonrpc": "2.0", "id": 900, "method": "session/prompt", "params": {
        "sessionId": acp.session_id,
        "prompt": [{"type": "text", "text": "sleep 2; exit 3"}],
        "_meta": {"wizard": {"shell": true}},
    }});
    writeln!(acp.stdin, "{frame}").expect("write prompt");
    assert_eq!(acp.update("tool_call")["kind"], "execute");
    let press = serde_json::json!({"jsonrpc": "2.0", "method": "_wizard/background",
        "params": {"sessionId": acp.session_id}});
    writeln!(acp.stdin, "{press}").expect("write notification");
    let ended = loop {
        let value = acp.next_frame("the task's end");
        if value["method"] == "_wizard/tasks" && value["params"]["ended"][0].is_object() {
            break value["params"].clone();
        }
    };
    assert_eq!(ended["running"], 0, "{ended}");
    assert_eq!(ended["ended"][0]["status"], "exit 3", "{ended}");
}

/// What typing a command while a turn runs does is the table's: `/status` answers at once with the
/// turn still going, `/effort` is held until the turn ends, `/compact` is for the client to queue.
#[test]
fn acp_commands_typed_during_a_turn_follow_the_table() {
    let mut acp = AcpSession::start("during-turn");
    let advertised = acp.update("available_commands_update");
    let during = |name: &str| {
        advertised["availableCommands"]
            .as_array()
            .and_then(|all| all.iter().find(|c| c["name"] == name))
            .map(|c| c["_meta"]["duringTurn"].clone())
    };
    assert_eq!(during("status"), Some(serde_json::json!("now")));
    assert_eq!(
        during("tasks"),
        Some(serde_json::json!("now")),
        "Claude's name for /bashes"
    );
    assert_eq!(during("effort"), Some(serde_json::json!("at_end")));
    assert_eq!(during("compact"), Some(serde_json::json!("wait")));

    let session = acp.session_id.clone();
    let frame = serde_json::json!({"jsonrpc": "2.0", "id": 900, "method": "session/prompt", "params": {
        "sessionId": session,
        "prompt": [{"type": "text", "text": "echo before; sleep 120"}],
        "_meta": {"wizard": {"shell": true}},
    }});
    writeln!(acp.stdin, "{frame}").expect("write prompt");
    assert_eq!(acp.update("tool_call")["kind"], "execute");

    let ask = |acp: &mut AcpSession, id: u64, text: &str| {
        let frame = serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "session/prompt", "params": {
            "sessionId": acp.session_id,
            "prompt": [{"type": "text", "text": text}],
        }});
        writeln!(acp.stdin, "{frame}").expect("write command");
    };
    let reply = |acp: &AcpSession, id: u64| loop {
        let value = acp.next_frame("a command beside the turn");
        if value["id"] == id {
            return value;
        }
    };
    ask(&mut acp, 901, "/status");
    let status = reply(&acp, 901);
    assert_eq!(status["result"]["stopReason"], "end_turn", "{status}");
    ask(&mut acp, 902, "/compact");
    let compact = reply(&acp, 902);
    assert!(compact["error"].is_object(), "{compact}");
    ask(&mut acp, 903, "/effort high");
    let held = reply(&acp, 903);
    assert_eq!(held["result"]["stopReason"], "end_turn", "{held}");

    // the turn ends, and then the held command runs
    let press = serde_json::json!({"jsonrpc": "2.0", "method": "_wizard/background",
        "params": {"sessionId": session}});
    writeln!(acp.stdin, "{press}").expect("write notification");
    let mut said = String::new();
    loop {
        let value = acp.next_frame("the turn's end");
        if value["id"] == 900 {
            break;
        }
        said.push_str(&value["params"]["update"].to_string());
    }
    assert!(said.contains("reasoning effort: high"), "{said}");
}

/// A pi extension's `sendUserMessage` reaches a client that opted in as `_wizard/message`, and
/// one that did not never hears of it.
#[test]
fn acp_an_extensions_message_is_sent_to_the_client() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let extension = "export default (pi) => {\n\
        let sent = false;\n\
        pi.on('agent_end', () => { if (!sent) { sent = true; pi.sendUserMessage('check the logs'); } });\n\
        };\n";
    for (opted, tag) in [(true, "message-yes"), (false, "message-no")] {
        let meta = serde_json::json!({"wizard": {"questions": opted}});
        let mut acp = AcpSession::start_in(tag, meta, |home, _| {
            let dir = home.join(".wizard/extensions");
            std::fs::create_dir_all(&dir).expect("create extensions dir");
            std::fs::write(dir.join("say.ts"), extension).expect("write the extension");
        });
        let params = serde_json::json!({
            "sessionId": acp.session_id,
            "prompt": [{"type": "text", "text": "hello"}],
        });
        let (reply, mut frames) = acp.call("session/prompt", params);
        assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
        // the hook runs as the turn ends: a frame may come after the answer
        while let Ok(line) = acp.lines.recv_timeout(Duration::from_secs(2)) {
            frames.push(serde_json::from_str(&line).expect("JSON"));
        }
        let said: Vec<_> = frames
            .iter()
            .filter(|frame| frame["method"] == "_wizard/message")
            .map(|frame| &frame["params"])
            .collect();
        if opted {
            assert_eq!(said.len(), 1, "{frames:?}");
            assert_eq!(said[0]["text"], "check the logs");
            assert_eq!(said[0]["sessionId"], acp.session_id.as_str());
        } else {
            assert!(said.is_empty(), "{frames:?}");
        }
    }
}

#[test]
fn acp_an_extensions_command_works_as_the_first_prompt() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let extension = "export default (pi) => {\n\
        pi.registerCommand('crit', { description: 'say hi', handler: async (_a, ctx) => ctx.ui.notify('hello from crit') });\n\
        };\n";
    let mut acp = AcpSession::start_in(
        "command-first",
        serde_json::json!({"wizard": {"questions": true}}),
        |home, _| {
            let dir = home.join(".wizard/extensions");
            std::fs::create_dir_all(&dir).expect("create extensions dir");
            std::fs::write(dir.join("crit.ts"), extension).expect("write the extension");
        },
    );
    let params = serde_json::json!({
        "sessionId": acp.session_id,
        "prompt": [{"type": "text", "text": "/crit"}],
    });
    let (reply, mut frames) = acp.call("session/prompt", params);
    assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
    // the command's words come from the extension's process, after the answer
    while let Ok(line) = acp.lines.recv_timeout(Duration::from_secs(2)) {
        frames.push(serde_json::from_str(&line).expect("JSON"));
    }
    let updates: Vec<&serde_json::Value> = frames
        .iter()
        .filter(|frame| frame["method"] == "session/update")
        .map(|frame| &frame["params"]["update"])
        .collect();
    let text: String = updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
        .map(|u| u["content"]["text"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(text.trim(), "hello from crit", "{frames:?}");
    let said = updates
        .iter()
        .find(|u| {
            u["content"]["text"]
                .as_str()
                .is_some_and(|t| t.trim() == "hello from crit")
        })
        .expect("the notice");
    assert_eq!(said["_meta"]["wizard"]["command"], true);
    let advertised = updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "available_commands_update")
        .any(|u| {
            u["availableCommands"]
                .as_array()
                .is_some_and(|all| all.iter().any(|c| c["name"] == "crit"))
        });
    assert!(advertised, "{frames:?}");
}

/// `/login` over ACP: Wizard's own terminal is asked to run the wait, and another editor is
/// told the shell command. The wait ends when the client says so.
#[test]
fn acp_names_slash_login_to_a_client_that_can_sign_in() {
    let meta = serde_json::json!({"wizard": {"signIn": true}});
    let mut acp = AcpSession::start_in("signed-out", meta, |home, cmd| {
        std::fs::write(
            home.join(".wizard/config.toml"),
            "[[providers]]\n\
             name = \"xai-oauth\"\n\
             kind = \"xaioauth\"\n\
             base_url = \"https://api.x.ai/v1\"\n\
             model = \"grok-4.6\"\n",
        )
        .expect("write config.toml");
        cmd.env("BROWSER", "true");
    });
    for line in ["hello", "/provider list"] {
        let (_, updates) = acp.prompt(line);
        let said = said(&updates);
        assert!(said.contains("/login xai"), "{line}: {said}");
        assert!(!said.contains("wizard --login"), "{line}: {said}");
    }
}

#[test]
fn acp_login_asks_wizards_terminal_to_sign_in() {
    let mut editor = AcpSession::start("login-editor");
    let (_, updates) = editor.prompt("/login chatgpt");
    assert!(
        said(&updates).contains("wizard --login chatgpt"),
        "{updates:?}"
    );

    let meta = serde_json::json!({"wizard": {"signIn": true}});
    let mut acp = AcpSession::start_in("login", meta, |_, cmd| {
        cmd.env("BROWSER", "true");
    });
    let session = acp.session_id.clone();
    for (line, method, force) in [
        ("/login chatgpt", "chatgpt-oauth", false),
        ("/login xai force", "xai-oauth", true),
        ("/provider add chatgpt", "chatgpt-oauth", false),
    ] {
        let (reply, notifications) = acp.call(
            "session/prompt",
            serde_json::json!({
                "sessionId": session,
                "prompt": [{"type": "text", "text": line}],
            }),
        );
        assert!(reply.get("error").is_none(), "{reply}");
        let asked = notifications
            .iter()
            .find(|frame| frame["method"] == "_wizard/sign_in")
            .unwrap_or_else(|| panic!("{line}: {notifications:?}"));
        assert_eq!(asked["params"]["methodId"], method);
        assert_eq!(asked["params"]["force"], force);
    }

    let id = acp.next_id;
    acp.next_id += 1;
    let wait = serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "authenticate",
        "params": {"methodId": "chatgpt-oauth", "_meta": {"sessionId": session}}});
    writeln!(acp.stdin, "{wait}").expect("write");
    loop {
        let frame = acp.next_frame("the sign-in URL");
        if frame["method"] == "_wizard/auth_url" {
            break;
        }
        assert!(frame.get("id").is_none(), "ended before a URL: {frame}");
    }
    // The session answers while the browser is waited for.
    acp.prompt("/status");
    let cancel = serde_json::json!({"jsonrpc": "2.0", "method": "_wizard/cancel_sign_in"});
    writeln!(acp.stdin, "{cancel}").expect("write");
    loop {
        let frame = acp.next_frame("the end of the wait");
        if frame["id"] == id {
            assert!(frame.get("error").is_some(), "{frame}");
            break;
        }
    }
}

/// A sign-in made for a session moves that session to the provider it added.
#[test]
fn acp_a_sign_in_for_a_session_switches_it() {
    let mut acp = AcpSession::start("auth-switch");
    let port = spawn_fake_ollama();
    let session = acp.session_id.clone();
    let (reply, notifications) = acp.call(
        "authenticate",
        serde_json::json!({
            "methodId": "api-key",
            "_meta": {
                "sessionId": session,
                "provider": "openai",
                "apiKey": "sk-itest-77",
                "model": "grok-4.6",
                "baseUrl": format!("http://127.0.0.1:{port}/v1"),
            },
        }),
    );
    assert!(reply.get("error").is_none(), "{reply}");
    let switched = notifications
        .iter()
        .map(|frame| &frame["params"]["update"])
        .find(|update| update["sessionUpdate"] == "config_option_update")
        .unwrap_or_else(|| panic!("no new options: {reply}"));
    assert_eq!(
        option(&switched["configOptions"], "model")["currentValue"],
        "openai/grok-4.6"
    );
}
