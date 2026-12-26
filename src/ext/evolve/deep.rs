//! Tier 2: propose a diff over Wizard's own source checkout, take it through
//! the [`gate`], and install the binary that comes out the other side.

use crate::platform::paths::Resolve as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use super::gate;
use super::history::{self, DeepFailureEvent};
use super::reply::{extract_diff, extract_json_object};
use super::{EvolveOutcome, EvolveRequest, EvolveTier, Evolver};
use crate::config::Config;
use crate::llm::ChatMessage;
use crate::platform::exe_swap;
use crate::platform::shell;
use crate::platform::toolchain::{command_exists, find_cargo, find_rustup};

/// Where deep evolve clones Wizard's source from on first use. Overridable
/// with the `WIZARD_SOURCE_REPO` environment variable (forks, mirrors,
/// air-gapped file:// remotes).
const DEFAULT_REPO_URL: &str = "https://github.com/teddytennant/wizard";

/// Cap on the repository file listing included in the deep-evolve prompt.
const MAX_LISTED_FILES: usize = 400;

/// Max files whose full contents are fed to the diff-authoring turn.
const MAX_CONTEXT_FILES: usize = 8;

/// Total byte budget for file contents in the diff-authoring prompt.
const MAX_CONTEXT_BYTES: usize = 96_000;

/// Which deep-evolve gate rejected a patch and what it saw. Bundled so
/// [`Evolver::reject`] takes one argument rather than a queue of loose strings
/// and booleans that are easy to pass in the wrong order.
struct GateFailure<'a> {
    /// `build`, `tests`, or `smoke test`.
    stage: &'a str,
    /// The rejected diff, kept for the log.
    diff: &'a str,
    /// What the gate reported.
    err: &'a anyhow::Error,
    /// Whether the build rung was already cleared.
    build_ok: bool,
    /// Whether the test rung was cleared (`None` when it never ran).
    tests_ok: Option<bool>,
}

/// System prompt for the deep-evolve (Tier 2) diff-authoring turn.
const DEEP_SYSTEM_PROMPT: &str = r#"You are Wizard's deep-evolve engineer. Wizard is a single-binary Rust 2024 agent (Ratatui TUI + multi-provider agent loop) and you are modifying its own source checkout. Produce ONE unified diff that implements the requested change.

Rules:
- Output ONLY the diff, inside a single ```diff fenced code block. No other text.
- Use standard unified diff format with `--- a/<path>` and `+++ b/<path>` headers (use /dev/null for created or deleted files) and correct `@@` hunk headers.
- Paths are relative to the repository root.
- Include at least 3 unchanged context lines around each hunk so `git apply` can locate it.
- Hunks must match the CURRENT file contents shown to you exactly, line for line. Only modify files whose contents you were shown; other paths may only appear as newly created files.
- Keep the change minimal, correct, and consistent with the existing code style. Proper error handling; no todo!() or unwrap() on fallible paths."#;

/// System prompt for the deep-evolve file-selection turn that precedes the
/// diff: pick which files' contents the diff author needs to see.
const FILE_SELECT_SYSTEM_PROMPT: &str = r#"You are Wizard's deep-evolve navigator. Wizard is a single-binary Rust 2024 agent and you are preparing to modify its own source checkout. Given a requested change and the repository's file listing, pick the files whose CURRENT CONTENTS are needed to author the change as a unified diff (the files to modify, plus closely related ones needed for context).

Respond with ONLY one JSON object — no prose, no code fences:
{"files":["src/foo.rs","src/bar.rs"]}

Rules: at most 8 files, most relevant first, and only paths that appear in the listing."#;

impl Evolver {
    /// The full Tier-2 pipeline: source + toolchain, diff proposal, build,
    /// test suite, smoke test, install. Falls back to Tier 1 when
    /// source/toolchain cannot be provisioned. Logs its own events (it needs
    /// the diff and the gate results).
    pub(super) async fn run_deep(&mut self, request: &EvolveRequest) -> Result<EvolveOutcome> {
        let prepared = self
            .ensure_source()
            .and_then(|dir| self.ensure_toolchain().map(|()| dir));
        let source_dir = match prepared {
            Ok(dir) => dir,
            Err(err) => {
                let reason = format!("{err:#}");
                self.status(&format!(
                    "Deep evolve unavailable ({reason}); falling back to a runtime (Tier 1) evolution."
                ));
                let inner = self.run_runtime(request).await?;
                let outcome = EvolveOutcome::FellBackToRuntime {
                    reason,
                    outcome: Box::new(inner),
                };
                // Log the tier that actually ran, not the one requested.
                self.log_event(request, EvolveTier::Runtime, &outcome, None, None)?;
                return Ok(outcome);
            }
        };

        self.status("Proposing a change to Wizard's own source…");
        let diff = self.propose_diff(&request.description, &source_dir).await?;
        if self.verbose {
            println!("\n{diff}");
        }

        self.apply_diff(&source_dir, &diff)?;

        // The gate a model-authored patch must clear before it is allowed to
        // replace the user's binary: it compiles, the suite still passes, and
        // the resulting binary runs. Each rung reverts the patch on failure, so
        // a rejected attempt leaves the checkout and the installed binary
        // exactly as they were.
        self.status("Building (cargo build --release --locked)… this can take a while.");
        let built = match gate::build(&source_dir, self.verbose).await {
            Ok(binary) => binary,
            Err(err) => {
                return Err(self.reject(
                    request,
                    &source_dir,
                    GateFailure {
                        stage: "build",
                        diff: &diff,
                        err: &err,
                        build_ok: false,
                        tests_ok: None,
                    },
                ));
            }
        };
        self.status(
            "Running the test suite (cargo test --release --locked)… this can take a while.",
        );
        if let Err(err) = gate::run_tests(&source_dir).await {
            return Err(self.reject(
                request,
                &source_dir,
                GateFailure {
                    stage: "tests",
                    diff: &diff,
                    err: &err,
                    build_ok: true,
                    tests_ok: Some(false),
                },
            ));
        }
        if let Err(err) = gate::smoke_test(&built).await {
            return Err(self.reject(
                request,
                &source_dir,
                GateFailure {
                    stage: "smoke test",
                    diff: &diff,
                    err: &err,
                    build_ok: true,
                    tests_ok: Some(true),
                },
            ));
        }
        self.commit_source(&source_dir, &request.description);

        // Past the gate, the install itself is the last thing that can lie:
        // a swallowed failure here logs a successful rebuild while the next
        // launch (and the continuous loop's re-exec) still runs the old
        // binary. Propagate it and record the failure instead.
        let binary = match self.install_binary(&built) {
            Ok(binary) => binary,
            Err(err) => {
                self.log_failure(&DeepFailureEvent::new(
                    &request.description,
                    "install",
                    true,
                    Some(true),
                    &format!("{err:#}"),
                    Some(&diff),
                ));
                return Err(err.context(format!(
                    "deep evolve built and tested a new binary but could not install it; \
                     it is at {} and nothing was replaced",
                    built.display()
                )));
            }
        };
        let outcome = EvolveOutcome::DeepRebuilt {
            binary: binary.clone(),
        };
        self.log_event(request, EvolveTier::Deep, &outcome, Some(diff), Some(true))?;
        self.status(&format!("Rebuilt Wizard: {}", binary.display()));
        Ok(outcome)
    }

    /// Reject a deep evolve at `stage`: revert the working tree, record the
    /// failure (with the output that caused it) in the evolution log, and
    /// return the error the caller propagates.
    ///
    /// Every gate funnels through here so a rejected patch can never leave the
    /// checkout dirty, the binary replaced, or the log claiming success. The
    /// failing output rides along in both the log line and the error, because
    /// the error is what the model sees when it tries again.
    fn reject(
        &self,
        request: &EvolveRequest,
        source_dir: &Path,
        failure: GateFailure<'_>,
    ) -> anyhow::Error {
        self.revert_diff(source_dir);
        let stage = failure.stage;
        let detail = format!("{:#}", failure.err);
        self.log_failure(&DeepFailureEvent::new(
            &request.description,
            stage,
            failure.build_ok,
            failure.tests_ok,
            &detail,
            Some(failure.diff),
        ));
        anyhow!("{detail}").context(format!(
            "deep evolve failed the {stage} gate; the patch was reverted and the current \
             binary kept"
        ))
    }

    /// Append a [`DeepFailureEvent`] to `~/.wizard/evolution.jsonl`. Failing to
    /// log is never allowed to mask the failure being logged, so it only warns.
    fn log_failure(&self, event: &DeepFailureEvent) {
        let logged = Config::evolution_log_path()
            .and_then(|path| history::append(&path, event))
            .is_ok();
        if !logged {
            tracing::warn!(
                stage = %event.stage,
                "could not record the deep-evolve failure in the evolution log"
            );
        }
    }

    /// Diff proposal in two steps: a file-selection turn picks the files
    /// whose contents matter (falling back to a keyword heuristic when that
    /// turn fails), then the diff-authoring turn sees those files' actual
    /// contents, without them the model hallucinates context lines and
    /// `git apply --check` rejects nearly every diff.
    async fn propose_diff(&self, description: &str, source_dir: &Path) -> Result<String> {
        let listing = source_file_listing(source_dir);
        let files = match self.select_context_files(description, &listing).await {
            Ok(files) => files,
            Err(err) => {
                self.status(&format!(
                    "File-selection turn failed ({err:#}); falling back to keyword matching."
                ));
                heuristic_context_files(description, &listing)
            }
        };
        let context = read_context_files(source_dir, &files, MAX_CONTEXT_BYTES);
        if !context.is_empty() {
            self.status(&format!(
                "Showing the diff author {} file(s): {}",
                files.len().min(MAX_CONTEXT_FILES),
                files
                    .iter()
                    .take(MAX_CONTEXT_FILES)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let user = format!(
            "Requested change to Wizard:\n{description}\n\n\
             Files in the repository (relative to its root):\n{listing}\n\n\
             {context}\
             Reply with one unified diff implementing the change."
        );
        let messages = vec![
            ChatMessage::system(DEEP_SYSTEM_PROMPT),
            ChatMessage::user(user),
        ];
        self.propose(
            messages,
            |reply| extract_diff(reply).context("no unified diff found in the reply"),
            "Reply with ONLY a unified diff inside a single ```diff fenced block.",
        )
        .await
    }

    /// One dedicated model turn (with one retry) picking the files whose
    /// contents the diff author needs.
    async fn select_context_files(&self, description: &str, listing: &str) -> Result<Vec<String>> {
        let user = format!(
            "Requested change to Wizard:\n{description}\n\n\
             Files in the repository (relative to its root):\n{listing}\n\n\
             Reply with the JSON object naming the files whose contents are needed."
        );
        let messages = vec![
            ChatMessage::system(FILE_SELECT_SYSTEM_PROMPT),
            ChatMessage::user(user),
        ];
        self.propose(
            messages,
            parse_file_selection,
            "Reply with ONLY {\"files\":[\"path\", ...]} using paths from the listing.",
        )
        .await
    }

    /// Ensure `~/.wizard/src` holds a source checkout, cloning the repo on
    /// first use. Errors when offline with no existing checkout.
    fn ensure_source(&self) -> Result<PathBuf> {
        let dir = Config::source_dir()?;
        if dir.join("Cargo.toml").is_file() {
            return Ok(dir);
        }
        let non_empty = dir.exists()
            && std::fs::read_dir(&dir)
                .map(|mut entries| entries.next().is_some())
                .unwrap_or(false);
        if non_empty {
            bail!(
                "{} exists but does not look like a Wizard checkout; remove it and retry",
                dir.display()
            );
        }
        if !command_exists("git") {
            bail!("`git` is required to clone Wizard's source");
        }
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }

        let url = repo_url();
        self.status(&format!("Cloning {url} into {}…", dir.display()));
        let output = Command::new("git")
            .args(["clone", "--depth", "1"])
            .arg(&url)
            .arg(&dir)
            .output()
            .context("running git clone")?;
        if !output.status.success() {
            bail!(
                "git clone of {url} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        if !dir.join("Cargo.toml").is_file() {
            bail!("cloned {url} but no Cargo.toml found in {}", dir.display());
        }
        Ok(dir)
    }

    /// The rustup installer, with the session's settings `env`. A pipeline, so
    /// it needs a shell rather than an argv vector.
    fn installer_command(&self) -> Command {
        let mut command = shell::command(
            "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
             | sh -s -- -y --profile minimal --default-toolchain stable --no-modify-path",
        );
        command.envs(self.env.iter().map(|(k, v)| (k, v)));
        command
    }

    /// Ensure a Rust toolchain is available, installing just-in-time via
    /// `rustup --profile minimal` when `cargo` is absent. Errors when it
    /// cannot be provisioned (the caller then falls back to Tier 1).
    fn ensure_toolchain(&self) -> Result<()> {
        if find_cargo().is_some() {
            return Ok(());
        }
        // rustup may be on PATH (or only as a proxy under ~/.cargo/bin) with
        // no default toolchain, try to finish that install before downloading
        // a fresh rustup. Skip on Termux: rustup's host triples target glibc
        // desktop Linux, not Android/Bionic (`pkg install rust` is the path).
        //
        // The detector is `crate::platform::host`'s, deliberately: this module
        // carried a byte-for-byte copy of it, so hardening Termux detection in
        // the one place the module docs point at (a new `TERMUX__PREFIX`, say)
        // fixed update, doctor and local_setup while leaving deep evolve to
        // pipe `sh.rustup.rs` into a shell on an Android device.
        if !crate::platform::is_termux() {
            if let Some(ru) = find_rustup() {
                self.status(
                    "Found rustup without a working cargo; running `rustup default stable`…",
                );
                let status = Command::new(&ru)
                    .args(["default", "stable"])
                    .status()
                    .context("running rustup default stable")?;
                if status.success() && find_cargo().is_some() {
                    return Ok(());
                }
            }
        } else {
            bail!(
                "no working Rust toolchain on Termux. Install with \
                 `pkg install rust git clang make pkg-config openssl`, and if a \
                 broken rustup install is shadowing it, remove `~/.cargo` and \
                 `~/.rustup` then retry"
            );
        }
        self.status("No Rust toolchain found; installing one via rustup (--profile minimal)…");
        let status = if let Some(ru) = find_rustup() {
            Command::new(ru)
                .args(["toolchain", "install", "stable", "--profile", "minimal"])
                .status()
                .context("running rustup toolchain install")?
        } else if command_exists("curl") {
            self.installer_command()
                .status()
                .context("running the rustup installer")?
        } else {
            bail!("no Rust toolchain, and neither `rustup` nor `curl` is available to install one");
        };
        if !status.success() {
            bail!("rustup install exited with {status}");
        }
        if find_cargo().is_none() {
            bail!("rustup ran but `cargo` is still not available");
        }
        Ok(())
    }

    /// Pipe `diff` to `git apply` in `source_dir` (a `--check` pass first,
    /// then for real).
    fn apply_diff(&self, source_dir: &Path, diff: &str) -> Result<()> {
        for check in [true, false] {
            let mut cmd = Command::new("git");
            cmd.arg("-C")
                .arg(source_dir)
                .args(["apply", "--whitespace=nowarn"]);
            if check {
                cmd.arg("--check");
            }
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd.spawn().context("spawning git apply")?;
            child
                .stdin
                .take()
                .context("opening git apply stdin")?
                .write_all(diff.as_bytes())
                .context("writing diff to git apply")?;
            let output = child.wait_with_output().context("waiting for git apply")?;
            if !output.status.success() {
                bail!(
                    "git apply{} failed:\n{}",
                    if check { " --check" } else { "" },
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
        }
        Ok(())
    }

    /// Best-effort revert of an applied-but-unbuildable diff so the next
    /// deep evolve starts from a clean tree.
    fn revert_diff(&self, source_dir: &Path) {
        let checkout = Command::new("git")
            .arg("-C")
            .arg(source_dir)
            .args(["checkout", "--", "."])
            .status();
        let clean = Command::new("git")
            .arg("-C")
            .arg(source_dir)
            .args(["clean", "-fdq"])
            .status();
        let ok = checkout.map(|s| s.success()).unwrap_or(false)
            && clean.map(|s| s.success()).unwrap_or(false);
        if ok {
            self.status("Reverted the applied diff in the source checkout.");
        } else {
            tracing::warn!(
                source_dir = %source_dir.display(),
                "failed to revert the applied diff; the checkout may be dirty"
            );
        }
    }

    /// Best-effort commit of a successful deep evolve so the checkout stays
    /// clean for the next one and the change is recoverable from history.
    fn commit_source(&self, source_dir: &Path, description: &str) {
        let added = Command::new("git")
            .arg("-C")
            .arg(source_dir)
            .args(["add", "-A"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !added {
            tracing::warn!("git add failed in the source checkout; skipping commit");
            return;
        }
        let subject = description.lines().next().unwrap_or(description);
        let message = format!("evolve(deep): {subject}");
        let committed = Command::new("git")
            .arg("-C")
            .arg(source_dir)
            .args([
                "-c",
                "user.name=Wizard",
                "-c",
                "user.email=wizard@localhost",
                "commit",
                "-m",
            ])
            .arg(&message)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !committed {
            tracing::warn!("git commit failed in the source checkout");
        }
    }

    /// Install `built` over the currently running executable, keeping the
    /// prior binary beside it as `<name>.prev` for rollback, and return the
    /// path the caller should exec.
    ///
    /// Fallible on purpose. A failed swap must not degrade to "run the built
    /// binary from the source tree", which reads as success to every caller
    /// while `wizard` on `PATH` (and the continuous loop's re-exec of
    /// `current_exe`) keeps running the old binary. The only paths that return
    /// the build output are the ones where nothing needed installing.
    fn install_binary(&self, built: &Path) -> Result<PathBuf> {
        self.install_to(built, resolved_exe())
    }

    /// [`Evolver::install_binary`] with the install target already resolved,
    /// so a test can say "the running executable could not be located" without
    /// arranging for `/proc/self/exe` to read back as deleted.
    fn install_to(&self, built: &Path, exe: Result<PathBuf>) -> Result<PathBuf> {
        let exe = exe.with_context(|| {
            format!(
                "could not locate the running executable to install over; \
                 the rebuilt binary is at {}. Install it by hand with: \
                 sudo install -m755 {} $(command -v wizard)",
                built.display(),
                built.display()
            )
        })?;
        // Already running from the build output (e.g. after a prior in-place
        // deep evolve): nothing to install.
        if is_same_binary(&exe, built) {
            return Ok(built.to_path_buf());
        }
        self.install_over(built, &exe)
    }

    /// Install `built` over `exe` and report where to find the way back.
    ///
    /// Split from [`Evolver::install_binary`] so the install itself can be
    /// tested against a scratch destination instead of the running test
    /// binary.
    fn install_over(&self, built: &Path, exe: &Path) -> Result<PathBuf> {
        let backup =
            exe_swap::install_executable(built, exe, crate::platform::update::EVOLVE_BACKUP_SUFFIX)
                .with_context(|| {
                    format!(
                        "installing the rebuilt binary over {}; install it by hand with: \
                 sudo install -m755 {} {}",
                        exe.display(),
                        built.display(),
                        exe.display()
                    )
                })?;
        self.status(&format!(
            "Installed the new binary over {}. To roll back: mv {} {}",
            exe.display(),
            backup.display(),
            exe.display()
        ));
        Ok(exe.to_path_buf())
    }
}

/// Parse the file-selection reply: `{"files":[...]}` (tolerating prose and
/// fences around the JSON, like every other proposal parse).
fn parse_file_selection(reply: &str) -> Result<Vec<String>> {
    let value = extract_json_object(reply)?;
    let files = value
        .get("files")
        .and_then(Value::as_array)
        .context("the reply has no \"files\" array")?;
    let out: Vec<String> = files
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .filter(|path| !path.trim().is_empty())
        .collect();
    if out.is_empty() {
        bail!("the \"files\" array named no usable paths");
    }
    Ok(out)
}

/// Fallback file selection when the model turn fails: rank listed source
/// files by how many words of the description appear in their path.
fn heuristic_context_files(description: &str, listing: &str) -> Vec<String> {
    let words: Vec<String> = description
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| word.len() >= 4)
        .map(str::to_string)
        .collect();
    let mut scored: Vec<(usize, &str)> = listing
        .lines()
        .filter(|path| path.ends_with(".rs") || *path == "Cargo.toml")
        .map(|path| {
            let lower = path.to_lowercase();
            let score = words
                .iter()
                .filter(|word| lower.contains(word.as_str()))
                .count();
            (score, path)
        })
        .filter(|(score, _)| *score > 0)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    scored
        .into_iter()
        .take(MAX_CONTEXT_FILES)
        .map(|(_, path)| path.to_string())
        .collect()
}

/// Read the selected files (skipping absolute or traversal paths and
/// anything unreadable) under a total byte budget, rendered as a prompt
/// section. Files are included whole or not at all: a truncated file would
/// make the model author hunks against lines it never saw.
fn read_context_files(source_dir: &Path, files: &[String], budget: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    let mut included = 0usize;
    for rel in files {
        if included == MAX_CONTEXT_FILES {
            break;
        }
        let rel_path = Path::new(rel);
        if rel_path.is_absolute()
            || rel_path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(source_dir.join(rel_path)) else {
            continue;
        };
        if used + content.len() > budget {
            continue;
        }
        used += content.len();
        included += 1;
        out.push_str(&format!("--- current contents of {rel} ---\n{content}\n"));
    }
    if out.is_empty() {
        String::new()
    } else {
        format!("Current contents of the most relevant files:\n\n{out}")
    }
}

fn repo_url() -> String {
    std::env::var("WIZARD_SOURCE_REPO").unwrap_or_else(|_| DEFAULT_REPO_URL.to_string())
}

/// The running executable, resolved through symlinks.
///
/// Canonicalizing is the whole point, and `crate::platform::update` does the same for
/// the same reason. A managed install is usually a symlink
/// (`/usr/local/bin/wizard` into a Homebrew cellar, a Nix store path); without
/// resolving it the swap renames a fresh regular file over the *link*, so the
/// package manager's real binary keeps running at the old version and its view
/// of the world is now wrong. It also makes the path absolute: on a
/// `./wizard`, `dest.parent()` would be `""` and the staged copy would land
/// wherever the agent's cwd happened to be.
///
/// An error rather than a `None` that the caller shrugs off, matching
/// `crate::platform::update`. The failure is not hypothetical: once anything has renamed
/// over the running binary (which is exactly what an install does), Linux
/// reports `/proc/self/exe` as `<path> (deleted)` for the still-running
/// process and `canonicalize` fails with ENOENT. Treating that as "nothing
/// needed installing" would report a rebuild as landed while the binary on
/// `PATH` is still the old one, and leave `evolve undo` pointing at a
/// `wizard.prev` nobody wrote.
fn resolved_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("locating the current executable")?;
    exe.resolved()
        .with_context(|| format!("canonicalizing {}", exe.display()))
}

/// Whether two paths name the same binary on disk.
///
/// Both sides are resolved, and a path that cannot be resolved is never "the
/// same" as anything: two missing paths comparing equal as text must not be
/// read as "already installed", which would skip the install and report
/// success.
fn is_same_binary(left: &Path, right: &Path) -> bool {
    match (
        crate::platform::paths::canonicalize(left),
        crate::platform::paths::canonicalize(right),
    ) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Relative paths of the source files (skipping `.git` and `target`),
/// sorted and capped, for the deep-evolve prompt.
fn source_file_listing(root: &Path) -> String {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let name = entry.file_name();
                if name == ".git" || name == "target" {
                    continue;
                }
                stack.push(path);
            } else if let Ok(rel) = path.strip_prefix(root) {
                files.push(rel.display().to_string());
            }
        }
    }
    files.sort();
    files.truncate(MAX_LISTED_FILES);
    files.join("\n")
}

#[cfg(test)]
mod tests {
    /// The toolchain installer runs with the session's settings `env`
    /// (a proxy, say), like every other command the session runs.
    #[test]
    fn the_toolchain_installer_gets_the_sessions_env() {
        let evolver =
            Evolver::new(Config::default()).with_env(&[("HTTPS_PROXY".into(), "p".into())]);
        let command = evolver.installer_command();
        let env: Vec<_> = command.get_envs().collect();
        assert!(
            env.iter()
                .any(|(k, v)| *k == "HTTPS_PROXY" && *v == Some(std::ffi::OsStr::new("p"))),
            "{env:?}"
        );
    }

    use super::*;
    #[cfg(unix)]
    use crate::ext::evolve::gate::{CargoRun, test_verdict};
    #[cfg(unix)]
    use crate::ext::evolve::history::read_events;

    #[test]
    fn parses_file_selection_with_prose_and_fences() {
        let files = parse_file_selection(
            "Sure:\n```json\n{\"files\":[\"src/cli.rs\",\"src/lib.rs\"]}\n```",
        )
        .unwrap();
        assert_eq!(files, vec!["src/cli.rs", "src/lib.rs"]);

        assert!(parse_file_selection("{\"files\":[]}").is_err());
        assert!(parse_file_selection("{\"paths\":[\"x\"]}").is_err());
        assert!(parse_file_selection("no json").is_err());
    }

    #[test]
    fn heuristic_selection_ranks_paths_by_description_words() {
        let listing = "Cargo.toml\nREADME.md\nsrc/cli.rs\nsrc/schedule.rs\nsrc/usage.rs";
        let files = heuristic_context_files("add a schedule pause command", listing);
        assert_eq!(files, vec!["src/schedule.rs"]);

        // Nothing matches: empty selection, not a panic.
        assert!(heuristic_context_files("zzz", listing).is_empty());

        // Non-source files are never selected.
        let files = heuristic_context_files("update the readme", listing);
        assert!(files.is_empty(), "{files:?}");
    }

    #[test]
    fn context_files_are_read_whole_under_a_budget() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::write(tmp.path().join("src/small.rs"), "fn small() {}\n").unwrap();
        std::fs::write(tmp.path().join("src/big.rs"), "x".repeat(10_000)).unwrap();

        let files = vec![
            "src/big.rs".to_string(),
            "src/small.rs".to_string(),
            "src/absent.rs".to_string(),
            "/etc/passwd".to_string(),
            "../outside.rs".to_string(),
        ];
        let out = read_context_files(tmp.path(), &files, 1_000);
        assert!(out.contains("src/small.rs"), "small file fits: {out}");
        assert!(out.contains("fn small()"));
        assert!(
            !out.contains("src/big.rs"),
            "over-budget file skipped whole"
        );
        assert!(!out.contains("absent"), "missing file skipped");
        assert!(!out.contains("passwd"), "absolute path rejected");
        assert!(!out.contains("outside"), "traversal rejected");

        assert_eq!(read_context_files(tmp.path(), &[], 1_000), "");
    }

    /// A git checkout with one committed file, for the revert tests.
    #[cfg(unix)]
    fn git_checkout(dir: &Path) -> bool {
        if !command_exists("git") {
            return false;
        }
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        std::fs::write(dir.join("src.rs"), "fn main() {}\n").unwrap();
        git(&["init", "-q"])
            && git(&["config", "user.email", "wizard@localhost"])
            && git(&["config", "user.name", "Wizard"])
            && git(&["add", "-A"])
            && git(&["commit", "-qm", "base"])
    }

    #[cfg(unix)]
    #[test]
    fn deep_evolve_reverts_and_records_the_patch_that_failed_its_tests() {
        let tmp = tempfile::tempdir().unwrap();
        if !git_checkout(tmp.path()) {
            eprintln!("skipping: git is unavailable");
            return;
        }
        // The patch applied cleanly and compiled; only the suite rejected it.
        std::fs::write(tmp.path().join("src.rs"), "fn main() { panic!() }\n").unwrap();
        std::fs::write(tmp.path().join("new_file.rs"), "// added by the patch\n").unwrap();

        let evolver = Evolver::new(Config::default());
        let request = EvolveRequest {
            description: format!("deep gate regression {}", uuid::Uuid::new_v4()),
            tier: EvolveTier::Deep,
        };
        let failure = test_verdict(CargoRun::Finished {
            success: false,
            output: "test evolve::gate ... FAILED".to_string(),
        })
        .unwrap_err();
        let err = evolver.reject(
            &request,
            tmp.path(),
            GateFailure {
                stage: "tests",
                diff: "--- a/src.rs\n+++ b/src.rs\n",
                err: &failure,
                build_ok: true,
                tests_ok: Some(false),
            },
        );

        // 1. The working tree is back to the committed state: the user's
        //    checkout is not left holding a patch that fails its tests.
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("src.rs")).unwrap(),
            "fn main() {}\n"
        );
        assert!(
            !tmp.path().join("new_file.rs").exists(),
            "files the patch added are cleaned up too"
        );

        // 2. The error says the patch was rejected and carries the output.
        let text = format!("{err:#}");
        assert!(text.contains("failed the tests gate"), "{text}");
        assert!(text.contains("test evolve::gate ... FAILED"), "{text}");

        // 3. The evolution log records the failure (with the test output) and
        //    never an outcome claiming a rebuild happened.
        let log = Config::evolution_log_path().unwrap();
        let raw = std::fs::read_to_string(&log).unwrap();
        let recorded: DeepFailureEvent = raw
            .lines()
            .filter_map(|line| serde_json::from_str::<DeepFailureEvent>(line).ok())
            .find(|event| event.description == request.description)
            .expect("the failure is in the evolution log");
        assert_eq!(recorded.event, "deep_failed");
        assert_eq!(recorded.stage, "tests");
        assert!(recorded.build_ok);
        assert_eq!(recorded.tests_ok, Some(false));
        assert!(recorded.detail.contains("test evolve::gate ... FAILED"));
        assert!(recorded.diff.is_some(), "the rejected diff is kept");

        // 4. And `evolve list` / `evolve undo` do not see it as an evolution:
        //    nothing landed, so there is nothing to undo.
        let events = read_events(&log).unwrap();
        assert!(
            !events.iter().any(|e| e.description == request.description),
            "a rejected patch is not a listed evolution"
        );
    }

    #[cfg(unix)]
    #[test]
    fn every_gate_stage_reverts_the_patch_and_records_what_it_saw() {
        // The tests rung is covered above; these are the other two, with the
        // build/test state `run_deep` hands `reject` for each. Dropping
        // the revert or the log line from the build path would
        // leave the user's checkout holding a patch that does not compile, and
        // leave nothing in `evolution.jsonl` for the next attempt to read.
        let cases = [
            (
                "build",
                false,
                None,
                "error[E0599]: no method named `evolve` found",
            ),
            (
                "smoke test",
                true,
                Some(true),
                "target/release/wizard --version exited with signal 11",
            ),
        ];
        for (stage, build_ok, tests_ok, detail) in cases {
            let tmp = tempfile::tempdir().unwrap();
            if !git_checkout(tmp.path()) {
                eprintln!("skipping: git is unavailable");
                return;
            }
            std::fs::write(tmp.path().join("src.rs"), "fn main() { not rust }\n").unwrap();
            std::fs::write(tmp.path().join("new_file.rs"), "// added by the patch\n").unwrap();

            let evolver = Evolver::new(Config::default());
            let request = EvolveRequest {
                description: format!("deep {stage} gate regression {}", uuid::Uuid::new_v4()),
                tier: EvolveTier::Deep,
            };
            let failure = anyhow!("{detail}");
            let err = evolver.reject(
                &request,
                tmp.path(),
                GateFailure {
                    stage,
                    diff: "--- a/src.rs\n+++ b/src.rs\n",
                    err: &failure,
                    build_ok,
                    tests_ok,
                },
            );

            assert_eq!(
                std::fs::read_to_string(tmp.path().join("src.rs")).unwrap(),
                "fn main() {}\n",
                "the {stage} gate leaves the checkout as it found it"
            );
            assert!(!tmp.path().join("new_file.rs").exists());

            let text = format!("{err:#}");
            assert!(text.contains(&format!("failed the {stage} gate")), "{text}");
            assert!(text.contains(detail), "{text}");

            let log = Config::evolution_log_path().unwrap();
            let raw = std::fs::read_to_string(&log).unwrap();
            let recorded: DeepFailureEvent = raw
                .lines()
                .filter_map(|line| serde_json::from_str::<DeepFailureEvent>(line).ok())
                .find(|event| event.description == request.description)
                .expect("the failure is in the evolution log");
            assert_eq!(recorded.stage, stage);
            assert_eq!(recorded.build_ok, build_ok);
            assert_eq!(recorded.tests_ok, tests_ok);
            assert!(recorded.detail.contains(detail), "{}", recorded.detail);
            assert!(recorded.diff.is_some(), "the rejected diff is kept");
        }
    }

    #[test]
    fn installing_the_rebuilt_binary_swaps_it_in_or_fails_loudly() {
        let tmp = tempfile::tempdir().unwrap();
        let built = tmp.path().join("built-wizard");
        std::fs::write(&built, "new build").unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let installed = bin.join("wizard");
        std::fs::write(&installed, "old build").unwrap();

        let evolver = Evolver::new(Config::default());
        let landed = evolver
            .install_over(&built, &installed)
            .expect("the swap succeeds");
        assert_eq!(
            landed, installed,
            "the caller execs what is installed, not the build output"
        );
        assert_eq!(std::fs::read_to_string(&installed).unwrap(), "new build");
        assert_eq!(
            std::fs::read_to_string(bin.join("wizard.prev")).unwrap(),
            "old build",
            "the way back is kept beside it"
        );

        // A swap that cannot happen is an error. Returning the build output
        // instead reads as success to every caller while `wizard` on PATH (and
        // the continuous loop's re-exec) keeps running the old binary.
        let unwritable = tmp.path().join("no-such-dir").join("wizard");
        let err = format!(
            "{:#}",
            evolver
                .install_over(&built, &unwritable)
                .expect_err("a failed swap is not a success")
        );
        assert!(err.contains("installing the rebuilt binary over"), "{err}");
        assert!(err.contains("sudo install -m755"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn the_install_target_is_resolved_through_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("wizard");
        std::fs::write(&real, "build").unwrap();
        assert!(is_same_binary(&real, &real));

        // The managed-install case: /usr/local/bin/wizard is a symlink to the
        // binary that is actually running, and a swap that did not resolve it
        // would replace the link with a regular file and leave the real binary
        // at the old version.
        let link = tmp.path().join("wizard-link");
        crate::platform::paths::symlink(&real, &link).unwrap();
        assert!(is_same_binary(&link, &real));

        let other = tmp.path().join("other");
        std::fs::write(&other, "build").unwrap();
        assert!(
            !is_same_binary(&real, &other),
            "the same bytes are not the same file"
        );
        assert!(
            !is_same_binary(&tmp.path().join("gone"), &tmp.path().join("gone")),
            "two paths that do not resolve are not 'the same binary'"
        );

        // And what `install_binary` actually installs over is absolute, so the
        // staged copy never lands relative to whatever cwd the agent had.
        let exe = resolved_exe().expect("the test binary is on disk");
        assert!(exe.is_absolute(), "{}", exe.display());
    }

    #[test]
    fn an_unresolvable_executable_fails_the_install_instead_of_reporting_one() {
        // `resolved_exe` answering `None` here would let the install read that
        // as "nothing needed installing", so a deep evolve whose binary never
        // moved would be recorded as `DeepRebuilt` and print "Rebuilt Wizard"
        // while `wizard` on PATH stayed at the old version and `evolve undo`
        // pointed at a `wizard.prev` nobody had written. The condition is
        // ordinary: once anything has renamed over the running binary, Linux
        // reports `/proc/self/exe` as `<path> (deleted)` and canonicalizing it
        // fails with ENOENT.
        let tmp = tempfile::tempdir().unwrap();
        let built = tmp.path().join("built-wizard");
        std::fs::write(&built, "new build").unwrap();

        let evolver = Evolver::new(Config::default());
        let err = format!(
            "{:#}",
            evolver
                .install_to(&built, Err(anyhow!("canonicalizing /proc/self/exe")))
                .expect_err("an install that did not happen is not a success")
        );
        assert!(
            err.contains("could not locate the running executable"),
            "{err}"
        );
        // And it says how to finish the job by hand, naming the binary the
        // build did produce.
        assert!(err.contains("sudo install -m755"), "{err}");
        assert!(err.contains(&built.display().to_string()), "{err}");

        // The one case that legitimately returns the build output: already
        // running from it, so there is nothing to install.
        let landed = evolver
            .install_to(&built, Ok(built.clone()))
            .expect("already installed");
        assert_eq!(landed, built);
    }

    #[test]
    fn the_termux_probe_is_the_platform_layers_one() {
        // This module carried a byte-for-byte copy of `platform::host::is_termux`
        // and called it from `ensure_toolchain`, so hardening the detector in
        // the file the module docs point at left deep evolve running the
        // `sh.rustup.rs` installer on an Android device. Structural, because
        // the divergence is only observable on Termux: what has to hold is
        // that there is one probe, not that this host is or is not Termux.
        let source = include_str!("deep.rs");
        let (production, _) = source
            .split_once("#[cfg(test)]\nmod tests {")
            .expect("this module ends with its test module");
        for needle in ["TERMUX_VERSION", "com.termux"] {
            assert!(
                !production.contains(needle),
                "the Termux probe belongs to crate::platform::host, not here: found {needle}"
            );
        }
        assert_eq!(
            production.matches("crate::platform::is_termux()").count(),
            1,
            "one call, to the platform detector"
        );
    }
}
