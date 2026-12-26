//! The host bridge, driven from a real Lua plugin.
//!
//! Every test below loads the same fixture, a plugin directory with a
//! `manifest.toml` and a `plugin.lua`, exactly as one installed under
//! `~/.wizard/plugins` — into a kernel whose host is [`WizardHost`], and calls
//! its tools the way the agent's dispatcher would. Nothing here asserts
//! against a mock of the bridge: the point of the change these tests cover is
//! that `wizard.http` reaches a socket, `wizard.model` reaches a provider and
//! spends on a tracker, and `wizard.process` reaches a child process, so an
//! assertion against a recording host would prove none of it.

use std::sync::Mutex;

use serde_json::json;

use super::*;
use crate::agent::subagent::SPAWN_SUBAGENT_TOOL_NAME;
use crate::ext::kernel::testing::TempDir;
use crate::ext::kernel::{Kernel, KernelOptions, PluginSource};
use crate::llm::usage::UsageTracker;
use crate::llm::{CacheTokens, ChatChunk, ChatStream};
use crate::tools::registry::ToolRegistry;

/// The one fixture plugin, exercising every gated namespace.
///
/// One plugin rather than six, because the interesting question is not "does
/// `wizard.http` work in isolation" but "does a plugin that declared the whole
/// table get the whole table", and because the absence rule is only testable
/// against the same script loaded under a *smaller* manifest, which is what
/// the second load below does.
const FIXTURE: &str = r#"
return {
  apply = function(ctx)
    ctx:tool { name = "p_fetch", execute = function(args)
      return wizard.http.get(args.url)
    end }
    ctx:tool { name = "p_post", execute = function(args)
      return wizard.http.post(args.url, args.body)
    end }
    ctx:tool { name = "p_ask", execute = function(args)
      return wizard.model.complete(args.prompt)
    end }
    ctx:tool { name = "p_say", execute = function(args)
      wizard.ui.notify(args.text)
      return "said"
    end }
    ctx:tool { name = "p_run", execute = function(args)
      return wizard.process.run(args.command)
    end }
    ctx:tool { name = "p_exec", execute = function(args)
      local r = wizard.process.exec {
        argv = args.argv, timeout_ms = args.timeout_ms,
      }
      return string.format(
        "%s|%s|%s|%s",
        tostring(r.code), tostring(r.timed_out), r.stdout, r.stderr
      )
    end }
    ctx:tool { name = "p_paths", execute = function()
      return wizard.json_encode(wizard.paths)
    end }
    ctx:tool { name = "p_delegate", execute = function(args)
      return wizard.agent.spawn(args.task)
    end }
    ctx:tool { name = "p_truncate", execute = function(args)
      return wizard.truncate(string.rep("x", args.bytes), 1000)
    end }
    ctx:tool { name = "p_tables", execute = function()
      return table.concat({
        tostring(wizard.http ~= nil), tostring(wizard.model ~= nil),
        tostring(wizard.ui ~= nil), tostring(wizard.agent ~= nil),
        tostring(wizard.process ~= nil), tostring(wizard.fs ~= nil),
        tostring(wizard.paths ~= nil),
      }, ",")
    end }
  end,
}
"#;

const ALL_CAPS: &str = "name = \"probe\"\nversion = \"1.0.0\"\n\
     capabilities = [\"network\", \"model\", \"ui\", \"agent\", \"process\", \"filesystem\"]\n";

/// A kernel carrying the real bridge, with `manifest` + [`FIXTURE`] loaded.
async fn fixture_with(dir: &TempDir, name: &str, manifest: &str) -> (Kernel, Arc<WizardHost>) {
    let host = Arc::new(WizardHost::new(&dir.path));
    let kernel = Kernel::new(KernelOptions {
        project_root: dir.path.clone(),
        plugin_root: dir.path.join("plugins"),
        host: Arc::clone(&host) as Arc<dyn HostBridge>,
        ..Default::default()
    });
    let plugin = dir.write_plugin(name, manifest, FIXTURE);
    kernel
        .load_lua(&plugin, PluginSource::FirstParty)
        .await
        .expect("the fixture loads");
    (kernel, host)
}

async fn fixture(dir: &TempDir) -> (Kernel, Arc<WizardHost>) {
    fixture_with(dir, "probe", ALL_CAPS).await
}

/// Call one of the fixture's tools the way the dispatcher would.
async fn call(kernel: &Kernel, tool: &str, args: serde_json::Value) -> Result<String, String> {
    let tool = kernel.tool(tool).expect("the fixture registered it");
    let ctx = ToolContext::new(kernel.project_root());
    match tool.execute(args, &ctx).await {
        Ok(out) if out.is_error => Err(out.content),
        Ok(out) => Ok(out.content),
        // Through `anyhow` for the `{:#}` chain: a `ToolError`'s own `Display`
        // is just "tool 'x' failed", and everything these tests assert on is
        // in the source underneath it.
        Err(err) => Err(format!("{:#}", anyhow::Error::new(err))),
    }
}

/// Provider that answers with `text` and reports the token counts a real one
/// would, so the metering assertions have something to read.
#[derive(Debug)]
struct OneAnswer {
    text: String,
    prompts: Mutex<Vec<crate::llm::ChatRequest>>,
}

impl OneAnswer {
    fn arc(text: &str) -> Arc<Self> {
        Arc::new(Self {
            text: text.to_string(),
            prompts: Mutex::new(Vec::new()),
        })
    }

    fn asked(&self) -> Vec<crate::llm::ChatRequest> {
        self.prompts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[async_trait::async_trait]
impl LlmProvider for OneAnswer {
    async fn health(&self) -> anyhow::Result<()> {
        Ok(())
    }

    async fn supports_native_tools(&self, _model: &str) -> anyhow::Result<bool> {
        Ok(false)
    }

    async fn list_models(&self) -> anyhow::Result<Vec<String>> {
        Ok(Vec::new())
    }

    async fn chat_stream(&self, request: crate::llm::ChatRequest) -> anyhow::Result<ChatStream> {
        self.prompts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(request);
        let chunk = ChatChunk {
            message: Some(ChatMessage::assistant(&self.text)),
            done: true,
            eval_count: Some(7),
            prompt_eval_count: Some(11),
            cache: CacheTokens {
                read: 3,
                write: 2,
                write_1h: 0,
            },
            ..Default::default()
        };
        Ok(futures_util::StreamExt::boxed(futures_util::stream::iter(
            vec![Ok(chunk)],
        )))
    }

    fn label(&self) -> String {
        "one-answer".to_string()
    }
}

/// A binding around `ctx`, with a provider that answers `answer`.
fn binding(ctx: ToolContext, answer: &str) -> (Binding, Arc<OneAnswer>) {
    let client = OneAnswer::arc(answer);
    (
        Binding {
            ctx,
            client: Arc::clone(&client) as Arc<dyn LlmProvider>,
            model: "test-model".to_string(),
            spawn: None,
        },
        client,
    )
}

/// `[web]` with loopback reachable, which is what makes a test server
/// addressable at all.
fn local_web(dir: &TempDir) -> ToolContext {
    ToolContext::new(&dir.path).with_web(crate::config::WebConfig {
        allow_local: true,
        ..Default::default()
    })
}

// ---------------------------------------------------------------------------
// The capability table, as absence
// ---------------------------------------------------------------------------

/// `wizard.truncate` spills into the bound session's sink, like a native tool.
#[tokio::test]
async fn a_plugins_truncate_spills_into_the_sessions_sink() {
    let dir = TempDir::new("host-truncate");
    let (kernel, host) = fixture(&dir).await;
    let sink = crate::tools::spill::SpillSink::in_dir(dir.path.join("spill"));
    host.bind(binding(ToolContext::new(&dir.path).with_spill(sink), "").0);

    let out = call(&kernel, "p_truncate", json!({ "bytes": 50_000 }))
        .await
        .unwrap();
    assert!(out.contains("full result is at "), "{out:.300}");
    assert_eq!(
        std::fs::read_dir(dir.path.join("spill")).unwrap().count(),
        1
    );
}

#[tokio::test]
async fn a_plugin_that_declared_everything_gets_everything() {
    let dir = TempDir::new("host-tables");
    let (kernel, _host) = fixture(&dir).await;
    assert_eq!(
        call(&kernel, "p_tables", json!({})).await.unwrap(),
        "true,true,true,true,true,true,true"
    );
}

#[tokio::test]
async fn a_capability_a_plugin_did_not_declare_is_absent_from_the_wired_host_too() {
    // Absence is pinned in `lua::host` against the recording bridge already.
    // Repeated here against the real one because "absent, not refusing" is a
    // claim about the *wired* build, and wiring a namespace up is exactly the
    // change that could turn an absent table into a present one that errors.
    let dir = TempDir::new("host-absence");
    let (kernel, _host) = fixture_with(
        &dir,
        "bare",
        "name = \"bare\"\nversion = \"1.0.0\"\ncapabilities = [\"network\"]\n",
    )
    .await;
    // `fs` is the exception and is meant to be: without `filesystem` it is
    // confined to the project root, not taken away. `paths` is not an
    // exception and follows `filesystem`: the last `false` is a plugin pinned
    // to the project directory not being handed the path of somebody's home.
    assert_eq!(
        call(&kernel, "p_tables", json!({})).await.unwrap(),
        "true,false,false,false,false,true,false"
    );
}

// ---------------------------------------------------------------------------
// wizard.http
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_plugin_fetches_a_url_through_the_web_tools_client() {
    let dir = TempDir::new("host-http");
    let (kernel, host) = fixture(&dir).await;
    let root = crate::llm::test_support::one_shot_http_server(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 15\r\n\r\n{\"ok\":\"plugin\"}",
    )
    .await;
    host.bind(binding(local_web(&dir), "").0);

    let body = call(&kernel, "p_fetch", json!({ "url": format!("{root}/x") }))
        .await
        .unwrap();
    assert_eq!(body, "{\"ok\":\"plugin\"}");
}

#[tokio::test]
async fn a_plugin_fetch_obeys_the_web_configs_ssrf_guard() {
    let dir = TempDir::new("host-ssrf");
    let (kernel, host) = fixture(&dir).await;
    // The default `[web]`, i.e. `allow_local = false`. The guard is the web
    // tool's, so a plugin cannot reach the loopback services the web tool
    // cannot reach either.
    host.bind(binding(ToolContext::new(&dir.path), "").0);
    let err = call(&kernel, "p_fetch", json!({ "url": "http://127.0.0.1:1/x" }))
        .await
        .unwrap_err();
    assert!(err.contains("local"), "{err}");
}

#[tokio::test]
async fn a_plugin_fetch_caps_the_body_at_fetch_max_bytes() {
    let dir = TempDir::new("host-cap");
    let (kernel, host) = fixture(&dir).await;
    let root = crate::llm::test_support::one_shot_http_server(
        "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 40\r\n\r\n\
         0123456789012345678901234567890123456789",
    )
    .await;
    let ctx = ToolContext::new(&dir.path).with_web(crate::config::WebConfig {
        allow_local: true,
        fetch_max_bytes: 8,
        ..Default::default()
    });
    host.bind(binding(ctx, "").0);

    let body = call(&kernel, "p_fetch", json!({ "url": root }))
        .await
        .unwrap();
    assert!(body.starts_with("01234567"), "{body}");
    assert!(body.contains("capped at 8 bytes"), "{body}");
}

#[tokio::test]
async fn a_plugin_post_is_not_redirected_with_its_body() {
    let dir = TempDir::new("host-post");
    let (kernel, host) = fixture(&dir).await;
    let root = crate::llm::test_support::one_shot_http_server(
        "HTTP/1.1 302 Found\r\nlocation: http://example.invalid/\r\ncontent-length: 0\r\n\r\n",
    )
    .await;
    host.bind(binding(local_web(&dir), "").0);

    let err = call(
        &kernel,
        "p_post",
        json!({ "url": root, "body": "secret=1" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("redirected"), "{err}");
    assert!(err.contains("did not name"), "{err}");
}

#[tokio::test]
async fn a_plugin_fetch_stops_when_the_turn_is_cancelled() {
    let dir = TempDir::new("host-http-cancel");
    let (kernel, host) = fixture(&dir).await;
    let cancel = crate::agent::CancelHandle::default();
    cancel.cancel();
    host.bind(binding(local_web(&dir).with_cancel(cancel), "").0);

    // Nothing is listening on port 1, so a fetch that ignored the handle would
    // still fail, with a connection error. The message is what tells the two
    // outcomes apart.
    let err = call(&kernel, "p_fetch", json!({ "url": "http://127.0.0.1:1/" }))
        .await
        .unwrap_err();
    assert!(err.contains("interrupted"), "{err}");
}

// ---------------------------------------------------------------------------
// wizard.model
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_plugin_model_call_answers_and_is_billed_to_the_agents_tracker() {
    let dir = TempDir::new("host-model");
    let (kernel, host) = fixture(&dir).await;
    let usage = Arc::new(UsageTracker::new());
    let ctx = ToolContext::new(&dir.path).with_usage(Arc::clone(&usage));
    let (bound, client) = binding(ctx, "forty-two");
    host.bind(bound);

    let answer = call(&kernel, "p_ask", json!({ "prompt": "how many?" }))
        .await
        .unwrap();
    assert_eq!(answer, "forty-two");

    // The whole argument for gating `model` behind a capability is that it
    // spends the user's money, so the spend has to land where `/cost` reads,
    // which is exactly these four counters.
    assert_eq!(usage.session_totals(), (11, 7));
    assert_eq!(
        usage.session_cache_totals(),
        CacheTokens {
            read: 3,
            write: 2,
            write_1h: 0
        }
    );
    // And not into `last_prompt`, which drives compaction: a plugin's prompt
    // is not this turn's prompt, the same reason a subagent's is not.
    assert_eq!(usage.last_prompt_tokens(), None);

    let asked = client.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].model, "test-model");
    assert!(
        asked[0].tools.is_empty(),
        "a plugin's question carries no tools; `wizard.agent.spawn` is the call that does"
    );
}

#[tokio::test]
async fn a_plugin_model_call_is_refused_when_no_agent_is_bound() {
    let dir = TempDir::new("host-model-unbound");
    let (kernel, _host) = fixture(&dir).await;
    let err = call(&kernel, "p_ask", json!({ "prompt": "hi" }))
        .await
        .unwrap_err();
    assert!(err.contains("no agent is attached"), "{err}");
}

#[tokio::test]
async fn a_plugin_model_call_stops_when_the_turn_is_cancelled() {
    let dir = TempDir::new("host-model-cancel");
    let (kernel, host) = fixture(&dir).await;
    let cancel = crate::agent::CancelHandle::default();
    cancel.cancel();
    let (bound, client) = binding(
        ToolContext::new(&dir.path).with_cancel(cancel),
        "never read",
    );
    host.bind(bound);

    let err = call(&kernel, "p_ask", json!({ "prompt": "hi" }))
        .await
        .unwrap_err();
    assert!(err.contains("interrupted"), "{err}");
    assert!(
        client.asked().is_empty(),
        "a cancelled call must not reach the provider at all"
    );
}

// ---------------------------------------------------------------------------
// wizard.ui
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_plugin_notice_reaches_the_turns_transcript_with_its_author() {
    let dir = TempDir::new("host-ui");
    let (kernel, host) = fixture(&dir).await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    host.bind(binding(ToolContext::new(&dir.path).with_events(tx), "").0);

    assert_eq!(
        call(&kernel, "p_say", json!({ "text": "hello" }))
            .await
            .unwrap(),
        "said"
    );
    match rx.try_recv().expect("a notice was emitted") {
        AgentEvent::Notice(line) => assert_eq!(line, "[probe] hello"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_plugin_notice_degrades_to_the_log_with_no_surface_attached() {
    let dir = TempDir::new("host-ui-unbound");
    let (kernel, _host) = fixture(&dir).await;
    // Not an error. A notice's failure mode is nobody hearing it, and the log
    // is somewhere it can be heard.
    assert_eq!(
        call(&kernel, "p_say", json!({ "text": "hi" }))
            .await
            .unwrap(),
        "said"
    );
}

// ---------------------------------------------------------------------------
// wizard.process
// ---------------------------------------------------------------------------

#[tokio::test]
#[cfg(unix)]
async fn a_plugin_command_runs_in_the_project_root_with_no_agent_bound() {
    let dir = TempDir::new("host-run");
    let (kernel, _host) = fixture(&dir).await;
    std::fs::write(dir.path.join("marker.txt"), "here").expect("write");

    // Deliberately unbound: `process` needs no agent, and the directory it
    // falls back to is the kernel's project root, the same root a sandboxed
    // plugin's file helpers are confined to.
    let out = call(&kernel, "p_run", json!({ "command": "cat marker.txt" }))
        .await
        .unwrap();
    assert_eq!(out.trim(), "here");
}

#[tokio::test]
#[cfg(unix)]
async fn a_failed_plugin_command_is_an_error_carrying_its_output() {
    let dir = TempDir::new("host-run-fail");
    let (kernel, _host) = fixture(&dir).await;
    let err = call(
        &kernel,
        "p_run",
        json!({ "command": "echo nope >&2; exit 3" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("exited 3"), "{err}");
    assert!(err.contains("nope"), "{err}");
}

/// A program that is not installed comes back as an outcome, not as a broken
/// tool.
///
/// This is what a ported tool needs in order to keep the sentence its Rust
/// original had. `evolve::publish` decided whether `gh` was there with
/// `Command::new("gh").arg("--version").status().is_ok()` and answered with
/// install instructions; the plugin that replaced it branches on an exit code
/// and cannot branch on anything if the absence of `gh` arrives as `error()`,
/// because that reaches the model as "the tool broke".
#[tokio::test]
#[cfg(unix)]
async fn a_program_that_is_not_installed_is_an_outcome_and_not_a_broken_tool() {
    let dir = TempDir::new("host-exec-missing");
    let (kernel, _host) = fixture(&dir).await;

    let out = call(
        &kernel,
        "p_exec",
        json!({ "argv": ["wizard-no-such-program-anywhere"] }),
    )
    .await
    .expect("a missing program is not a failed call");
    let (code, rest) = out.split_once('|').expect("code|timed_out|stdout|stderr");
    // The shell's number for "command not found", because the shell is where
    // everybody has already learnt it.
    assert_eq!(code, "127", "{out}");
    assert!(rest.contains("wizard-no-such-program-anywhere"), "{out}");
}

/// A plugin's own budget survives `[shell].timeout_secs`.
///
/// A plugin's budget is the ceiling, not `[shell].timeout_secs`:
/// that setting answers "how long is it worth blocking a turn for an answer",
/// the shell tool does not kill anything when it runs out, and using it as a
/// ceiling would turn every ported tool into a thirty-second tool. A publish
/// pushing a whole history would be SIGKILLed mid-transfer and told it had
/// timed out at a budget it never asked for.
#[tokio::test]
#[cfg(unix)]
async fn an_exec_keeps_its_own_budget_past_the_shell_tools_foreground_one() {
    let dir = TempDir::new("host-exec-budget");
    let (kernel, host) = fixture(&dir).await;

    // One second of foreground budget, and a command asking for five to run
    // for two. The budget must hold: no `timed_out = 1`.
    let mut ctx = ToolContext::new(&dir.path);
    ctx.shell = Arc::new(crate::config::ShellConfig {
        timeout_secs: 1,
        ..Default::default()
    });
    host.bind(binding(ctx, "").0);

    let out = call(
        &kernel,
        "p_exec",
        json!({ "argv": ["sleep", "2"], "timeout_ms": 5000 }),
    )
    .await
    .expect("the command ran");
    assert!(out.starts_with("0|nil|"), "{out}");
}

/// `wizard.paths` is [`Config`]'s answers and not a join onto `$HOME`.
///
/// The distinction is invisible in production and load-bearing here:
/// `Config::wizard_dir` redirects to a temp directory under `cfg(test)`, so a
/// plugin that rebuilt the path itself would write into the developer's real
/// `~/.wizard` and this assertion would find the wrong string.
#[tokio::test]
async fn wizard_paths_are_the_configs_answers_and_not_a_join_onto_home() {
    let dir = TempDir::new("host-paths");
    let (kernel, _host) = fixture(&dir).await;

    let raw = call(&kernel, "p_paths", json!({})).await.expect("paths");
    let paths: serde_json::Value = serde_json::from_str(&raw).expect("a JSON object");

    let home = crate::config::Config::wizard_dir().expect("a redirected wizard dir");
    let says = |key: &str| paths[key].as_str().unwrap_or_default().to_string();
    assert_eq!(says("home"), home.to_string_lossy());
    assert_eq!(
        says("source"),
        crate::config::Config::source_dir()
            .expect("source")
            .to_string_lossy()
    );
    assert_eq!(
        says("evolution_log"),
        crate::config::Config::evolution_log_path()
            .expect("log")
            .to_string_lossy()
    );
    assert_eq!(says("project"), dir.path.to_string_lossy());
    // The redirect is the whole point of the table existing.
    assert_ne!(
        home,
        crate::platform::paths::home_dir()
            .unwrap_or_default()
            .join(".wizard"),
        "cfg(test) redirects ~/.wizard, and this test is only meaningful there"
    );
}

#[tokio::test]
#[cfg(unix)]
async fn a_plugin_command_stops_when_the_turn_is_cancelled() {
    let dir = TempDir::new("host-run-cancel");
    let (kernel, host) = fixture(&dir).await;
    let cancel = crate::agent::CancelHandle::default();
    host.bind(binding(ToolContext::new(&dir.path).with_cancel(cancel.clone()), "").0);

    let waiting =
        tokio::spawn(async move { call(&kernel, "p_run", json!({ "command": "sleep 60" })).await });
    // Long enough for the child to exist, far short of the `[shell]` budget:
    // a run that ignored the handle would fail on the budget instead, in
    // thirty seconds rather than in one.
    tokio::time::sleep(Duration::from_millis(250)).await;
    cancel.cancel();

    let err = waiting.await.expect("the task joined").unwrap_err();
    assert!(err.contains("interrupted"), "{err}");
}

// ---------------------------------------------------------------------------
// wizard.agent
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_plugin_subagent_runs_through_the_spawn_tool() {
    let dir = TempDir::new("host-agent");
    let (kernel, host) = fixture(&dir).await;
    let client = OneAnswer::arc("the worker's report");
    let hooks = Arc::new(crate::ext::hooks::HookEngine::new(
        Vec::new(),
        dir.path.clone(),
        "host-test".to_string(),
    ));
    let spawn = Arc::new(crate::agent::subagent::SpawnSubagentTool::new(
        crate::agent::subagent::builtin_configs(),
        Arc::clone(&client) as Arc<dyn LlmProvider>,
        Arc::new(ToolRegistry::new()),
        hooks,
    ));
    assert_eq!(spawn.name(), SPAWN_SUBAGENT_TOOL_NAME);
    host.bind(Binding {
        ctx: ToolContext::new(&dir.path),
        client: Arc::clone(&client) as Arc<dyn LlmProvider>,
        model: "test-model".to_string(),
        spawn: Some(spawn as Arc<dyn Tool>),
    });

    let out = call(&kernel, "p_delegate", json!({ "task": "count the files" }))
        .await
        .unwrap();
    assert!(out.contains("the worker's report"), "{out}");

    // The plugin names itself in the brief, so a user reading a subagent pane
    // can tell who asked for the run.
    let asked = client.asked();
    let brief = format!("{:?}", asked.last().expect("the sub-run asked the model"));
    assert!(brief.contains("'probe' plugin"), "{brief}");
}

#[tokio::test]
async fn a_plugin_subagent_is_refused_when_no_agent_is_bound() {
    let dir = TempDir::new("host-agent-unbound");
    let (kernel, _host) = fixture(&dir).await;
    let err = call(&kernel, "p_delegate", json!({ "task": "x" }))
        .await
        .unwrap_err();
    assert!(err.contains("no agent is attached"), "{err}");
}

/// A host call answers from the **bound agent**, not from the tool context of
/// the call that made it.
///
/// The two are different objects and nothing keeps them in step: `bind` is
/// per-agent and the tool context is per-call, so a tool invoked with one and
/// reaching the host gets the other. Here the binding says one directory and
/// the call says another, and `wizard.process.run` runs in the binding's.
///
/// Recorded as a test because it is a real constraint on what can be ported,
/// and the `todo` port is where it bites: `ToolContext::todos` is the list the
/// TUI draws, a plain subagent is deliberately given a *fresh* one
/// (`subagent::spawn`), and a plugin reaching it through the host would write
/// the bound agent's list from a subagent's call, the parent's todo band
/// filling up with a subagent's scratch work. Closing the gap means threading
/// the calling context through `VmRequest` into every `wizard.*` closure,
/// which capture their host once when the VM is built; that is a kernel change
/// and not a plugin one.
#[tokio::test]
async fn a_host_call_answers_from_the_bound_agent_not_from_the_calling_tool_context() {
    let dir = TempDir::new("host-binding-scope");
    let (kernel, host) = fixture(&dir).await;

    let bound_dir = dir.path.join("the-agents-directory");
    std::fs::create_dir_all(&bound_dir).expect("a directory");
    let (bound, _client) = binding(ToolContext::new(&bound_dir), "unused");
    host.bind(bound);

    // `call` executes the tool with a context rooted at the kernel's project
    // root, which is the *parent* of the bound one.
    let out = call(&kernel, "p_run", json!({ "command": "pwd" }))
        .await
        .expect("pwd ran");
    assert!(
        out.trim().ends_with("the-agents-directory"),
        "the host answered from the binding, not the call: {out}"
    );
}
