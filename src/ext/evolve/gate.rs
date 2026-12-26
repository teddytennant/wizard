//! The rungs a model-authored patch must clear before it may replace the
//! user's binary: `cargo build`, `cargo test`, then the built binary answering
//! `--version`. Every rung runs under a deadline, in a process group of its
//! own, and is killed whole however the run ends.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::AsyncBufReadExt as _;

use crate::platform::process::ProcessGroupExt as _;
use crate::platform::toolchain::{augmented_path, find_cargo};

/// Deep evolve's build step. `--locked` is on the *build* because that is the
/// first cargo invocation to touch `Cargo.lock`: whichever one runs first is
/// the one that either rejects a patch that invented a dependency or quietly
/// resolves it (and runs its build script) for everything after it.
const BUILD_ARGS: [&str; 3] = ["build", "--release", "--locked"];

/// Deep evolve's test step, sharing the build's artifacts and its lockfile
/// rule.
const TEST_ARGS: [&str; 3] = ["test", "--release", "--locked"];

/// How long `cargo test --release --locked` may run before deep evolve gives
/// up on it. Generous, because a release-mode test build of a 87k-line crate
/// on a cold cache is genuinely slow, but bounded: a patch that deadlocks a
/// test must not hang Wizard forever. [`TEST_TIMEOUT_ENV`] overrides it for
/// slow machines. `pub(crate)` so the `evolve` tool's description can be held
/// to the bound it promises the model.
pub(crate) const DEFAULT_TEST_TIMEOUT: Duration = Duration::from_secs(45 * 60);

/// How long the built binary gets to answer `--version`. A binary that starts
/// answers in milliseconds; anything near this is one that will not.
const SMOKE_TIMEOUT: Duration = Duration::from_secs(60);

/// Environment variable overriding [`DEFAULT_TEST_TIMEOUT`], in seconds. Named
/// once so the variable [`test_timeout`] reads and the one the timeout error
/// tells the user to raise cannot drift apart.
const TEST_TIMEOUT_ENV: &str = "WIZARD_EVOLVE_TEST_TIMEOUT_SECS";

/// Lines of failing build/test output kept for the error and the evolution
/// log. Enough for a few failing test names plus their assertions.
const MAX_FAILURE_LINES: usize = 80;

/// `cargo build --release --locked` in `source_dir`; returns the built binary.
///
/// `--locked` belongs on this step, not only on the test step that follows
/// it: a build without it *reconciles* `Cargo.lock` with `Cargo.toml`
/// (resolving, downloading, and running the new crate's `build.rs`) before
/// anything else gets to look, so by the time `cargo test --locked` ran the
/// evidence was already gone. Here it means a patch that invents a
/// dependency is rejected at the first rung, before that crate's build
/// script executes on the user's machine.
///
/// Bounded for a stronger reason than the test rung: this is the rung that
/// *first* executes the patch's own code. `cargo build` runs the tree's
/// `build.rs` and every proc macro before any rung has reported a verdict, so
/// a patch that edits the existing build script (which `--locked` does not
/// prevent, since it invents no dependency) can simply never return.
///
/// `echo` additionally prints the output as it arrives so a CLI user can
/// watch a long compile; it is captured either way, because it is the failure
/// detail the evolution log keeps and the next attempt learns from.
pub(super) async fn build(source_dir: &Path, echo: bool) -> Result<PathBuf> {
    match run_cargo(source_dir, BUILD_ARGS, echo).await? {
        CargoRun::Finished { success: true, .. } => {}
        CargoRun::Finished { output, .. } => bail!(
            "cargo build --release --locked failed:\n{}",
            tail_lines(&output, MAX_FAILURE_LINES)
        ),
        // A build that will not finish is a failed rung, not an unknown one,
        // the same call the test rung makes about its own timeout.
        CargoRun::TimedOut { secs, .. } => bail!(
            "cargo build --release --locked did not finish within {secs}s; the patch's own \
             build script or proc macros may not terminate. Treated as a failed build."
        ),
    }
    let binary = source_dir.join("target").join("release").join("wizard");
    if !binary.is_file() {
        bail!(
            "build succeeded but the binary is missing at {}",
            binary.display()
        );
    }
    Ok(binary)
}

/// `cargo test --release --locked` in `source_dir`: the gate that decides
/// whether a model-authored patch may replace the user's binary.
///
/// Without it "it compiles and prints a version string" is the entire bar,
/// which any plausible-looking patch clears while quietly breaking the
/// agent loop. `--release` reuses the artifacts the preceding build just
/// produced; `--locked` is carried here as well as on the build so the
/// lockfile is checked again after whatever the build did.
pub(super) async fn run_tests(source_dir: &Path) -> Result<()> {
    test_verdict(run_cargo(source_dir, TEST_ARGS, false).await?)
}

/// How a cargo run under [`test_timeout`] came back.
#[derive(Debug)]
pub(super) enum CargoRun {
    /// Cargo exited, with its combined stdout+stderr.
    Finished { success: bool, output: String },
    /// Cargo was still running when the deadline expired and was killed,
    /// with whatever it had printed by then.
    TimedOut { secs: u64, output: String },
}

/// Run `cargo <args>` in `source_dir` under [`test_timeout`], capturing its
/// output, and kill everything it started however the run ends.
async fn run_cargo(source_dir: &Path, args: [&str; 3], echo: bool) -> Result<CargoRun> {
    let cargo = find_cargo().context("cargo is not available (no Rust toolchain installed)")?;
    let command = format!("cargo {}", args.join(" "));
    let timeout = test_timeout();
    let mut child = tokio::process::Command::new(&cargo)
        .args(args)
        .current_dir(source_dir)
        .env("PATH", augmented_path())
        // A test that reads stdin would otherwise block until the timeout.
        .stdin(Stdio::null())
        // Piped, never inherited: a stray crate must not print into the TUI's
        // frame, and the failing tail is what the next attempt learns from.
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Reaches cargo itself when this future is dropped; the rustc, build
        // scripts and test binaries it forked need the process-group kill.
        .kill_on_drop(true)
        .own_process_group()
        .spawn()
        .with_context(|| format!("running {command}"))?;
    // Armed for every exit from this function except the one that reaped
    // cargo itself. The timeout is not the only way this future dies: the
    // TUI's interrupt aborts the turn that is awaiting it, a subagent's step
    // budget drops it, and the runtime drops it on shutdown.
    let guard = GroupKillGuard(child.id());
    let stdout = child.stdout.take().context("capturing cargo output")?;
    let stderr = child.stderr.take().context("capturing cargo output")?;
    // Drained as it arrives rather than collected at the end, so a run that is
    // killed still has something to report: what a hung suite printed on the
    // way is the only evidence of *which* test hung.
    let captured = Mutex::new(String::new());
    // Draining both pipes and reaping cargo go under **one** deadline. Split
    // apart they are not a deadline at all: a pipe reaches EOF only when every
    // process holding its write end has exited, so a build script that never
    // returns parks the drain forever and a separate `wait` is never reached.
    let finish = async {
        tokio::try_join!(
            drain_into(stdout, &captured, echo),
            drain_into(stderr, &captured, echo)
        )?;
        child
            .wait()
            .await
            .with_context(|| format!("waiting for {command}"))
    };
    match tokio::time::timeout(timeout, finish).await {
        Ok(status) => {
            let status = status?;
            // Reaped, so from here the pid may be recycled and must never be
            // signalled again. There is no await between the reap and this
            // line, so no cancellation can land inside the window.
            guard.disarm();
            Ok(CargoRun::Finished {
                success: status.success(),
                output: taken(&captured),
            })
        }
        // Nothing has been killed yet: `finish` only borrowed `child`, so
        // cargo is still running. The guard's `Drop` on the way out is what
        // ends the run, cargo and everything it forked.
        Err(_) => Ok(CargoRun::TimedOut {
            secs: timeout.as_secs(),
            output: taken(&captured),
        }),
    }
}

/// Kills the process group it holds when it goes out of scope, unless
/// [`GroupKillGuard::disarm`] said the run is over.
///
/// tokio's `kill_on_drop` reaches exactly one process, the one it spawned, and
/// a cargo run is a tree. Putting cargo in a group of its own is what makes
/// the whole tree killable, and it is also what takes cargo *out* of the
/// terminal's foreground group: nothing else on the machine will end that tree
/// on Wizard's behalf. So every way out of the run has to deliver the
/// kill, not just the timeout arm, and a `Drop` is the only spelling of "every
/// way out" that a later edit cannot forget. The one exception the guard
/// cannot cover is a signal that kills Wizard outright (`SIGKILL`, or a
/// `SIGINT` in a terminal that owns a non-TUI run): destructors do not run
/// then, and the group survives. That is the same tradeoff `tools::shell` and
/// `tools::tasks` make for their own spawns.
///
/// The group id is only safe to signal while the child has not been reaped:
/// after that the pid can be recycled, and a stale group kill would land on
/// somebody else's processes. The `Option` is because
/// `tokio::process::Child::id` returns none once the child has been reaped.
struct GroupKillGuard(Option<u32>);

impl GroupKillGuard {
    /// The child was reaped; there is nothing left to kill and the pid is no
    /// longer ours to signal.
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for GroupKillGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            crate::platform::process::kill_tree(pid);
        }
    }
}

/// Append every line `reader` produces to `sink`, so the text survives the
/// future being dropped. Two of these share one buffer: cargo's diagnostics go
/// to stderr and the test harness's results to stdout, and the failing tail is
/// whichever of them spoke last.
async fn drain_into<R>(reader: R, sink: &Mutex<String>, echo: bool) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut lines = tokio::io::BufReader::new(reader).lines();
    while let Some(line) = lines.next_line().await.context("reading cargo output")? {
        if echo {
            println!("{line}");
        }
        let mut sink = sink.lock().unwrap_or_else(PoisonError::into_inner);
        sink.push_str(&line);
        sink.push('\n');
    }
    Ok(())
}

/// The captured output so far. Poison is stepped over rather than panicked on:
/// a lock poisoned by a drained pipe is still holding the only account of what
/// the suite printed.
fn taken(sink: &Mutex<String>) -> String {
    sink.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

/// Run `binary --version` and check it exits 0 printing a `wizard …`
/// version line, before trusting it to replace the running executable.
pub(super) async fn smoke_test(binary: &Path) -> Result<()> {
    // Bounded and group-killed, like the two rungs before it. This starts the
    // freshly built *model-authored* binary, so "it never returns" is a thing
    // it can choose to do, and it ran blocking, on a tokio worker thread, with
    // no timeout at all. A `--version` that answers is the whole test, so the
    // budget can be short.
    let child = tokio::process::Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .own_process_group()
        .spawn()
        .with_context(|| format!("running {} --version", binary.display()))?;
    let guard = GroupKillGuard(child.id());
    let output = match tokio::time::timeout(SMOKE_TIMEOUT, child.wait_with_output()).await {
        Ok(result) => {
            let output =
                result.with_context(|| format!("running {} --version", binary.display()))?;
            guard.disarm();
            output
        }
        Err(_) => bail!(
            "{} --version did not answer within {SMOKE_TIMEOUT:?}",
            binary.display()
        ),
    };
    if !output.status.success() {
        bail!(
            "{} --version exited with {}",
            binary.display(),
            output.status
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !stdout.trim_start().starts_with("wizard") {
        bail!(
            "{} --version printed {:?} instead of a wizard version",
            binary.display(),
            stdout.trim()
        );
    }
    Ok(())
}

/// The verdict on a test run, split out from [`run_tests`] so the
/// rule is one testable decision: only a clean exit passes.
///
/// A timeout counts as a failure, never a pass. The tempting reading of "we
/// could not tell" is that the patch is probably fine; the honest one is that
/// a patch which hangs the suite is exactly the patch that must not replace a
/// working binary.
pub(super) fn test_verdict(run: CargoRun) -> Result<()> {
    match run {
        CargoRun::Finished { success: true, .. } => Ok(()),
        CargoRun::Finished { output, .. } => bail!(
            "cargo test --release --locked failed:\n{}",
            tail_lines(&output, MAX_FAILURE_LINES)
        ),
        // The tail matters most here: it names the test that was still
        // running, which is the one thing the next attempt needs and the one
        // thing a bare "did not finish" withholds.
        CargoRun::TimedOut { secs, output } => {
            let tail = tail_lines(&output, MAX_FAILURE_LINES);
            let tail = if tail.trim().is_empty() {
                "(it printed nothing before the kill)".to_string()
            } else {
                tail
            };
            bail!(
                "cargo test --release --locked did not finish within {secs}s and was killed; \
                 a timeout counts as a failing test suite, so the patch is rejected \
                 (raise {TEST_TIMEOUT_ENV} if this machine is simply slow). Last output before \
                 the kill:\n{tail}"
            )
        }
    }
}

/// Bound on the deep-evolve test step: [`DEFAULT_TEST_TIMEOUT`], or
/// [`TEST_TIMEOUT_ENV`] when it parses to a non-zero number of seconds. A
/// garbled or zero value falls back to the default rather than disabling the
/// bound.
fn test_timeout() -> Duration {
    parse_test_timeout(std::env::var(TEST_TIMEOUT_ENV).ok().as_deref())
}

/// Pure half of [`test_timeout`].
fn parse_test_timeout(raw: Option<&str>) -> Duration {
    raw.map(str::trim)
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_TEST_TIMEOUT)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::path::PathBuf;

    use super::*;
    #[cfg(unix)]
    use crate::platform::{exe_swap, shell};

    #[test]
    fn tail_lines_keeps_the_end() {
        let text = "1\n2\n3\n4";
        assert_eq!(tail_lines(text, 2), "3\n4");
        assert_eq!(tail_lines(text, 10), text);
    }

    #[test]
    fn a_failing_test_suite_rejects_the_patch() {
        // The whole point of the gate: the patch compiled, so the build rung
        // passed, and the suite is what catches it.
        let err = test_verdict(CargoRun::Finished {
            success: false,
            output: "running 3 tests\ntest agent::loops ... FAILED\nassertion failed: ok\n"
                .to_string(),
        })
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("cargo test --release --locked failed"),
            "{err}"
        );
        // The failing output rides along so the next attempt can learn from it.
        assert!(err.contains("test agent::loops ... FAILED"), "{err}");

        assert!(
            test_verdict(CargoRun::Finished {
                success: true,
                output: "test result: ok. 900 passed".to_string(),
            })
            .is_ok()
        );
    }

    #[test]
    fn a_test_timeout_counts_as_a_failure_never_a_pass() {
        let err = test_verdict(CargoRun::TimedOut {
            secs: 2700,
            output: "running 900 tests\ntest agent::loops_forever has been running for over 60 \
                     seconds\n"
                .to_string(),
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("did not finish within 2700s"), "{err}");
        assert!(err.contains("rejected"), "{err}");
        // The tail is what the next attempt reads, and on a timeout it is the
        // only thing that says *which* test hung. docs/evolve.md promises it
        // for this arm as well as the failure one.
        assert!(err.contains("agent::loops_forever"), "{err}");
    }

    #[test]
    fn a_timeout_that_captured_nothing_says_so() {
        // The empty case has to read as "it printed nothing", not as a message
        // that trails off after a colon.
        let err = test_verdict(CargoRun::TimedOut {
            secs: 60,
            output: String::new(),
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("printed nothing before the kill"), "{err}");
    }

    #[test]
    fn the_test_timeout_is_bounded_and_overridable() {
        assert_eq!(parse_test_timeout(None), DEFAULT_TEST_TIMEOUT);
        assert_eq!(parse_test_timeout(Some(" 600 ")), Duration::from_secs(600));
        // Neither garbage nor zero may disable the bound.
        assert_eq!(parse_test_timeout(Some("soon")), DEFAULT_TEST_TIMEOUT);
        assert_eq!(parse_test_timeout(Some("0")), DEFAULT_TEST_TIMEOUT);
    }

    /// A crate whose `Cargo.toml` names a dependency its `Cargo.lock` does not:
    /// what a patch that invents a dependency leaves behind. The dependency is
    /// a path, so the mismatch is detectable with no network and no registry.
    fn crate_with_a_stale_lockfile(dir: &Path) {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src").join("main.rs"), "fn main() {}\n").unwrap();
        std::fs::create_dir_all(dir.join("helper").join("src")).unwrap();
        std::fs::write(
            dir.join("helper").join("src").join("lib.rs"),
            "pub fn help() {}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("helper").join("Cargo.toml"),
            "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\n\n[package]\nname = \"lockfile-probe\"\nversion = \"0.1.0\"\n\
             \nedition = \"2021\"\n\n[dependencies]\nhelper = { path = \"helper\" }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("Cargo.lock"),
            "version = 3\n\n[[package]]\nname = \"lockfile-probe\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
    }

    #[test]
    fn the_build_gate_refuses_a_patch_that_would_rewrite_the_lockfile() {
        if find_cargo().is_none() {
            eprintln!("skipping: cargo is unavailable");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        crate_with_a_stale_lockfile(tmp.path());
        let lock_before = std::fs::read_to_string(tmp.path().join("Cargo.lock")).unwrap();

        // Verbose on purpose: this is the CLI path (`wizard --evolve --deep`),
        // which inherits the compiler's streams by default; `reject` needs the
        // real failure text, not the literal string "see output above".
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let outcome = runtime.block_on(async {
            // Bounded so a machine whose cargo is blocked on a package-cache
            // lock reports that rather than hanging the suite.
            tokio::time::timeout(Duration::from_secs(180), build(tmp.path(), true)).await
        });
        let Ok(result) = outcome else {
            eprintln!("skipping: cargo did not answer within the bound");
            return;
        };

        let err = format!("{:#}", result.expect_err("--locked rejects the stale lock"));
        // Split the module's own "cargo build --release --locked failed:"
        // prefix off first. That prefix names the flag whatever went wrong, so
        // asserting `--locked` against the whole message would pass for a
        // build that failed for any reason at all, including one where the
        // flag had been dropped. What has to be true is that *cargo* refused,
        // and said so because of the lockfile.
        let (_, cargo_said) = err
            .split_once("failed:\n")
            .unwrap_or_else(|| panic!("no captured cargo output in: {err}"));
        assert!(cargo_said.contains("lock file"), "{err}");
        assert!(cargo_said.contains("--locked"), "{err}");
        // The point of putting `--locked` on the build rather than only on the
        // test step: the lockfile is still the committed one, so nothing was
        // resolved, downloaded, or had its build script run before the gate
        // got a look.
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("Cargo.lock")).unwrap(),
            lock_before,
            "a rejected patch never gets its lockfile written for it"
        );
    }

    #[cfg(unix)]
    const KILL_PROBE_ENV: &str = "WIZARD_EVOLVE_KILL_PROBE_DIR";
    #[cfg(unix)]
    const KILL_PROBE_PREFIX: &str = "grandchild-survived=";

    /// A stand-in `cargo` at `<dir>/cargo`: it answers `--version` (which is
    /// how [`find_cargo`] decides a toolchain works), and on any other
    /// invocation announces itself, forks a grandchild that outlives the
    /// timeout, and sleeps far past it. The grandchild is the `wizard-<hash>`
    /// test binary cargo forks in the real thing, and its marker is how we see
    /// it survive; `started` is the positive control that says the shim was
    /// reached at all.
    #[cfg(unix)]
    fn write_cargo_shim(dir: &Path) {
        let shim = dir.join("cargo");
        std::fs::write(
            &shim,
            format!(
                "{}\n\
                 case \"$1\" in --version) echo 'cargo 1.0.0'; exit 0;; esac\n\
                 touch started\n\
                 (sleep 5 && touch grandchild-survived) &\n\
                 sleep 30\n",
                // Not `#!/bin/sh`: Termux has no `/bin`, and a shim that
                // cannot exec turns this probe into a real `cargo test` run in
                // an empty directory, which fails for the wrong reason.
                shell::shebang()
            ),
        )
        .unwrap();
        exe_swap::set_executable(&shim).unwrap();
    }

    /// Drives the real [`run_tests`] against that shim and reports
    /// whether the grandchild survived. Inert unless the parent set
    /// [`KILL_PROBE_ENV`]: it needs `PATH` and the timeout variable set for a
    /// whole process, which is only sound in a child of our own.
    #[cfg(unix)]
    #[test]
    fn timed_out_run_probe() {
        let Some(dir) = std::env::var_os(KILL_PROBE_ENV) else {
            return;
        };
        let dir = PathBuf::from(dir);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let verdict = runtime.block_on(async {
            // Bounded at two seconds by the parent, so this comes back
            // almost immediately with the timeout verdict.
            let err = format!(
                "{:#}",
                run_tests(&dir).await.expect_err("the shim never finishes")
            );
            // The failure has to be the timeout, not "no cargo on this PATH":
            // otherwise nothing was ever spawned and the verdict below would
            // be a green light for a run that did not happen.
            assert!(err.contains("did not finish within 2s"), "{err}");
            assert!(dir.join("started").exists(), "the shim never ran: {err}");
            // Past the point where a surviving grandchild would write its
            // marker (it sleeps five seconds; the kill landed after two).
            tokio::time::sleep(Duration::from_secs(5)).await;
            dir.join("grandchild-survived").exists()
        });
        println!("{KILL_PROBE_PREFIX}{verdict}");
    }

    #[cfg(unix)]
    #[test]
    fn a_timed_out_test_run_kills_what_cargo_forked() {
        // Through `run_tests` itself, not through a hand-rolled command with
        // its own process-group call: the thing that has to hold is that *the
        // production path* both puts cargo in a group of its own and kills
        // that group when the timeout fires. A test that spawns its own
        // process group only proves the kill primitive works, and stays green
        // when the two lines that matter are deleted from `run_tests`.
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        let source = tmp.path().join("source");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&source).unwrap();
        write_cargo_shim(&bin);

        let survived =
            kill_probe_verdict("timed_out_run_probe", KILL_PROBE_ENV, &source, &bin, "2");
        assert_eq!(
            survived, "false",
            "a process the run forked outlived the timeout kill"
        );
    }

    #[cfg(unix)]
    const BUILD_PROBE_ENV: &str = "WIZARD_EVOLVE_BUILD_PROBE_DIR";

    /// The build rung's own deadline, against the same shim. Inert unless the
    /// parent set [`BUILD_PROBE_ENV`], for the same reason as
    /// [`timed_out_run_probe`].
    #[cfg(unix)]
    #[test]
    fn timed_out_build_probe() {
        let Some(dir) = std::env::var_os(BUILD_PROBE_ENV) else {
            return;
        };
        let dir = PathBuf::from(dir);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let verdict = runtime.block_on(async {
            let err = format!(
                "{:#}",
                build(&dir, false)
                    .await
                    .expect_err("the shim never finishes")
            );
            assert!(err.contains("did not finish within 2s"), "{err}");
            assert!(dir.join("started").exists(), "the shim never ran: {err}");
            tokio::time::sleep(Duration::from_secs(5)).await;
            dir.join("grandchild-survived").exists()
        });
        println!("{KILL_PROBE_PREFIX}{verdict}");
    }

    #[cfg(unix)]
    #[test]
    fn a_build_that_never_finishes_hits_the_timeout() {
        // The build rung drains cargo's stderr to a line reader and then waits
        // on the child. With the timeout wrapped around the wait alone it was
        // unreachable code: stderr only EOFs once every holder of the write
        // end is gone, so a build script that hangs (and the grandchild this
        // shim forks, which inherits the pipe) parks the drain forever and the
        // whole deep evolve hangs with it, no revert, no `evolution.jsonl`
        // entry. What has to hold is that `build` *returns*, with the timeout
        // verdict, and takes the tree cargo forked with it.
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        let source = tmp.path().join("source");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&source).unwrap();
        write_cargo_shim(&bin);

        let survived =
            kill_probe_verdict("timed_out_build_probe", BUILD_PROBE_ENV, &source, &bin, "2");
        assert_eq!(
            survived, "false",
            "a process the build forked outlived the timeout kill"
        );
    }

    /// Runs one of the kill probes in a child process with the shim first on
    /// `PATH`, and returns the verdict it printed.
    #[cfg(unix)]
    fn kill_probe_verdict(
        probe: &str,
        probe_env: &str,
        source: &Path,
        bin: &Path,
        run_timeout_secs: &str,
    ) -> String {
        let path = match std::env::var_os("PATH") {
            Some(existing) => {
                let mut dirs = vec![bin.to_path_buf()];
                dirs.extend(std::env::split_paths(&existing));
                std::env::join_paths(dirs).expect("join PATH")
            }
            None => bin.as_os_str().to_os_string(),
        };
        let output = std::process::Command::new(std::env::current_exe().expect("test binary path"))
            .args([
                "--exact",
                &format!("ext::evolve::gate::tests::{probe}"),
                "--nocapture",
            ])
            .env(probe_env, source)
            .env(TEST_TIMEOUT_ENV, run_timeout_secs)
            .env("PATH", path)
            .output()
            .expect("run the kill probe");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(output.status.success(), "probe failed:\n{stdout}");
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(KILL_PROBE_PREFIX))
            .unwrap_or_else(|| panic!("probe printed no verdict:\n{stdout}"))
            .to_string()
    }

    #[cfg(unix)]
    const CANCEL_PROBE_ENV: &str = "WIZARD_EVOLVE_CANCEL_PROBE_DIR";

    /// The other way a run ends: the future is dropped from outside, long
    /// before its own timeout. Inert unless the parent set
    /// [`CANCEL_PROBE_ENV`], for the same reason as [`timed_out_run_probe`].
    #[cfg(unix)]
    #[test]
    fn cancelled_run_probe() {
        let Some(dir) = std::env::var_os(CANCEL_PROBE_ENV) else {
            return;
        };
        let dir = PathBuf::from(dir);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let verdict = runtime.block_on(async {
            // The run's own budget is ten minutes here, so nothing inside
            // `run_tests` fires: this drops the future from outside, which is
            // what the TUI's interrupt, a subagent running out of steps and a
            // runtime shutdown all do to it.
            let outcome = tokio::time::timeout(Duration::from_secs(2), run_tests(&dir)).await;
            assert!(
                outcome.is_err(),
                "the shim never finishes, so run_tests must not have returned"
            );
            assert!(dir.join("started").exists(), "the shim never ran");
            // Past the point where a surviving grandchild would write its
            // marker (it sleeps five seconds; the cancel landed after two).
            tokio::time::sleep(Duration::from_secs(5)).await;
            dir.join("grandchild-survived").exists()
        });
        println!("{KILL_PROBE_PREFIX}{verdict}");
    }

    #[cfg(unix)]
    #[test]
    fn a_cancelled_test_run_kills_what_cargo_forked_too() {
        // The timeout arm is not the only exit. Putting cargo in a process
        // group of its own also takes it *out* of the terminal's foreground
        // group, so nothing else on the machine will end that tree on Wizard's
        // behalf; if the only group kill hangs off the timeout, every other
        // cancellation leaks the whole `cargo test` tree, which on a release
        // build is every core on the box for the next forty-five minutes.
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        let source = tmp.path().join("source");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&source).unwrap();
        write_cargo_shim(&bin);

        let survived = kill_probe_verdict(
            "cancelled_run_probe",
            CANCEL_PROBE_ENV,
            &source,
            &bin,
            "600",
        );
        assert_eq!(
            survived, "false",
            "a process the run forked outlived the cancellation"
        );
    }

    /// Prints the timeout [`test_timeout`] resolves to, for
    /// [`the_test_timeout_reads_the_variable_it_documents`]. Inert unless the
    /// parent set [`TIMEOUT_PROBE_ENV`].
    #[test]
    fn timeout_probe() {
        if std::env::var_os(TIMEOUT_PROBE_ENV).is_none() {
            return;
        }
        println!("{TIMEOUT_PROBE_PREFIX}{}", test_timeout().as_secs());
    }

    const TIMEOUT_PROBE_ENV: &str = "WIZARD_EVOLVE_TIMEOUT_PROBE";
    const TIMEOUT_PROBE_PREFIX: &str = "timeout-secs=";

    #[test]
    fn the_test_timeout_reads_the_variable_it_documents() {
        // `parse_test_timeout` is covered above; what is not is the wiring,
        // and a typo in the variable name would pass every other test in this
        // file. The read happens in a child process rather than through
        // `set_var`, which is unsound against the threads this suite runs on.
        let exe = std::env::current_exe().expect("test binary path");
        let resolve = |value: Option<&str>| -> u64 {
            let mut cmd = std::process::Command::new(&exe);
            cmd.args([
                "--exact",
                "ext::evolve::gate::tests::timeout_probe",
                "--nocapture",
            ])
            .env(TIMEOUT_PROBE_ENV, "1");
            match value {
                Some(value) => cmd.env(TEST_TIMEOUT_ENV, value),
                None => cmd.env_remove(TEST_TIMEOUT_ENV),
            };
            let output = cmd.output().expect("run the timeout probe");
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            assert!(output.status.success(), "probe failed:\n{stdout}");
            stdout
                .lines()
                .find_map(|line| line.strip_prefix(TIMEOUT_PROBE_PREFIX))
                .and_then(|secs| secs.parse().ok())
                .unwrap_or_else(|| panic!("probe printed no timeout:\n{stdout}"))
        };

        assert_eq!(resolve(Some("1200")), 1_200);
        assert_eq!(resolve(None), DEFAULT_TEST_TIMEOUT.as_secs());
        assert_eq!(resolve(Some("0")), DEFAULT_TEST_TIMEOUT.as_secs());

        // And the name the user is told to raise is the name that is read.
        let timed_out = test_verdict(CargoRun::TimedOut {
            secs: 1,
            output: String::new(),
        })
        .unwrap_err()
        .to_string();
        assert!(timed_out.contains(TEST_TIMEOUT_ENV), "{timed_out}");
    }
}
