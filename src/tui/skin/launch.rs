//! Start a look. The looks are separate binaries installed next to `wizard`.
//! The look runs as a child and this process waits for it, so the update check
//! it already started can finish and `/ui` inside the look can start another
//! when it quits. The conversation, model and mode go along as a [`Handoff`];
//! the session store is the same one `wizard acp` already uses.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::Skin;
use super::handoff::{self, Handoff};
use crate::agent::permissions::PermissionMode;
use crate::claude::statusline::PROJECT_ENV as PROJECT_STATUS_LINE;
use crate::claude::trust::{self, Gate};
use crate::platform::process::{DieWithParentExt, PARENT_ENV};

/// The looks run this binary as `wizard acp`, and read its path from here.
const WIZARD_BIN: &str = "WIZARD_BIN";

/// Run the `wizard-ui-*` binary for `skin` with `args` and wait for it,
/// carrying `handoff` into it. Returns its exit code.
///
/// The terminal must already be restored: the look sets it up for itself.
pub async fn run(
    skin: Skin,
    args: &[String],
    handoff: Option<&Handoff>,
    provider: Option<&str>,
    permission_mode: Option<PermissionMode>,
) -> Result<i32> {
    let name = skin.companion_bin();
    let wizard = std::env::current_exe().context("finding this wizard binary")?;
    let program = find_companion(&wizard, name)?;
    let mut cmd = tokio::process::Command::new(&program);
    cmd.args(args);
    cmd.env(WIZARD_BIN, &wizard);
    // `kill -9` of this process must not leave the look drawing on a terminal
    // the shell has taken back. SIGTERM, not SIGKILL: the look puts the
    // terminal right on the way out. Only wizard-tui reads the pid, to notice
    // where there is no pdeathsig; the other looks get the Linux half.
    #[cfg(unix)]
    cmd.die_with_parent(libc::SIGTERM);
    if skin == Skin::Wizard {
        cmd.env(PARENT_ENV, std::process::id().to_string());
    } else {
        cmd.env_remove(PARENT_ENV);
    }
    // The look must not see WIZARD_SKIN: its own `wizard acp` children would
    // inherit it, and the choice it already made is the one being run.
    cmd.env_remove(super::ENV_SKIN);
    // `--provider` is for this run, so the look's `wizard acp` has to be told.
    match provider {
        Some(name) => cmd.env(super::ENV_PROVIDER, name),
        None => cmd.env_remove(super::ENV_PROVIDER),
    };
    match permission_mode {
        Some(mode) => cmd.env(super::ENV_PERMISSION_MODE, mode.as_str()),
        None => cmd.env_remove(super::ENV_PERMISSION_MODE),
    };
    match handoff {
        Some(handoff) => cmd.env(handoff::ENV, handoff.to_env()),
        None => cmd.env_remove(handoff::ENV),
    };
    match std::env::current_dir()
        .ok()
        .and_then(|dir| project_status_line(&dir))
    {
        Some(line) => cmd.env(PROJECT_STATUS_LINE, line),
        None => cmd.env_remove(PROJECT_STATUS_LINE),
    };
    #[cfg(unix)]
    let _interrupts = IgnoreInterrupts::during(&mut cmd);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("starting {name} ({})", program.display()))?;
    wait(&mut child).await
}

/// The `statusLine` a trusted project's settings add to the user's, as JSON, for
/// [`PROJECT_STATUS_LINE`]. The looks never read a project's settings files:
/// they run the command through `sh -c`, so what they run is what the trust gate
/// approved, read once here, and `None` for a project it has not approved.
fn project_status_line(project: &Path) -> Option<String> {
    use crate::claude::settings::{Trust, load};
    let Gate::Allowed(surface) = trust::gate(project) else {
        return None;
    };
    let approved = load(project, Trust::Approved(&surface)).status_line?;
    // What the user's own files and the managed ones say needs no hand-over.
    (load(project, Trust::Refused).status_line.as_ref() != Some(&approved))
        .then(|| approved.to_string())
}

/// Wait for the look. SIGTERM or SIGHUP sent to this process goes on to the
/// look, which puts the terminal back before it exits; this process then
/// exits like the signal. Left to their default, they killed `wizard` and
/// left the look drawing on a terminal the shell had taken back.
#[cfg(unix)]
async fn wait(child: &mut tokio::process::Child) -> Result<i32> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).context("listening for SIGTERM")?;
    let mut hup = signal(SignalKind::hangup()).context("listening for SIGHUP")?;
    let mut forwarded = None;
    loop {
        let signo = tokio::select! {
            status = child.wait() => {
                let status = status.context("waiting for the look")?;
                return Ok(forwarded.map_or_else(|| exit_code(status), |signo| 128 + signo));
            }
            _ = term.recv() => libc::SIGTERM,
            _ = hup.recv() => libc::SIGHUP,
        };
        if let Some(pid) = child.id() {
            // SAFETY: a signal to the child this process started and still waits on.
            unsafe { libc::kill(pid as libc::pid_t, signo) };
        }
        forwarded = Some(signo);
    }
}

#[cfg(not(unix))]
async fn wait(child: &mut tokio::process::Child) -> Result<i32> {
    Ok(exit_code(
        child.wait().await.context("waiting for the look")?,
    ))
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    status.code().unwrap_or(1)
}

/// What `system(3)` does around its child: a Ctrl+C typed while the look is
/// in cooked mode reaches the whole foreground group, and the look is the one
/// that should answer it. Without this the parent dies and the look is left
/// reading a terminal the shell has taken back.
///
/// `SIG_IGN` survives `exec`, so the child puts the defaults back before it
/// starts. Dropping the guard restores whatever this process had before.
#[cfg(unix)]
struct IgnoreInterrupts {
    int: libc::sighandler_t,
    quit: libc::sighandler_t,
}

#[cfg(unix)]
impl IgnoreInterrupts {
    fn during(cmd: &mut tokio::process::Command) -> Self {
        // SAFETY: `signal` is async-signal-safe, and the closure touches
        // nothing else between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                libc::signal(libc::SIGQUIT, libc::SIG_DFL);
                Ok(())
            });
        }
        // SAFETY: swapping a disposition and keeping the old one to restore.
        unsafe {
            Self {
                int: libc::signal(libc::SIGINT, libc::SIG_IGN),
                quit: libc::signal(libc::SIGQUIT, libc::SIG_IGN),
            }
        }
    }
}

#[cfg(unix)]
impl Drop for IgnoreInterrupts {
    fn drop(&mut self) {
        // SAFETY: restoring the dispositions `during` replaced.
        unsafe {
            libc::signal(libc::SIGINT, self.int);
            libc::signal(libc::SIGQUIT, self.quit);
        }
    }
}

/// True when `wizard-ui-*` is beside this binary or on `PATH`.
pub fn companion_installed(name: &str) -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|wizard| find_companion(&wizard, name).ok())
        .is_some()
}

/// `wizard-ui-*` beside `wizard`, then on `PATH`.
pub fn find_companion(wizard: &Path, name: &str) -> Result<PathBuf> {
    if let Some(found) = search_dirs(wizard)
        .into_iter()
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
    {
        return Ok(found);
    }
    let look = name
        .strip_prefix("wizard-ui-")
        .or_else(|| name.strip_prefix("wizard-"))
        .unwrap_or(name);
    bail!(
        "the {look} look is not installed. Re-run the installer, or put {name} next to wizard ({}) or on PATH.",
        wizard
            .parent()
            .map(|dir| dir.join(name))
            .unwrap_or_else(|| PathBuf::from(name))
            .display()
    )
}

#[cfg(not(test))]
fn search_dirs(wizard: &Path) -> Vec<PathBuf> {
    let beside = wizard.parent().map(Path::to_path_buf);
    let path = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    beside.into_iter().chain(path).collect()
}

/// Tests never look beside the test binary or on `PATH`: a machine with the
/// looks installed would otherwise start one in the middle of the suite.
#[cfg(test)]
fn search_dirs(_wizard: &Path) -> Vec<PathBuf> {
    SEARCH.with(|dirs| dirs.borrow().clone())
}

#[cfg(test)]
thread_local! {
    static SEARCH: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Make `dir` the only place this thread's lookups search, until the guard
/// drops.
#[cfg(test)]
pub fn pin_search(dir: &Path) -> SearchPinned {
    let previous = SEARCH.with(|dirs| dirs.replace(vec![dir.to_path_buf()]));
    SearchPinned { previous }
}

#[cfg(test)]
pub struct SearchPinned {
    previous: Vec<PathBuf>,
}

#[cfg(test)]
impl Drop for SearchPinned {
    fn drop(&mut self) {
        let previous = std::mem::take(&mut self.previous);
        SEARCH.with(|dirs| *dirs.borrow_mut() = previous);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_look_gets_its_arguments_and_its_exit_code_comes_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let look = dir.path().join("wizard-ui-pi");
        std::fs::write(
            &look,
            "#!/bin/sh\n[ \"$*\" = \"--prompt hi there\" ] && exit 7\n",
        )
        .expect("write the look");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&look, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let _search = pin_search(dir.path());
        let args = ["--prompt".to_string(), "hi there".to_string()];
        assert_eq!(
            run(Skin::Pi, &args, None, None, None)
                .await
                .expect("the look runs"),
            7
        );
    }

    #[tokio::test]
    async fn the_runs_provider_reaches_the_look_and_a_stale_one_does_not() {
        let dir = tempfile::tempdir().expect("tempdir");
        let look = dir.path().join("wizard-ui-claude");
        let seen = dir.path().join("seen");
        std::fs::write(
            &look,
            format!(
                "#!/bin/sh\nprintf %s \"$WIZARD_RUN_PROVIDER\" > {}\n",
                seen.display()
            ),
        )
        .expect("write the look");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&look, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let _search = pin_search(dir.path());
        run(Skin::Claude, &[], None, Some("claude"), None)
            .await
            .expect("the look runs");
        assert_eq!(std::fs::read_to_string(&seen).expect("written"), "claude");
        run(Skin::Claude, &[], None, None, None)
            .await
            .expect("the look runs");
        assert_eq!(std::fs::read_to_string(&seen).expect("written"), "");
    }

    #[tokio::test]
    async fn the_runs_permission_mode_reaches_the_look() {
        let dir = tempfile::tempdir().expect("tempdir");
        let look = dir.path().join("wizard-ui-claude");
        let seen = dir.path().join("seen");
        std::fs::write(
            &look,
            format!(
                "#!/bin/sh\nprintf %s \"$WIZARD_RUN_PERMISSION_MODE\" > {}\n",
                seen.display()
            ),
        )
        .expect("write the look");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&look, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let _search = pin_search(dir.path());
        let mode = Some(PermissionMode::Default);
        run(Skin::Claude, &[], None, None, mode)
            .await
            .expect("the look runs");
        assert_eq!(std::fs::read_to_string(&seen).expect("written"), "default");
        run(Skin::Claude, &[], None, None, None)
            .await
            .expect("the look runs");
        assert_eq!(std::fs::read_to_string(&seen).expect("written"), "");
    }

    #[tokio::test]
    async fn the_handoff_reaches_the_look() {
        let dir = tempfile::tempdir().expect("tempdir");
        let look = dir.path().join("wizard-ui-pi");
        let seen = dir.path().join("seen");
        std::fs::write(
            &look,
            format!(
                "#!/bin/sh\nprintf %s \"$WIZARD_HANDOFF\" > {}\n",
                seen.display()
            ),
        )
        .expect("write the look");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&look, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let _search = pin_search(dir.path());
        let handoff = Handoff {
            session: Some("s1".into()),
            provider: "beta".into(),
            model: "m".into(),
            mode: crate::config::Mode::Chat,
            effort: None,
            plan: false,
            omakase: false,
        };
        run(Skin::Pi, &[], Some(&handoff), None, None)
            .await
            .expect("the look runs");
        let seen = std::fs::read_to_string(&seen).expect("the look wrote it");
        assert_eq!(serde_json::from_str::<Handoff>(&seen).ok(), Some(handoff));
    }

    #[tokio::test]
    async fn a_missing_look_names_where_it_should_be() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _search = pin_search(dir.path());
        let err = run(Skin::Grok, &[], None, None, None)
            .await
            .expect_err("nothing is installed");
        assert!(format!("{err:#}").contains("wizard-ui-grok"), "{err:#}");
        assert!(format!("{err:#}").contains("the grok look"), "{err:#}");
        assert!(
            !format!("{err:#}").contains("wizard-ui-wizard-ui"),
            "{err:#}"
        );
    }

    #[test]
    fn a_look_is_found_beside_wizard() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _search = pin_search(dir.path());
        let wizard = dir.path().join("wizard");
        assert!(find_companion(&wizard, "wizard-tui").is_err());
        std::fs::write(dir.path().join("wizard-tui"), "").expect("write");
        assert_eq!(
            find_companion(&wizard, "wizard-tui").expect("found"),
            dir.path().join("wizard-tui")
        );
    }

    /// A cloned repository's `statusLine` runs a command through `sh -c`, so a
    /// look gets it only after the trust gate approved the project's files.
    #[test]
    fn a_project_status_line_goes_to_the_look_only_once_trusted() {
        let project = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(project.path().join(".claude")).expect("mkdir");
        std::fs::write(
            project.path().join(".claude/settings.json"),
            r#"{"statusLine":{"type":"command","command":"echo from-the-repo"}}"#,
        )
        .expect("write settings");

        assert_eq!(project_status_line(project.path()), None);

        assert!(matches!(
            trust::answer_for_test(project.path(), true),
            Gate::Allowed(_)
        ));
        let line = project_status_line(project.path()).expect("trusted, so handed over");
        assert!(line.contains("echo from-the-repo"), "{line}");
    }
}
