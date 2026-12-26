//! `~/.wizard/evolution.jsonl`: what every evolution appends, and the
//! `wizard evolve list|undo` commands that read it back.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{EvolveOutcome, EvolveTier};
use crate::config::Config;
use crate::ext::mcp::McpConfig;
use crate::platform::exe_swap;
use crate::platform::text::clip;
use crate::tools::scripted::ScriptManifest;

/// `wizard evolve` subcommands. Self-contained: they read
/// `~/.wizard/evolution.jsonl` and touch the recorded artifacts directly,
/// no config load, no LLM.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum EvolveCmd {
    /// List recorded evolutions, most recent first (#1 is the newest).
    List,

    /// Undo evolution #N from `wizard evolve list`: delete the files a
    /// runtime evolution created, or restore the `.prev` binary for a deep
    /// one. Refuses when the artifacts are already gone.
    Undo {
        /// Entry number as shown by `wizard evolve list`.
        n: usize,
    },
}

/// Character cap on the failure detail stored in the evolution log, so one
/// pathological run cannot bloat `evolution.jsonl`.
const MAX_FAILURE_CHARS: usize = 8_000;

/// Suffix `evolve undo` parks the binary it just displaced under
/// (`wizard.undone`), so undoing an undo is still possible. Distinct from the
/// `.prev` and `.bak` suffixes `crate::platform::update` owns.
const UNDONE_BACKUP_SUFFIX: &str = "undone";

/// One line of `~/.wizard/evolution.jsonl`, every evolution, both tiers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvolutionEvent {
    pub timestamp: DateTime<Utc>,
    pub tier: EvolveTier,
    /// The user's request.
    pub description: String,
    pub outcome: EvolveOutcome,
    /// Unified diff over Wizard's source (deep evolve only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    /// Whether `cargo build --release --locked` succeeded (deep evolve only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_ok: Option<bool>,
}

/// JSONL record written to `~/.wizard/evolution.jsonl` when a deep evolve is
/// rejected by a gate (build, tests, smoke test) or fails to install.
///
/// Deliberately a separate shape from [`EvolutionEvent`], which describes a
/// change that actually landed: a rejected patch has no outcome, and inventing
/// one would make `evolve list`/`evolve undo` offer to undo something that was
/// never applied. Readers tell the two apart by the `"event"` key, the same
/// convention the publish plugin already uses in this file.
///
/// It carries the failing output on purpose. The next attempt (and the model
/// that authored the patch) can only avoid repeating a mistake it can read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeepFailureEvent {
    /// Fixed discriminator distinguishing this from [`EvolutionEvent`] lines.
    pub event: String,
    pub timestamp: DateTime<Utc>,
    /// The user's request.
    pub description: String,
    /// Which gate rejected the patch: `build`, `tests`, `smoke test`, or
    /// `install`.
    pub stage: String,
    /// Whether `cargo build --release --locked` got that far.
    pub build_ok: bool,
    /// Whether `cargo test --release --locked` got that far and passed.
    /// `None` when the build failed first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests_ok: Option<bool>,
    /// Tail of the failing output, capped at [`MAX_FAILURE_CHARS`].
    pub detail: String,
    /// The diff that was rejected, so it is recoverable and reviewable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
}

impl DeepFailureEvent {
    pub(super) fn new(
        description: &str,
        stage: &str,
        build_ok: bool,
        tests_ok: Option<bool>,
        detail: &str,
        diff: Option<&str>,
    ) -> Self {
        Self {
            event: "deep_failed".to_string(),
            timestamp: Utc::now(),
            description: description.to_string(),
            stage: stage.to_string(),
            build_ok,
            tests_ok,
            detail: clip(detail, MAX_FAILURE_CHARS, "…"),
            diff: diff.map(str::to_string),
        }
    }
}

/// Append `record` to the evolution log at `path` as one JSONL line, creating
/// the parent directory if needed.
///
/// The record and its newline go out in a single `write_all`, not a
/// `writeln!`: `write_fmt` issues one write per fragment, and two evolutions
/// logging at the same moment (a subagent and the session that spawned it, the
/// scheduler and an interactive run) would interleave under `O_APPEND` into
/// `{a}{b}\n\n`: one unparseable line, and both records lost to every reader
/// of `evolution.jsonl`.
pub(super) fn append(path: &Path, record: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_string(record).context("serializing evolution record")?;
    line.push('\n');
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?
        .write_all(line.as_bytes())
        .with_context(|| format!("writing {}", path.display()))
}

/// CLI entry point for `wizard evolve list|undo`: inspect and roll back the
/// evolution history in `~/.wizard/evolution.jsonl`. Self-contained, no
/// config load, no LLM.
pub fn run_history_cli(cmd: EvolveCmd) -> Result<i32> {
    let path = Config::evolution_log_path()?;
    match cmd {
        EvolveCmd::List => list_events(&path),
        EvolveCmd::Undo { n } => undo_event(&path, n),
    }
}

/// Read every parsable event from the evolution log; a missing file is an
/// empty history, malformed lines are skipped with a warning.
pub(super) fn read_events(path: &Path) -> Result<Vec<EvolutionEvent>> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).context(format!("reading {}", path.display())),
    };
    let mut events = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<EvolutionEvent>(line) {
            Ok(event) => events.push(event),
            // The publish plugin and [`DeepFailureEvent`] share this file
            // and mark themselves with an `"event"` key. They are not
            // evolutions with
            // an outcome to list or undo, so skip them without the noise
            // a genuinely corrupt line deserves.
            Err(err) => {
                let foreign = serde_json::from_str::<Value>(line)
                    .map(|value| value.get("event").is_some())
                    .unwrap_or(false);
                if !foreign {
                    tracing::warn!("skipping malformed evolution line: {err}");
                }
            }
        }
    }
    Ok(events)
}

/// Short outcome label for `evolve list`.
fn outcome_label(outcome: &EvolveOutcome) -> String {
    match outcome {
        EvolveOutcome::SkillAdded { name, .. } => format!("skill '{name}'"),
        EvolveOutcome::McpServerRegistered { name } => format!("mcp server '{name}'"),
        EvolveOutcome::ScriptedToolAdded { name, .. } => format!("scripted tool '{name}'"),
        EvolveOutcome::SubagentAdded { name } => format!("subagent '{name}'"),
        EvolveOutcome::DeepRebuilt { binary } => format!("deep rebuild → {}", binary.display()),
        EvolveOutcome::FellBackToRuntime { outcome, .. } => {
            format!("fallback: {}", outcome_label(outcome))
        }
        EvolveOutcome::Denied => "denied".to_string(),
    }
}

/// `wizard evolve list`: numbered history, most recent first (#1 newest,
/// the number `evolve undo` takes).
fn list_events(path: &Path) -> Result<i32> {
    let events = read_events(path)?;
    if events.is_empty() {
        println!("no evolutions recorded yet ({})", path.display());
        return Ok(0);
    }
    for (i, event) in events.iter().rev().enumerate() {
        let tier = match event.tier {
            EvolveTier::Runtime => "runtime",
            EvolveTier::Deep => "deep",
        };
        println!(
            "#{:<3} {}  {tier:<7}  {:<40}  {}",
            i + 1,
            event.timestamp.format("%Y-%m-%d %H:%M"),
            outcome_label(&event.outcome),
            clip(&event.description, 70, "…").replace('\n', " ")
        );
    }
    Ok(0)
}

/// `wizard evolve undo <n>`: revert evolution #n from `evolve list`.
/// Conservative: refuses with a clear message when the recorded artifacts
/// are already gone rather than guessing.
fn undo_event(path: &Path, n: usize) -> Result<i32> {
    let events = read_events(path)?;
    if n == 0 || n > events.len() {
        bail!(
            "no evolution #{n} — the history has {} entr{} (see `wizard evolve list`)",
            events.len(),
            if events.len() == 1 { "y" } else { "ies" }
        );
    }
    let event = &events[events.len() - n];
    undo_outcome(&event.outcome)?;
    println!("undid evolution #{n}: {}", event.description);
    Ok(0)
}

/// Revert one recorded outcome. Tier 1 = delete the created artifacts;
/// deep = restore the `.prev` binary.
fn undo_outcome(outcome: &EvolveOutcome) -> Result<()> {
    match outcome {
        EvolveOutcome::SkillAdded { name, path } => {
            if !path.is_file() {
                bail!(
                    "skill '{name}' is already gone ({} does not exist)",
                    path.display()
                );
            }
            std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
            // The per-skill directory only held SKILL.md; drop it when empty.
            if let Some(dir) = path.parent() {
                let _ = std::fs::remove_dir(dir);
            }
            println!("removed {} — /reload (or restart) to apply", path.display());
        }
        EvolveOutcome::McpServerRegistered { name } => {
            let path = Config::mcp_config_path()?;
            let mut mcp = McpConfig::load(&path)?;
            let before = mcp.servers.len();
            mcp.servers.retain(|server| &server.name != name);
            if mcp.servers.len() == before {
                bail!(
                    "MCP server '{name}' is not registered in {} (already removed?)",
                    path.display()
                );
            }
            mcp.save(&path)?;
            println!("unregistered MCP server '{name}' from {}", path.display());
        }
        EvolveOutcome::ScriptedToolAdded { name, path } => {
            if !path.is_file() {
                bail!(
                    "scripted tool '{name}' is already gone ({} does not exist)",
                    path.display()
                );
            }
            // The manifest names the script file that sits beside it.
            if let Ok(raw) = std::fs::read_to_string(path)
                && let Ok(manifest) = toml::from_str::<ScriptManifest>(&raw)
            {
                let script = path
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join(&manifest.script);
                if script.is_file() {
                    std::fs::remove_file(&script)
                        .with_context(|| format!("removing {}", script.display()))?;
                    println!("removed {}", script.display());
                }
            }
            std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
            println!("removed {} — /reload (or restart) to apply", path.display());
        }
        EvolveOutcome::SubagentAdded { name } => {
            let path = Config::wizard_dir()?
                .join("subagents")
                .join(format!("{name}.toml"));
            if !path.is_file() {
                bail!(
                    "subagent '{name}' is already gone ({} does not exist)",
                    path.display()
                );
            }
            std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            println!("removed {} — /reload (or restart) to apply", path.display());
        }
        EvolveOutcome::DeepRebuilt { binary } => {
            let file_name = binary
                .file_name()
                .and_then(|n| n.to_str())
                .context("the recorded binary path has no file name")?;
            let prev = binary.with_file_name(format!(
                "{file_name}.{}",
                crate::platform::update::EVOLVE_BACKUP_SUFFIX
            ));
            if !prev.is_file() {
                bail!(
                    "no rollback binary at {} — cannot undo this deep evolve",
                    prev.display()
                );
            }
            // Through `install_executable`, like every other swap: it stages a
            // copy beside the binary, backs the live one up (that backup is
            // the `.undone` copy kept in case the rollback was itself a
            // mistake), and renames the staged file into place. Doing it here
            // by hand meant a rename-aside followed by a rename-back, and an
            // undo interrupted between the two left no `wizard` on PATH at
            // all, only `wizard.undone` and `wizard.prev`.
            let undone = exe_swap::install_executable(&prev, binary, UNDONE_BACKUP_SUFFIX)
                .with_context(|| {
                    format!("restoring {} over {}", prev.display(), binary.display())
                })?;
            // The rollback copy has been consumed: it is the live binary now,
            // and the build it displaced is the `.undone` one. Leaving `.prev`
            // behind would offer a second undo that only restores what is
            // already installed.
            let _ = std::fs::remove_file(&prev);
            println!(
                "restored the previous binary at {} — restart wizard to run it{}",
                binary.display(),
                if undone.is_file() {
                    format!(" (the undone build is kept at {})", undone.display())
                } else {
                    String::new()
                }
            );
        }
        EvolveOutcome::FellBackToRuntime { outcome, .. } => undo_outcome(outcome)?,
        EvolveOutcome::Denied => bail!("that evolution was denied; nothing was ever applied"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn sample_event(description: &str, outcome: EvolveOutcome) -> EvolutionEvent {
        EvolutionEvent {
            timestamp: Utc::now(),
            tier: EvolveTier::Runtime,
            description: description.to_string(),
            outcome,
            diff: None,
            build_ok: None,
        }
    }

    #[test]
    fn outcome_labels_are_compact() {
        assert_eq!(
            outcome_label(&EvolveOutcome::SkillAdded {
                name: "commits".to_string(),
                path: PathBuf::from("/x"),
            }),
            "skill 'commits'"
        );
        assert_eq!(
            outcome_label(&EvolveOutcome::FellBackToRuntime {
                reason: "offline".to_string(),
                outcome: Box::new(EvolveOutcome::SubagentAdded {
                    name: "reviewer".to_string(),
                }),
            }),
            "fallback: subagent 'reviewer'"
        );
    }

    #[test]
    fn read_events_skips_malformed_lines_and_missing_files() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("evolution.jsonl");
        assert!(read_events(&log).unwrap().is_empty(), "missing = empty");

        let good = serde_json::to_string(&sample_event("ok", EvolveOutcome::Denied)).unwrap();
        std::fs::write(&log, format!("{good}\nnot json\n{good}\n")).unwrap();
        let events = read_events(&log).unwrap();
        assert_eq!(events.len(), 2);
    }

    #[test]
    fn undo_skill_removes_the_file_and_refuses_when_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("skills").join("commits");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("SKILL.md");
        std::fs::write(&path, "body").unwrap();

        let outcome = EvolveOutcome::SkillAdded {
            name: "commits".to_string(),
            path: path.clone(),
        };
        undo_outcome(&outcome).expect("undo removes the skill");
        assert!(!path.exists());
        assert!(!dir.exists(), "empty skill dir removed too");

        let err = undo_outcome(&outcome).unwrap_err();
        assert!(err.to_string().contains("already gone"), "{err}");
    }

    #[test]
    fn undo_scripted_tool_removes_script_and_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("hello.sh");
        std::fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
        let manifest = ScriptManifest {
            name: "hello".to_string(),
            description: "d".to_string(),
            script: "hello.sh".to_string(),
            interpreter: None,
            runtime: None,
            parameters: serde_json::json!({"type": "object", "properties": {}}),
            timeout_secs: None,
        };
        let manifest_path = tmp.path().join("hello.toml");
        std::fs::write(&manifest_path, toml::to_string_pretty(&manifest).unwrap()).unwrap();

        undo_outcome(&EvolveOutcome::ScriptedToolAdded {
            name: "hello".to_string(),
            path: manifest_path.clone(),
        })
        .expect("undo removes the tool");
        assert!(!manifest_path.exists());
        assert!(
            !script.exists(),
            "script referenced by the manifest removed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn undo_deep_restores_the_prev_binary() {
        let tmp = tempfile::tempdir().unwrap();
        let binary = tmp.path().join("wizard");
        let prev = tmp.path().join("wizard.prev");
        std::fs::write(&binary, "new build").unwrap();
        std::fs::write(&prev, "old build").unwrap();

        undo_outcome(&EvolveOutcome::DeepRebuilt {
            binary: binary.clone(),
        })
        .expect("undo restores .prev");
        assert_eq!(std::fs::read_to_string(&binary).unwrap(), "old build");
        assert!(!prev.exists());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("wizard.undone")).unwrap(),
            "new build",
            "the undone build is kept aside"
        );
        // The restore went through `install_executable` rather than a pair of
        // renames: `wizard.prev` was written non-executable above, and only
        // the shared swap chmods what it stages. An undo interrupted halfway
        // must never be able to leave the user with no binary at that path at
        // all.
        assert!(
            crate::platform::host::is_executable(&binary),
            "the restored binary is executable"
        );

        // A second undo has no .prev left: refuse.
        let err = undo_outcome(&EvolveOutcome::DeepRebuilt { binary }).unwrap_err();
        assert!(err.to_string().contains("no rollback binary"), "{err}");
    }

    #[test]
    fn evolution_event_round_trips_through_jsonl() {
        let event = EvolutionEvent {
            timestamp: Utc::now(),
            tier: EvolveTier::Deep,
            description: "add a status panel".to_string(),
            outcome: EvolveOutcome::DeepRebuilt {
                binary: PathBuf::from("/tmp/wizard-new"),
            },
            diff: Some("--- a/x\n+++ b/x\n".to_string()),
            build_ok: Some(true),
        };
        let line = serde_json::to_string(&event).unwrap();
        let parsed: EvolutionEvent = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed.tier, EvolveTier::Deep);
        assert_eq!(parsed.description, "add a status panel");
        assert_eq!(parsed.diff.as_deref(), Some("--- a/x\n+++ b/x\n"));
        assert_eq!(parsed.build_ok, Some(true));
        match parsed.outcome {
            EvolveOutcome::DeepRebuilt { binary } => {
                assert_eq!(binary, PathBuf::from("/tmp/wizard-new"));
            }
            other => panic!("wrong outcome variant: {other:?}"),
        }
    }

    #[test]
    fn runtime_event_omits_deep_only_fields() {
        let line = serde_json::to_string(&sample_event(
            "learn conventional commits",
            EvolveOutcome::SkillAdded {
                name: "commits".to_string(),
                path: PathBuf::from("/tmp/skills/commits/SKILL.md"),
            },
        ))
        .unwrap();
        assert!(!line.contains("\"diff\""), "absent diff is not serialized");
        assert!(
            !line.contains("\"build_ok\""),
            "absent build_ok is not serialized"
        );
        assert!(
            line.contains("\"kind\":\"skill_added\""),
            "outcome is kind-tagged"
        );
    }

    #[test]
    fn append_event_creates_parents_and_appends_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("nested").join("evolution.jsonl");

        append(
            &log,
            &sample_event(
                "first",
                EvolveOutcome::SubagentAdded {
                    name: "reviewer".to_string(),
                },
            ),
        )
        .unwrap();
        append(&log, &sample_event("second", EvolveOutcome::Denied)).unwrap();

        let raw = std::fs::read_to_string(&log).unwrap();
        let events: Vec<EvolutionEvent> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].description, "first");
        assert_eq!(events[1].description, "second");
        assert!(matches!(events[1].outcome, EvolveOutcome::Denied));
    }

    #[test]
    fn concurrent_appends_never_interleave_into_one_line() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("evolution.jsonl");
        // Two evolutions logging at the same moment is ordinary: a subagent
        // evolves while the session that spawned it does, or the scheduler
        // fires mid-turn. `writeln!` wrote the record and its newline
        // separately, so under `O_APPEND` two of them landed as `{a}{b}\n\n`
        // and both were lost to `evolve list` and `evolve undo`.
        let writers = 8;
        let per_writer = 25;
        std::thread::scope(|scope| {
            for writer in 0..writers {
                let log = log.clone();
                scope.spawn(move || {
                    for round in 0..per_writer {
                        append(
                            &log,
                            &sample_event(
                                &format!("writer {writer} round {round}"),
                                EvolveOutcome::Denied,
                            ),
                        )
                        .expect("append");
                    }
                });
            }
        });

        let raw = std::fs::read_to_string(&log).expect("readable");
        for line in raw.lines() {
            serde_json::from_str::<EvolutionEvent>(line)
                .unwrap_or_else(|err| panic!("torn line {line:?}: {err}"));
        }
        assert_eq!(
            raw.lines().count(),
            writers * per_writer,
            "one line per event, no matter who was writing"
        );
    }
}
