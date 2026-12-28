//! `wizard -p --harness FILE`: run a lab harness with no Python. It is
//! `run.py` and `box.py` over [`crate::agent::kernel`], without private mounts
//! or snapshots, and leaves the run directory `store.py` reads.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::agent::kernel::{self, Json, Map, State};
use crate::agent::permissions::{Decision, Policy};
use crate::agent::sample::{Ask, Kind, Sampler, Update};
use crate::agent::{AgentEvent, CancelHandle, DoneReason};
use crate::cli::{Cli, OutputFormat};
use crate::config::{Config, ProviderConfig};
use crate::headless::output::{EventSink, JsonSink, StreamJsonSink, TextSink, eprint_line};
use crate::llm::usage::Billing;
use crate::llm::{ChatMessage, ContentBlock, ToolSpec};
use crate::platform::process::{kill_group, reap_group_with};
use crate::platform::secrets::write_atomic;
use crate::tools::file::write_whole;
use crate::tools::{ToolAccess, ToolOutput};

/// Bytes a command may print before it is killed: `yes` fills a disk in a minute.
const MOST: u64 = 1 << 30;

/// Bytes of a command. The kernel takes 128 KB in one argument.
const LONG: usize = 100_000;
/// The command from a file, as `bash -c` would run it.
const LONG_WAY: &str = "set -- \"$(<\"$1\")\"; eval \"set --\n$1\"";

const WHY_PLAIN: &str =
    "run by `wizard -p --harness`, which has no private mounts or file snapshots";

/// The other side of `lab verify`: what `serve()` in verify.py does.
pub fn core() -> Result<i32> {
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lines() {
        let answer =
            answer(&line?).unwrap_or_else(|err| Json::from([("error", format!("{err:#}").into())]));
        writeln!(out, "{}", kernel::canonical(&answer))?;
        out.flush()?;
    }
    Ok(0)
}

fn answer(line: &str) -> Result<Json> {
    let case = Json::parse(line)?;
    let harness = kernel::lower(case.at("spec")?, case.str_at("model")?)?;
    let mut state = State::new(harness.clone(), &case, &[])?;
    let mut next = vec![state.action_text()?.into()];
    for event in case.list_at("log")? {
        state.add(event)?;
        next.push(state.action_text()?.into());
    }
    Ok(Json::from([
        ("harness", Json::Map(harness)),
        ("next", Json::List(next)),
    ]))
}

/// Run the task under `--harness`: exit code 0 when done, 1 when a limit or a
/// stop ended it, 2 when the provider or the harness failed.
pub async fn run(config: Config, cli: Cli) -> i32 {
    match start(config, cli).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            2
        }
    }
}

/// Flags of an ordinary `-p` run that have no meaning here. Refused, because a
/// dropped system prompt would go unnoticed.
fn refuse_flags(cli: &Cli) -> Result<()> {
    let mut ignored = cli.ignored_top_level_flags();
    ignored.retain(|flag| {
        ![
            "--prompt",
            "--output-format",
            "--max-hours",
            "--provider",
            "--harness",
            "--disallowedTools",
        ]
        .contains(flag)
    });
    let claude = &cli.claude;
    for (flag, set) in [
        ("--system-prompt", claude.system_prompt.is_some()),
        ("--system-prompt-file", claude.system_prompt_file.is_some()),
        (
            "--append-system-prompt",
            claude.append_system_prompt.is_some(),
        ),
        (
            "--append-system-prompt-file",
            claude.append_system_prompt_file.is_some(),
        ),
        ("--tools", claude.tools.is_some()),
        ("--mcp-config", !claude.mcp_config.is_empty()),
        ("--agent", claude.agent.is_some()),
        ("--agents", claude.agents.is_some()),
        ("--json-schema", claude.json_schema.is_some()),
        ("--input-format", claude.input_format.is_some()),
        ("--no-session-persistence", claude.no_session_persistence),
    ] {
        if set {
            ignored.push(flag);
        }
    }
    if !ignored.is_empty() {
        bail!(
            "--harness does not support {}; the harness file says what the model is told and \
             can use, so drop them",
            ignored.join(", ")
        );
    }
    Ok(())
}

async fn start(config: Config, cli: Cli) -> Result<i32> {
    refuse_flags(&cli)?;
    let path = cli.harness.as_deref().context("no harness")?;
    let spec = std::fs::read_to_string(path)
        .map_err(anyhow::Error::from)
        .and_then(|text| Json::parse(&text))
        .with_context(|| format!("can't read the harness {}", path.display()))?;
    let task = kernel::strip(cli.prompt.as_deref().unwrap_or_default()).to_string();
    if task.is_empty() {
        bail!("the task is empty");
    }
    let model = config.active().model.clone();
    if model.is_empty() {
        bail!("which model? Pass --model");
    }
    let mut harness = kernel::lower(&spec, &model)?;
    kernel::plain(&mut harness)?;
    // A flag beats the file, and the run records what was used.
    if cli.claude.effort.is_some()
        && let Some(effort) = config.reasoning_effort
    {
        harness.insert("effort", effort.as_str());
    }
    if let Some(turns) = cli.claude.max_turns.filter(|turns| *turns > 0) {
        let steps = harness.get("steps").and_then(Json::as_int).unwrap_or(0);
        if steps <= 0 || i128::from(turns) < steps {
            harness.insert("steps", i128::from(turns));
        }
    }
    let max_secs = cli
        .max_hours
        .map(crate::services::schedule::max_hours_duration)
        .transpose()?;
    let max_usd = cli.claude.max_budget_usd;

    let home = match std::env::var_os("LAB_HOME").filter(|home| !home.is_empty()) {
        Some(home) => std::path::absolute(home)?,
        None => std::path::absolute(Config::wizard_dir()?)?.join("lab"),
    };
    let dir = std::env::current_dir()?.canonicalize()?;
    let dir_name = dir
        .to_str()
        .context("the working directory's name is not UTF-8")?;
    let (id, path) = claim(&home)?;
    let log = lock(&path.join("log.jsonl"))?;
    let head = Json::from([
        ("id", id.as_str().into()),
        ("created", now().as_secs().into()),
        (
            "harness",
            kernel::sha(&Json::Map(harness.clone()))[..12].into(),
        ),
        ("dir", dir_name.into()),
        ("files", dir_name.into()),
        ("model", model.as_str().into()),
        (
            "provider",
            cli.provider.as_deref().unwrap_or_default().into(),
        ),
        ("private", false.into()),
        ("snapshots", false.into()),
        ("why_plain", WHY_PLAIN.into()),
        ("max_usd", max_usd.unwrap_or(0.0).into()),
        ("max_secs", max_secs.map_or(0.0, |d| d.as_secs_f64()).into()),
        ("named", Vec::new().into()),
    ]);
    let state = State::new(harness.clone(), &head, &[])?;
    write_json(&path.join("harness.json"), &Json::Map(harness))?;
    shim(&path.join("bin"))?;
    let scratch = path.join("tmp/lab");
    std::fs::create_dir_all(&scratch)?;

    let sink = sink(&config, &cli, &dir, &id, &state);
    let (_, settings) = crate::ext::hooks::load_specs(&dir);
    let policy = crate::agent::permissions::build(&config, &settings, &dir);
    let stop = CancelHandle::default();
    let watcher = tokio::spawn(watch(path.join("stop"), stop.clone()));
    let mut run = Run {
        provider: config.active(),
        id,
        dir,
        home,
        path,
        scratch,
        log,
        state,
        usd: 0.0,
        max_usd,
        max_secs,
        window: None,
        started: Instant::now(),
        since: Instant::now(),
        stop,
        policy,
        sink,
        groups: Vec::new(),
        loose: JoinSet::new(),
        queue: VecDeque::new(),
    };
    run.add(Json::from([("kind", "user".into()), ("text", task.into())]))?;
    // Written last: a directory with a head.json is a run, and this one is locked.
    write_json(&run.path.join("head.json"), &head)?;
    run.sink.start();

    let sampler = Sampler::new(config);
    let outcome = run.drive(&sampler, &model).await;
    for group in run.groups.drain(..) {
        kill_group(group);
    }
    watcher.abort();

    let (status, why) = match outcome {
        Ok(end) => end,
        Err(err) => ("harness error".to_string(), Some(format!("{err:#}"))),
    };
    let mut end = Map::default();
    end.insert("kind", "end");
    end.insert("status", status.as_str());
    if why.is_some() || status == "stopped" || status == "out of time" {
        end.insert("secs", round(run.since.elapsed().as_secs_f64(), 1));
    }
    if let Some(why) = &why {
        end.insert("why", why.as_str());
        run.sink.event(AgentEvent::Error(why.clone()));
    }
    run.add(Json::Map(end))?;
    let (reason, code) = match status.as_str() {
        "done" => (DoneReason::Completed, 0),
        "out of steps" | "out of money" | "out of context" => (DoneReason::MaxSteps, 1),
        "out of time" => (DoneReason::TimeLimit, 1),
        "stopped" => (DoneReason::Stopped, 1),
        "gave up" => (DoneReason::CircuitBreaker, 1),
        _ => (DoneReason::CircuitBreaker, 2),
    };
    run.sink.annotate("lab_run", run.id.clone().into());
    run.sink.annotate("lab_status", status.clone().into());
    // The sinks' own meter counts nothing on a subscription, and would blame
    // the turn limit.
    if status == "out of money" {
        run.sink.annotate("subtype", "error_max_budget_usd".into());
        run.sink
            .annotate("terminal_reason", "budget_exhausted".into());
        run.sink
            .annotate("errors", vec!["Reached maximum budget"].into());
    }
    run.sink.finish(reason);
    if code != 0 && cli.output_format == OutputFormat::Text {
        eprint_line(&format!(
            "wizard: {status}; `wizard lab show {}` has what it did",
            run.id
        ));
    }
    Ok(code)
}

fn sink(config: &Config, cli: &Cli, dir: &Path, id: &str, state: &State) -> Box<dyn EventSink> {
    let info = || {
        let tools: Vec<String> = state
            .harness
            .get("tools")
            .and_then(Json::as_list)
            .unwrap_or_default()
            .iter()
            .filter_map(|tool| tool.as_str().map(str::to_string))
            .collect();
        crate::claude::stream::info::describe(
            config,
            dir,
            id,
            &tools,
            &[],
            crate::claude::stream::info::StreamFlags::from_flags(&cli.claude),
        )
    };
    match cli.output_format {
        OutputFormat::Text => Box::new(TextSink::new(
            Arc::new(crate::platform::progress::TurnSpinner::new()),
            cli.claude.verbose,
        )),
        OutputFormat::Json => Box::new(JsonSink::stdout().with_info(info(), None)),
        OutputFormat::StreamJson => Box::new(StreamJsonSink::stdout().with_info(info(), None)),
    }
}

/// A new, empty `runs/r<n>`.
fn claim(home: &Path) -> Result<(String, PathBuf)> {
    let runs = home.join("runs");
    std::fs::create_dir_all(&runs).with_context(|| format!("creating {}", runs.display()))?;
    // Numbers are never used twice, so the last one is kept beside the runs.
    let last = home.join("last");
    let used = std::fs::read_to_string(&last)
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok());
    let mut n = std::fs::read_dir(&runs)?
        .flatten()
        .filter_map(|entry| {
            entry
                .file_name()
                .to_str()?
                .strip_prefix('r')?
                .parse::<u64>()
                .ok()
        })
        .chain(used)
        .max()
        .unwrap_or(0);
    loop {
        n += 1;
        let path = runs.join(format!("r{n}"));
        match std::fs::create_dir(&path) {
            Ok(()) => {
                write_atomic(&last, n.to_string().as_bytes())
                    .with_context(|| format!("writing {}", last.display()))?;
                return Ok((format!("r{n}"), path));
            }
            // Another process took the number.
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err).with_context(|| format!("creating {}", path.display())),
        }
    }
}

/// The log, held under `flock` for as long as the run goes: that is how
/// `lab ls` knows it is running.
fn lock(path: &Path) -> Result<File> {
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    // SAFETY: `log` owns the descriptor and outlives the call.
    if unsafe { libc::flock(log.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("locking {}", path.display()));
    }
    Ok(log)
}

fn write_json(path: &Path, value: &Json) -> Result<()> {
    write_atomic(path, format!("{}\n", kernel::canonical(value)).as_bytes())
        .with_context(|| format!("writing {}", path.display()))
}

/// `lab` on the PATH of every command, running this binary.
fn shim(bin: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(bin)?;
    let wizard = std::env::current_exe().context("finding the wizard binary")?;
    let quoted = wizard.to_string_lossy().replace('\'', r"'\''");
    let path = bin.join("lab");
    std::fs::write(&path, format!("#!/bin/sh\nexec '{quoted}' lab \"$@\"\n"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// Cancel once on a signal, or when `lab stop` asks for this run.
async fn watch(asked: PathBuf, stop: CancelHandle) {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut interrupt), Ok(mut terminate)) = (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
    ) else {
        return;
    };
    let file = async {
        while !asked.exists() {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    };
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
        () = file => {}
    }
    stop.cancel();
}

fn now() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

fn round(secs: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (secs * scale).round() / scale
}

/// Why a run ended, and what the provider said if that was it.
type End = (String, Option<String>);

/// One run: `Driver` in run.py.
struct Run {
    /// Whose rates the replies are billed at.
    provider: ProviderConfig,
    id: String,
    dir: PathBuf,
    home: PathBuf,
    path: PathBuf,
    scratch: PathBuf,
    log: File,
    state: State,
    usd: f64,
    max_usd: Option<f64>,
    max_secs: Option<Duration>,
    window: Option<i128>,
    started: Instant,
    /// When the log last grew. What is cut off after that took this long.
    since: Instant,
    stop: CancelHandle,
    policy: Policy,
    sink: Box<dyn EventSink>,
    /// The process group of every command, for what `&` left running.
    groups: Vec<u32>,
    /// Watches of output that something in the background still writes.
    loose: JoinSet<()>,
    /// What others left in the inbox, each with its file, waiting for the calls
    /// to be answered.
    queue: VecDeque<(PathBuf, Json)>,
}

impl Run {
    fn add(&mut self, event: Json) -> Result<()> {
        self.since = Instant::now();
        let line = format!("{}\n", kernel::canonical(&event));
        self.log
            .write_all(line.as_bytes())
            .context("writing the run's log")?;
        self.state.add(&event)
    }

    fn result(&mut self, id: &str, text: &str, exit: Option<i32>, secs: f64) -> Result<()> {
        self.add(Json::from([
            ("kind", "result".into()),
            ("id", id.into()),
            ("text", text.into()),
            ("exit", exit.map(i128::from).into()),
            ("secs", secs.into()),
        ]))
    }

    async fn drive(&mut self, sampler: &Sampler, model: &str) -> Result<End> {
        let end = |status: &str| Ok((status.to_string(), None));
        loop {
            if self.stop.is_cancelled() {
                return end("stopped");
            }
            if self.state.pending.is_empty() {
                self.inbox()?;
                self.deliver()?;
            }
            let todo = self.state.decide()?;
            match todo.str_at("do")? {
                "end" => return end(todo.str_at("status")?),
                "note" => {
                    self.add(Json::from([
                        ("kind", "note".into()),
                        ("why", todo.at("why")?.clone()),
                        ("text", todo.at("text")?.clone()),
                    ]))?;
                    // What was said before is not the answer any more.
                    self.sink.event(AgentEvent::Done {
                        reason: DoneReason::Completed,
                    });
                }
                "rewrite" => self.add(todo.at("event")?.clone())?,
                "refuse" => {
                    for call in todo.list_at("calls")? {
                        self.result(call.str_at("id")?, todo.str_at("text")?, None, 0.0)?;
                    }
                }
                "exec" => {
                    self.execute(todo.list_at("calls")?).await?;
                }
                _ => {
                    if self.max_usd.is_some_and(|most| self.usd >= most) {
                        return end("out of money");
                    }
                    if self.left().is_zero() {
                        return end("out of time");
                    }
                    if let Some(why) = self.sample(sampler, model).await? {
                        return Ok(why);
                    }
                }
            }
        }
    }

    fn left(&self) -> Duration {
        self.max_secs.map_or(Duration::MAX, |most| {
            most.saturating_sub(self.started.elapsed())
        })
    }

    /// One model call. Gives how the run ends if the provider had no reply.
    async fn sample(&mut self, sampler: &Sampler, model: &str) -> Result<Option<End>> {
        let sha = self.state.request_sha()?;
        self.add(Json::from([
            ("kind", "sample".into()),
            ("step", (self.state.step + 1).into()),
            ("sha", sha.into()),
            ("snap", Json::Null),
            ("at", round(now().as_secs_f64(), 1).into()),
        ]))?;
        let messages: Vec<ChatMessage> =
            serde_json::from_str(self.state.messages_text()?).context("the run's messages")?;
        let mut tools = Vec::new();
        for tool in kernel::tools(&self.state.harness)? {
            tools.push(ToolSpec::function(
                tool.str_at("name")?,
                tool.str_at("description")?,
                serde_json::from_str(&kernel::canonical(tool.at("parameters")?))?,
            ));
        }
        let effort = match self
            .state
            .harness
            .get("effort")
            .and_then(Json::as_str)
            .unwrap_or_default()
        {
            "" => None,
            effort => Some(
                serde_json::from_value(effort.into())
                    .with_context(|| format!("harness key 'effort' can't be '{effort}'"))?,
            ),
        };
        let ask = Ask {
            provider: None,
            model: Some(model.to_string()),
            messages,
            tools,
            effort,
        };
        let began = Instant::now();
        let (send, mut updates) = mpsc::unbounded_channel();
        let deadline = self.max_secs.map(|_| began + self.left());
        let stop = self.stop.clone();
        let sink = &mut self.sink;
        let call = async {
            tokio::join!(sampler.sample(ask, send), async {
                while let Some(update) = updates.recv().await {
                    match update {
                        Update::Text(text) => sink.event(AgentEvent::TextDelta(text)),
                        Update::Thinking(text) => sink.event(AgentEvent::ThinkingDelta(text)),
                        Update::Retry { in_secs, error } => {
                            eprint_line(&format!("wizard: {error}; again in {in_secs:.0}s"));
                            sink.event(AgentEvent::StreamRetrying);
                        }
                    }
                }
            })
            .0
        };
        let reply = tokio::select! {
            biased;
            () = stop.cancelled() => return Ok(None),
            () = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
                    None => std::future::pending().await,
                }
            } => return Ok(None),
            reply = call => reply,
        };
        let mut reply = match reply {
            Ok(reply) => reply,
            Err(failure) => {
                let why = Some(format!("{model}: {}", failure.message));
                if !matches!(failure.kind, Kind::Context) {
                    return Ok(Some(("model error".to_string(), why)));
                }
                // Too long for the model. Old output goes, and if there is
                // none, all but the last step's.
                let mut results = self.state.droppable(None)?;
                if results.0.is_empty() {
                    let steps: Vec<i128> = (0..self.state.step).collect();
                    results = self.state.droppable(Some(&steps))?;
                }
                if results.0.is_empty() {
                    return Ok(Some(("out of context".to_string(), why)));
                }
                self.add(self.state.rewrite(results, "too long")?)?;
                return Ok(None);
            }
        };
        let secs = round(began.elapsed().as_secs_f64(), 3);
        self.usd += reply.cost_usd.unwrap_or(0.0);
        self.window = reply.window.map(i128::from).or(self.window);
        self.sink.event(AgentEvent::Usage {
            prompt_tokens: reply.usage.prompt,
            completion_tokens: reply.usage.output,
            cache_read_tokens: reply.usage.cache_read,
            cache_write_tokens: reply.usage.cache_write,
            cache_write_1h_tokens: reply.usage.cache_write_1h,
            billed_by: Some(Box::new(Billing::new(&self.provider, &reply.model))),
            api_ms: u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
        });
        // Some providers number the calls of each reply from 0.
        for block in &mut reply.message.content {
            if let ContentBlock::ToolUse(call) = block
                && self.state.answered(&call.id)
            {
                call.id = format!("{}_{}", call.id, self.state.step + 1);
            }
        }
        let done = Json::parse(&serde_json::to_string(&reply)?)?;
        self.add(Json::from([
            ("kind", "reply".into()),
            ("message", done.at("message")?.clone()),
            ("stop", done.at("stop")?.clone()),
            ("model", done.at("model")?.clone()),
            ("provider", done.at("provider")?.clone()),
            ("usage", done.at("usage")?.clone()),
            ("usd", done.at("cost_usd")?.clone()),
            ("window", done.at("window")?.clone()),
            ("secs", secs.into()),
        ]))?;
        if self.state.pending.is_empty() {
            self.step_completed();
        }
        Ok(None)
    }

    fn step_completed(&mut self) {
        let step = u32::try_from(self.state.step).unwrap_or(u32::MAX);
        self.sink.event(AgentEvent::StepCompleted { step });
    }

    /// Take what `lab` commands left for this run: money spent on copies,
    /// steps to forget, something the user said.
    fn inbox(&mut self) -> Result<()> {
        let Ok(folder) = std::fs::read_dir(self.path.join("inbox")) else {
            return Ok(());
        };
        let mut paths: Vec<PathBuf> = folder
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        paths.sort();
        let mut spent = 0.0;
        let mut counted = Vec::new();
        for path in paths {
            if self.queue.iter().any(|(queued, _)| *queued == path) {
                continue;
            }
            let event = Json::parse(&std::fs::read_to_string(&path)?)?;
            if event.str_at("kind")? == "spent" {
                spent += kernel::canonical(event.at("usd")?).parse().unwrap_or(0.0);
                counted.push(path);
            } else {
                self.queue.push_back((path, event));
            }
        }
        if spent != 0.0 {
            self.usd += spent;
            self.add(Json::from([
                ("kind", "spent".into()),
                ("usd", round(spent, 6).into()),
            ]))?;
        }
        for path in counted {
            std::fs::remove_file(&path)?;
        }
        Ok(())
    }

    fn deliver(&mut self) -> Result<()> {
        while let Some((path, event)) = self.queue.pop_front() {
            if event.str_at("kind")? == "user" {
                self.add(event)?;
                self.sink.event(AgentEvent::Done {
                    reason: DoneReason::Completed,
                });
            } else {
                let steps: Vec<i128> = event
                    .list_at("steps")?
                    .iter()
                    .filter_map(Json::as_int)
                    .collect();
                let results = self.state.droppable(Some(&steps))?;
                if !results.0.is_empty() {
                    let event = self.state.rewrite(results, "forget")?;
                    self.add(event)?;
                }
            }
            // Not before it is in the log: a kill in between would lose it.
            std::fs::remove_file(&path)?;
        }
        Ok(())
    }

    fn meter(&self) -> String {
        let tokens = count(self.state.tokens);
        let used = match self.window {
            Some(window) if window != 0 => format!("{tokens} of {} tokens", count(window)),
            _ => format!("{tokens} tokens"),
        };
        format!(
            "[step {}, context {used}, ${:.2}, {}]",
            self.state.step,
            self.usd,
            span(self.started.elapsed().as_secs())
        )
    }

    /// Run the calls of the last reply. A stop leaves the rest unanswered.
    async fn execute(&mut self, calls: &[Json]) -> Result<()> {
        for (n, call) in calls.iter().enumerate() {
            let function = call.at("function")?;
            let name = function.str_at("name")?;
            let args = function.at("arguments")?;
            let shown: serde_json::Value =
                serde_json::from_str(&kernel::canonical(args)).unwrap_or_default();
            self.sink.event(AgentEvent::ToolStarted {
                name: name.to_string(),
                args: shown.clone(),
            });
            let offered = self
                .state
                .harness
                .get("tools")
                .and_then(Json::as_list)
                .is_some_and(|tools| tools.iter().any(|tool| tool.as_str() == Some(name)));
            let number = format!("{}.{}", self.state.step, n + 1);
            let mut failed = false;
            let done = match name {
                "bash" | "edit" if let Some(why) = self.refused(name, args) => {
                    failed = true;
                    self.sink.event(AgentEvent::ToolDenied {
                        name: name.to_string(),
                        args: shown,
                    });
                    Some((format!("Not run: {why}"), None, 0.0))
                }
                "bash" if offered => self.bash(args, &number).await?,
                "edit" if offered => Some(self.edit(args)),
                _ => Some((format!("There is no tool '{name}'."), None, 0.0)),
            };
            let Some((mut words, exit, secs)) = done else {
                return Ok(());
            };
            self.inbox()?;
            if n + 1 == calls.len() && self.state.harness.get("meter").is_some_and(Json::truthy) {
                words = format!("{words}\n\n{}", self.meter());
            }
            self.result(call.str_at("id")?, &words, exit, secs)?;
            let output = if failed || exit.is_some_and(|code| code != 0) {
                ToolOutput::error(words)
            } else {
                ToolOutput::ok(words)
            };
            self.sink.event(AgentEvent::ToolFinished {
                name: name.to_string(),
                output,
            });
        }
        self.step_completed();
        Ok(())
    }

    /// What the user's permission rules have against a call. Nobody is there to
    /// ask, so a call that needs approval is refused as well.
    fn refused(&self, name: &str, args: &Json) -> Option<String> {
        let args = serde_json::from_str(&kernel::canonical(args)).unwrap_or_default();
        let (tool, access) = match name {
            "bash" => ("execute", ToolAccess::Execute),
            _ => ("edit_file", ToolAccess::Edit),
        };
        match self.policy.check(tool, access, &args) {
            Decision::Allow => None,
            Decision::Deny(why) | Decision::Ask(why) | Decision::Judge(why) => Some(why),
        }
    }

    /// `tool_bash` in run.py. `None` when the run was stopped under the command.
    async fn bash(&mut self, args: &Json, number: &str) -> Result<Option<Done>> {
        let harness = |key: &str| self.state.harness.get(key).and_then(Json::as_int);
        let (command, limit) = match bash_args(
            args,
            harness("timeout").unwrap_or(0),
            harness("max_timeout").unwrap_or(0),
        ) {
            Ok(args) => args,
            Err(why) => {
                let words = format!("Not run: bad arguments for bash ({why}).");
                return Ok(Some((words, None, 0.0)));
            }
        };
        let limit = limit.min(i128::from(self.left().as_secs()) + 1);
        let output = usize::try_from(harness("output").unwrap_or(0)).unwrap_or(usize::MAX);
        let out = self.scratch.join(format!("{number}.txt"));
        // What keeps a command from running is the model's to hear, and often its own doing.
        Ok(match self.follow(command, limit, output, out).await {
            Ok(done) => done,
            Err(err) => {
                let words = format!("The command could not be run: {err:#}\n[exit 126]");
                Some((words, Some(126), 0.0))
            }
        })
    }

    /// `execute` in box.py.
    async fn follow(
        &mut self,
        command: &str,
        limit: i128,
        output: usize,
        out: PathBuf,
    ) -> Result<Option<Done>> {
        // By this and not by its name from here on, since the command may delete it.
        let mut file = place_for(&out)?;
        let there = self.dir.ancestors().find(|dir| dir.is_dir());
        let there = there.unwrap_or(Path::new("/")).to_path_buf();
        if there != self.dir {
            let (dir, there) = (self.dir.display(), there.display());
            writeln!(file, "[{dir} is gone, so this ran in {there}]")?;
        }
        let depth: u64 = std::env::var("LAB_DEPTH")
            .ok()
            .and_then(|depth| depth.parse().ok())
            .unwrap_or(0);
        let mut search = self.path.join("bin").into_os_string();
        search.push(":");
        search.push(std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()));

        let mut bash = tokio::process::Command::new("bash");
        let script = out.with_extension("txt.sh");
        if command.len() > LONG {
            std::fs::write(&script, command)?;
            bash.args(["-c", LONG_WAY, "bash"]).arg(&script);
        } else {
            bash.arg("-c").arg(command);
        }
        bash.current_dir(&there)
            .stdin(Stdio::null())
            .stdout(file.try_clone()?)
            .stderr(file.try_clone()?)
            .env("LAB_RUN", &self.id)
            .env("LAB_HOME", &self.home)
            .env("LAB_DEPTH", (depth + 1).to_string())
            .env("LAB_LIMIT", limit.to_string())
            .env("PATH", search)
            .env("PAGER", "cat")
            .env("GIT_PAGER", "cat")
            .env("TERM", "dumb");
        // In a git hook these name the repository the hook is of, and git would work on that
        // one from anywhere.
        for name in [
            "DIR",
            "WORK_TREE",
            "INDEX_FILE",
            "PREFIX",
            "COMMON_DIR",
            "OBJECT_DIRECTORY",
            "ALTERNATE_OBJECT_DIRECTORIES",
            "SHALLOW_FILE",
            "GRAFT_FILE",
            "NAMESPACE",
        ] {
            bash.env_remove(format!("GIT_{name}"));
        }
        for name in crate::platform::shell::hidden_env() {
            bash.env_remove(name);
        }
        // A session of its own, so no terminal to stop and ask on.
        // SAFETY: `setsid` is async-signal-safe.
        unsafe {
            bash.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let began = Instant::now();
        let mut child = bash.spawn()?;
        let group = child.id().context("bash has no pid")?;
        self.groups.push(group);
        reap_group_with(std::process::id(), group);

        let allowed = Duration::from_secs(u64::try_from(limit).unwrap_or(u64::MAX));
        let mut killed = String::new();
        let status = loop {
            let left = allowed.saturating_sub(began.elapsed());
            if left.is_zero() {
                killed = format!("after {limit}s; pass a longer timeout if it needs one");
            } else if file.metadata().is_ok_and(|meta| meta.len() > MOST) {
                killed = format!("because it printed more than {} GB", MOST >> 30);
            } else {
                tokio::select! {
                    status = child.wait() => break status?,
                    () = tokio::time::sleep(left.min(Duration::from_secs(1))) => continue,
                    () = self.stop.cancelled() => {
                        kill_group(group);
                        child.wait().await?;
                        return Ok(None);
                    }
                }
            }
            kill_group(group);
            break child.wait().await?;
        };
        // A shell killed by a signal is 128 + the signal, as in any shell.
        let code = status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
        let secs = round(began.elapsed().as_secs_f64(), 3);
        if command.len() > LONG {
            let _ = std::fs::remove_file(&script);
        }
        let writes = !writers(&file).is_empty();
        let done = read(&out, &mut file, output, writes)?;
        let mut words = clip(&done, output, &out).trim_end_matches('\n').to_string();
        if writes {
            let goes = if done.lost {
                "the file with what it prints was deleted".to_string()
            } else {
                format!("what it prints goes to {}", out.display())
            };
            words = format!("{words}\n[still running in the background; {goes}]");
            self.loose.spawn(tend(file));
        }
        if !killed.is_empty() {
            words = format!("{words}\n[killed {killed}]");
        } else if code != 0 {
            words = format!("{words}\n[exit {code}]");
        }
        let words = words.trim_start_matches('\n');
        let words = if words.is_empty() {
            "[no output]"
        } else {
            words
        };
        Ok(Some((words.to_string(), Some(code), secs)))
    }

    /// `tool_edit` in run.py with `edit` in box.py.
    fn edit(&self, args: &Json) -> Done {
        let text = |key: &str| args.at(key).map(Json::as_str);
        let (path, old, new) = match (text("path"), text("old"), text("new")) {
            (Ok(Some(path)), Ok(Some(old)), Ok(Some(new))) if !path.contains('\0') => {
                (path, old, new)
            }
            (path, old, new) => {
                let why = path.and(old).and(new).map_or_else(
                    |err| err.to_string(),
                    |_| "`path`, `old` and `new` must be text".to_string(),
                );
                return (
                    format!("Not run: bad arguments for edit ({why})."),
                    None,
                    0.0,
                );
            }
        };
        match edit(&self.dir.join(path), old, new) {
            Ok(created) => {
                let did = if created { "Created" } else { "Edited" };
                (format!("{did} {path}."), Some(0), 0.0)
            }
            Err(why) => (format!("{path} was not changed: {why}."), Some(1), 0.0),
        }
    }
}

/// What a tool gives: the words, the exit code and how long it took.
type Done = (String, Option<i32>, f64);

/// The command and its time limit, read as `tool_bash` reads them.
fn bash_args(args: &Json, default: i128, most: i128) -> Result<(&str, i128)> {
    let command = args.at("command")?;
    let Some(command) = command.as_str().filter(|c| !c.contains('\0')) else {
        bail!("`command` must be text");
    };
    let asked = args.as_map().and_then(|args| args.get("timeout"));
    let asked = match asked.filter(|value| value.truthy()) {
        None => default,
        Some(Json::Float(f)) if f.is_finite() => *f as i128,
        Some(Json::Bool(_)) => 1,
        Some(Json::Str(word)) => kernel::strip(word)
            .parse()
            .with_context(|| format!("`timeout` should be a number, not '{word}'"))?,
        Some(value) => value.as_int().context("`timeout` should be a number")?,
    };
    Ok((command, asked.min(most).max(1)))
}

/// A command's output: its size, and all of it as `start` if it is short
/// enough, else as much from the start and the end. `lost` when there is more
/// to it, or will be, and it is no longer at its path.
struct Output {
    size: u64,
    start: String,
    end: String,
    lost: bool,
}

/// A file for a command's output, or one without a name where a command put
/// something else there: only another command can take that away.
fn place_for(path: &Path) -> std::io::Result<File> {
    let named = || {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let mut options = File::options();
        options.read(true).write(true).create(true).truncate(true);
        options.open(path)
    };
    named().or_else(|_| tempfile::tempfile())
}

/// Which file it is, whatever it is called.
fn id(meta: std::io::Result<std::fs::Metadata>) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    meta.ok().map(|meta| (meta.dev(), meta.ino()))
}

/// The processes that have a file open as their output.
#[cfg(target_os = "linux")]
fn writers(file: &File) -> Vec<libc::pid_t> {
    let Some(out) = id(file.metadata()) else {
        return Vec::new();
    };
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|pid| {
            (1..=2).any(|fd| id(std::fs::metadata(format!("/proc/{pid}/fd/{fd}"))) == Some(out))
        })
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn writers(_: &File) -> Vec<libc::pid_t> {
    Vec::new()
}

/// Hold what runs in the background to the same limit on what it prints.
async fn tend(file: File) {
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let Ok(meta) = file.metadata() else {
            return;
        };
        let pids = writers(&file);
        if pids.is_empty() {
            return;
        }
        if meta.len() > MOST {
            for pid in pids {
                // SAFETY: plain syscall on a process of this run.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }
}

/// With `keep` the file stays, however little is in it so far.
fn read(path: &Path, file: &mut File, limit: usize, keep: bool) -> Result<Output> {
    // A character has at most 4 bytes.
    let most = u64::try_from(limit).unwrap_or(u64::MAX).saturating_mul(4);
    let size = file.metadata()?.len();
    let start = span_of(file, 0, size.min(most.saturating_add(4)))?;
    let from = size.saturating_sub(most).max(start.len() as u64);
    let end = span_of(file, from, size.saturating_sub(from))?;
    let text = String::from_utf8_lossy(&start).into_owned();
    let whole = end.is_empty() && text.chars().count() <= limit;
    let mut there = id(std::fs::metadata(path)) == id(file.metadata());
    if whole && !keep && there {
        std::fs::remove_file(path)?;
    }
    if !whole && !keep && !there {
        there = put_back(path, file).is_ok(); // the model is told of it
    }
    if whole {
        return Ok(Output {
            size,
            start: text,
            end: String::new(),
            lost: keep && !there,
        });
    }
    let both = text.clone() + &String::from_utf8_lossy(&end);
    Ok(Output {
        size,
        start: text.chars().take(limit).collect(),
        end: last(&both, limit).to_string(),
        lost: !there,
    })
}

/// Part of a file. Its offset stays: what the command left behind writes there.
fn span_of(file: &File, from: u64, len: u64) -> Result<Vec<u8>> {
    use std::os::unix::fs::FileExt;
    let mut data = vec![0; usize::try_from(len)?];
    let mut got = 0;
    while got < data.len() {
        match file.read_at(&mut data[got..], from + got as u64)? {
            0 => break, // it was cut off meanwhile
            n => got += n,
        }
    }
    data.truncate(got);
    Ok(data)
}

/// Write out again an output that the command deleted.
fn put_back(path: &Path, file: &mut File) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    file.seek(SeekFrom::Start(0))?;
    std::io::copy(file, &mut File::create(path)?).map(|_| ())
}

/// `text[-n:]`, which for 0 is all of it.
fn last(text: &str, n: usize) -> &str {
    match n
        .checked_sub(1)
        .and_then(|n| text.char_indices().nth_back(n))
    {
        Some((at, _)) => &text[at..],
        None => text,
    }
}

/// The output as the model gets it: all of it, or the start and the end, cut
/// where a line ends if it can be.
fn clip(done: &Output, limit: usize, path: &Path) -> String {
    if done.end.is_empty() {
        return done.start.clone();
    }
    let head: String = done.start.chars().take(limit / 2).collect();
    let head = head.rfind('\n').map_or(&head[..], |at| &head[..=at]);
    let tail = last(&done.end, limit / 2);
    let tail = match tail.find('\n') {
        Some(at) if at + 1 < tail.len() => &tail[at + 1..],
        _ => tail,
    };
    let size = count(done.size.into());
    let rest = if done.lost {
        "and the file with all of it was deleted".to_string()
    } else {
        format!("all of it in {}", path.display())
    };
    format!("{head}\n[cut here: this is {size} bytes long, {rest}]\n\n{tail}")
}

fn span(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, secs % 3600 / 60)
    }
}

fn count(n: i128) -> String {
    if n < 1000 {
        n.to_string()
    } else if n < 1_000_000 {
        format!("{:.0}k", n as f64 / 1000.0)
    } else {
        format!("{:.1}M", n as f64 / 1e6)
    }
}

/// Replace `old` by `new` in a file, or create it when `old` is empty. Says
/// whether it was created.
fn edit(path: &Path, old: &str, new: &str) -> Result<bool, String> {
    let why = |err: std::io::Error| {
        let text = err.to_string();
        text.split(" (os error").next().unwrap_or(&text).to_string()
    };
    if old.is_empty() {
        if path.exists() {
            return Err("it already exists; give the text to replace in `old`".to_string());
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(why)?;
        }
        write_whole(path, new.as_bytes()).map_err(why)?;
        return Ok(true);
    }
    let data = String::from_utf8(std::fs::read(path).map_err(why)?)
        .map_err(|_| "it is not UTF-8 text".to_string())?;
    let crlf = data.contains("\r\n") && !old.contains("\r\n");
    let dos = |s: &str| {
        if crlf {
            s.replace('\n', "\r\n")
        } else {
            s.to_string()
        }
    };
    let (old, new) = (dos(old), dos(new));
    let found = data.matches(&old).count();
    if found != 1 {
        let hint = if found == 0 {
            "Read the file again"
        } else {
            "Include more of the lines around it"
        };
        return Err(format!(
            "`old` appears {found} times in it, not once. {hint}"
        ));
    }
    write_whole(path, data.replace(&old, &new).as_bytes()).map_err(why)?;
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_cuts_as_box_py_does() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out");
        std::fs::write(&path, "short\n").unwrap();
        let done = read(&path, &mut File::open(&path).unwrap(), 100, false).unwrap();
        assert_eq!(clip(&done, 100, &path), "short\n");
        assert!(!path.exists(), "a short output leaves no file");

        let long: String = (0..100).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&path, &long).unwrap();
        let mut file = File::open(&path).unwrap();
        let words = clip(&read(&path, &mut file, 40, false).unwrap(), 40, &path);
        let cut = format!(
            "line 0\nline 1\n\n[cut here: this is 790 bytes long, all of it in {}]\n\nline 98\nline 99\n",
            path.display()
        );
        assert_eq!(words, cut);
        std::fs::remove_file(&path).unwrap();
        let words = clip(&read(&path, &mut file, 40, false).unwrap(), 40, &path);
        assert_eq!(words, cut);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), long, "put back");
    }

    #[test]
    fn edits_one_place_and_keeps_crlf() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/b");
        assert_eq!(edit(&path, "", "x\r\ny\r\nx"), Ok(true));
        assert!(edit(&path, "", "z").is_err());
        assert!(edit(&path, "x", "z").unwrap_err().contains("2 times"));
        assert_eq!(edit(&path, "x\ny", "1\n2"), Ok(false));
        assert_eq!(std::fs::read(&path).unwrap(), b"1\r\n2\r\nx");
    }

    #[test]
    fn takes_a_timeout_as_int_would() {
        let limit = |args: &str| {
            let args = Json::parse(args).unwrap();
            bash_args(&args, 120, 3600).map(|(_, limit)| limit).ok()
        };
        for (args, want) in [
            (r#"{"command":"x"}"#, Some(120)),
            (r#"{"command":"x","timeout":0}"#, Some(120)),
            (r#"{"command":"x","timeout":2.9}"#, Some(2)),
            (r#"{"command":"x","timeout":" 7 "}"#, Some(7)),
            (r#"{"command":"x","timeout":-5}"#, Some(1)),
            (r#"{"command":"x","timeout":1e99}"#, Some(3600)),
            (r#"{"command":"x","timeout":"soon"}"#, None),
            (r#"{"command":1}"#, None),
            (r#""x""#, None),
        ] {
            assert_eq!(limit(args), want, "{args}");
        }
    }
}
