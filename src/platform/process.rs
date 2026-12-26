//! Process groups: spawning a child that owns one, and killing all of it.
//!
//! Every subprocess Wizard starts is really a *tree*. `sh -c` may fork the
//! command rather than exec it (dash does), `cargo test` forks rustc, build
//! scripts and the test binaries, and a background task can spawn whatever it
//! likes. Killing the child Wizard spawned therefore kills the least
//! interesting process in the tree, and leaves the rest running with the
//! output pipes still open, which would hang a timed-out tool call until the
//! orphan finished.
//!
//! Unix answers with a process group: the child is made its own group leader
//! at spawn, and `kill(-pgid)` then reaches everything it forked. Windows has
//! no process groups in this sense, but every process records the pid that
//! started it, dead or not, so the tree is walked from the leader down.
//! One is missed only when a process between it and the leader has exited.
//!
//! [`exec_replace`] is the other end of the same subject: not a child at all,
//! but this process becoming a different program.

use anyhow::Result;

/// Spawn configuration: put the child in a killable group of its own.
///
/// A trait rather than a free function so it composes into the builder chains
/// the call sites already have (`.stdin(..).own_process_group().spawn()`), and
/// so the blocking and async `Command` types get one spelling between them.
pub trait ProcessGroupExt {
    /// Make the child its own process-group leader (Unix), so a later
    /// [`kill_group`] or [`terminate_group`] on its pid reaches every process
    /// it forks. On Windows, a console of its own with no window: the child
    /// cannot read this terminal's keys or change its modes, and Ctrl-C here
    /// does not reach it.
    fn own_process_group(&mut self) -> &mut Self;
}

/// `CREATE_NO_WINDOW`
#[cfg(windows)]
const OWN_CONSOLE: u32 = 0x0800_0000;

impl ProcessGroupExt for std::process::Command {
    fn own_process_group(&mut self) -> &mut Self {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            self.creation_flags(OWN_CONSOLE);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // 0 means "a new group whose id is the child's pid", so the pid
            // the caller already holds is also the group to signal.
            self.process_group(0);
        }
        self
    }
}

impl ProcessGroupExt for tokio::process::Command {
    fn own_process_group(&mut self) -> &mut Self {
        #[cfg(unix)]
        self.process_group(0);
        #[cfg(windows)]
        self.creation_flags(OWN_CONSOLE);
        self
    }
}

/// Spawn configuration: have the kernel signal the child when this process
/// dies, however it dies (`kill -9`, `exit`, a panic that aborts).
///
/// Linux only, through `PR_SET_PDEATHSIG`. macOS has no equivalent, so there
/// this does nothing and the child has to notice for itself (see
/// [`exit_with_parent`], or stdin reaching EOF for a server that reads it).
///
/// The kernel ties the signal to the spawning thread, not the process, so only
/// spawn from a thread that lives as long as Wizard: the main runtime's
/// workers, never a side runtime's thread.
pub trait DieWithParentExt {
    /// `signal` is what the child receives, `libc::SIGKILL` for a server that
    /// has nothing to clean up and `libc::SIGTERM` for one that restores a
    /// terminal or removes files on the way out.
    fn die_with_parent(&mut self, signal: i32) -> &mut Self;
}

/// The `prctl` has to run in the child after the fork, so it is a `pre_exec`
/// hook, where only async-signal-safe calls are allowed. The parent check
/// closes the window in which the parent dies before the `prctl` lands: the
/// signal would never be sent for a death that already happened.
#[cfg(target_os = "linux")]
fn pdeathsig(signal: i32) -> impl FnMut() -> std::io::Result<()> {
    // SAFETY: `getpid` is a plain getter.
    let parent = unsafe { libc::getpid() };
    move || {
        // SAFETY: `prctl`, `getppid` and `kill` are async-signal-safe and
        // take no pointers.
        unsafe {
            libc::prctl(libc::PR_SET_PDEATHSIG, signal as libc::c_ulong, 0, 0, 0);
            if libc::getppid() != parent {
                libc::kill(libc::getpid(), signal);
            }
        }
        Ok(())
    }
}

impl DieWithParentExt for tokio::process::Command {
    fn die_with_parent(&mut self, signal: i32) -> &mut Self {
        #[cfg(target_os = "linux")]
        // SAFETY: the hook only makes the calls `pdeathsig` lists.
        unsafe {
            self.pre_exec(pdeathsig(signal))
        };
        #[cfg(not(target_os = "linux"))]
        let _ = signal;
        self
    }
}

impl DieWithParentExt for std::process::Command {
    fn die_with_parent(&mut self, signal: i32) -> &mut Self {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: the hook only makes the calls `pdeathsig` lists.
            unsafe { self.pre_exec(pdeathsig(signal)) };
        }
        #[cfg(not(target_os = "linux"))]
        let _ = signal;
        self
    }
}

/// Set in a child's environment by a parent that wants it to die with it:
/// the parent's pid.
pub const PARENT_ENV: &str = "WIZARD_PARENT_PID";

/// How often a child looks at who its parent is.
#[cfg(unix)]
const PARENT_POLL: std::time::Duration = std::time::Duration::from_millis(500);
/// How long a child gets to leave after it has been told, before it goes.
#[cfg(unix)]
const PARENT_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Child side of [`PARENT_ENV`]: when the parent that named itself there is
/// gone, send this process SIGTERM so it leaves the way it does for any
/// termination, and `_exit` if it has not left after a few seconds.
///
/// Where `PR_SET_PDEATHSIG` is missing (macOS), or when the thread that
/// spawned the child has exited (the kernel ties the signal to the thread, not
/// the process), this is what notices. A parent that has already died is
/// caught by the first look. Does nothing without [`PARENT_ENV`], which a
/// `wizard acp` started by an editor does not have.
///
/// The variable is removed so the processes this one starts do not inherit a
/// pid that is not their parent's. Call it before any thread starts.
pub fn exit_with_parent() {
    #[cfg(windows)]
    {
        let Some(raw) = std::env::var_os(PARENT_ENV) else {
            return;
        };
        // SAFETY: the caller runs this before spawning threads.
        unsafe { std::env::remove_var(PARENT_ENV) };
        let Some(parent) = raw.to_str().and_then(|raw| raw.parse::<u32>().ok()) else {
            return;
        };
        // There is no signal to leave by, so what this process runs is ended
        // here too.
        let _ = std::thread::Builder::new()
            .name("parent-watch".into())
            .spawn(move || {
                super::win::wait_for_exit(parent);
                kill_children();
                std::process::exit(143);
            });
    }
    #[cfg(unix)]
    {
        let Some(raw) = std::env::var_os(PARENT_ENV) else {
            return;
        };
        // SAFETY: the caller runs this before spawning threads.
        unsafe { std::env::remove_var(PARENT_ENV) };
        let Some(parent) = raw.to_str().and_then(|raw| raw.parse::<libc::pid_t>().ok()) else {
            return;
        };
        let orphaned = move || {
            // SAFETY: a plain getter.
            unsafe { libc::getppid() != parent }
        };
        let leave = || {
            // SAFETY: `raise` and `_exit` take no pointers.
            unsafe { libc::raise(libc::SIGTERM) };
            std::thread::sleep(PARENT_GRACE);
            unsafe { libc::_exit(128 + libc::SIGTERM) };
        };
        if orphaned() {
            leave();
        }
        let _ = std::thread::Builder::new()
            .name("parent-watch".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(PARENT_POLL);
                    if orphaned() {
                        leave();
                    }
                }
            });
    }
}

/// Kill the group led by `leader` once the process `parent` is gone, from a
/// small shell of its own that outlives us.
///
/// What [`DieWithParentExt`] does not cover: it signals only the child, and
/// not at all on macOS, so a helper the child started is left running. A
/// `kill -9` of this process runs no destructor, so nothing else would ever
/// signal it. The shell looks once a second, stops by itself when the group
/// has ended first, and never signals a group it has not seen go with its
/// parent.
pub fn reap_group_with(parent: u32, leader: u32) -> Option<std::process::Child> {
    #[cfg(unix)]
    {
        const SCRIPT: &str = "while kill -s 0 \"$1\" 2>/dev/null && kill -s 0 -- \"-$2\" 2>/dev/null; do sleep 1; done; kill -s 0 \"$1\" 2>/dev/null || kill -s KILL -- \"-$2\" 2>/dev/null";
        std::process::Command::new("sh")
            .args(["-c", SCRIPT, "sh", &parent.to_string(), &leader.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .own_process_group()
            .spawn()
            .ok()
    }
    #[cfg(not(unix))]
    {
        let _ = (parent, leader);
        None
    }
}

/// [`reap_group_with`] this process, for as long as this is held. Drop it once
/// the command has ended or been killed: what it leaves running from then on
/// is not this process's to signal.
#[cfg(not(windows))]
pub struct Reaper(Option<std::process::Child>);

/// The same through a job that Windows ends when this process is gone.
#[cfg(windows)]
pub struct Reaper(#[allow(dead_code)] Option<super::win::Job>);

impl Reaper {
    pub fn watch(leader: Option<u32>) -> Self {
        #[cfg(windows)]
        return Self(leader.and_then(|leader| super::win::Job::of(leader).ok()));
        #[cfg(not(windows))]
        Self(leader.and_then(|leader| reap_group_with(std::process::id(), leader)))
    }
}

#[cfg(not(windows))]
impl Drop for Reaper {
    fn drop(&mut self) {
        if let Some(mut shell) = self.0.take() {
            kill_group(shell.id());
            let _ = shell.wait();
        }
    }
}

/// SIGKILL every process in the group led by `leader`.
///
/// `leader` is the pid of a child spawned with [`ProcessGroupExt::own_process_group`];
/// without that, the signal goes to whatever group the child inherited, which
/// on Unix is Wizard's own. Callers still reap the child themselves (tokio's
/// `Child::kill`, or a `wait`): this only delivers the signal.
///
/// A pid that is already gone fails with ESRCH, which is not an error worth
/// reporting; the caller's goal was for it to be gone.
pub fn kill_group(leader: u32) {
    #[cfg(unix)]
    {
        // SAFETY: `kill` is async-signal-safe and borrows nothing from us; the
        // only failure modes are ESRCH (already dead) and EPERM (not ours),
        // neither of which the caller can act on.
        unsafe { libc::kill(-(leader as i32), libc::SIGKILL) };
    }
    #[cfg(not(unix))]
    super::win::kill_tree(leader);
}

/// SIGKILL the group led by `leader` and every process below it, one that left the group
/// (`setsid`, a shell with job control) included. For a command somebody stopped: one that
/// ended by itself may leave a service behind on purpose.
pub fn kill_tree(leader: u32) {
    #[cfg(unix)]
    {
        // Stopped, the group cannot start more while the rest is looked for.
        // SAFETY: as in `kill_group`.
        unsafe { libc::kill(-(leader as i32), libc::SIGSTOP) };
        let below = descendants(leader);
        kill_group(leader);
        for pid in below {
            // SAFETY: as in `kill_group`. One that leads a group takes it along.
            unsafe {
                if libc::getpgid(pid) == pid {
                    libc::kill(-pid, libc::SIGKILL);
                }
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    kill_group(leader);
}

/// The processes below `root`, parents first.
#[cfg(unix)]
fn descendants(root: u32) -> Vec<i32> {
    let parents = parents();
    let mut found = vec![root as i32];
    let mut at = 0;
    while let Some(&parent) = found.get(at) {
        found.extend(parents.iter().filter(|p| p.1 == parent).map(|p| p.0));
        at += 1;
    }
    found.split_off(1)
}

/// Every process and its parent.
#[cfg(target_os = "linux")]
fn parents() -> Vec<(i32, i32)> {
    let parent = |pid: i32| -> Option<i32> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // the name in brackets can hold spaces and brackets
        stat.rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    };
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter_map(|pid| Some((pid, parent(pid)?)))
        .collect()
}

/// Every process and its parent.
#[cfg(all(unix, not(target_os = "linux")))]
fn parents() -> Vec<(i32, i32)> {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=,ppid="])
        .stdin(std::process::Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().map(|field| field.parse().ok());
            Some((fields.next()??, fields.next()??))
        })
        .collect()
}

/// SIGTERM the group led by `leader`, falling back to the single process when
/// there is no such group.
///
/// The polite half of the pair, for things a user asked to stop (a dispatched
/// background session) rather than things that ran out of time. The fallback
/// matters because the pid may belong to a process that was never made a group
/// leader, in which case `kill(-pid)` fails with ESRCH and nothing is
/// signalled at all.
///
/// Windows has no polite half for a process without a window: this ends it.
pub fn terminate_group(leader: u32) {
    #[cfg(unix)]
    {
        // SAFETY: as in `kill_group`.
        unsafe {
            if libc::kill(-(leader as i32), libc::SIGTERM) != 0 {
                libc::kill(leader as i32, libc::SIGTERM);
            }
        }
    }
    #[cfg(not(unix))]
    super::win::kill_tree(leader);
}

/// Whether a process with this pid exists.
pub fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 delivers nothing; it only checks that the pid
        // exists. EPERM means it exists and belongs to someone else.
        let rc = unsafe { libc::kill(pid, 0) };
        rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    super::win::alive(pid)
}

/// End everything this process started, and what those started.
#[cfg(windows)]
pub fn kill_children() {
    super::win::kill_children()
}

/// The file name of the program `pid` is running.
#[cfg(windows)]
pub fn name_of(pid: u32) -> Option<String> {
    super::win::name_of(pid)
}

/// Whether this process is in the foreground process group of its controlling
/// terminal, i.e. whether it is the thing the keyboard is currently talking to.
///
/// The question behind "may I park a thread on stdin and ask the user
/// something?". `isatty` is not enough on its own: a backgrounded job still
/// has a terminal on fd 0, and reading from it earns a `SIGTTIN` that stops
/// the process, so a trust prompt would hang a job the user had deliberately
/// pushed into the background rather than asking them anything.
///
/// `true` where the platform has no such notion, which is the answer that
/// leaves the caller's other checks (a declared console, a terminal on both
/// ends) in charge. Windows has no process groups in this sense; the nearest
/// question there is whether this process owns the console, and until that is
/// written this must not be the thing that refuses.
pub fn in_foreground() -> bool {
    #[cfg(unix)]
    {
        // SAFETY: both are plain getters on the calling process; neither takes
        // a pointer nor mutates any state.
        let (foreground, ours) = unsafe { (libc::tcgetpgrp(libc::STDIN_FILENO), libc::getpgrp()) };
        // `tcgetpgrp` returns -1 with ENOTTY when fd 0 is not a terminal at
        // all, which is not this function's question: the caller's `isatty`
        // check has already answered it.
        foreground >= 0 && foreground == ours
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Become `binary`: replace this process's image, keeping its pid, its open
/// descriptors and its controlling terminal.
///
/// Deep evolve ends here. It has just installed a rebuilt wizard over the one
/// that is running, and the user is sitting in front of a TUI that has to come
/// back as the new build. Spawning a child and exiting would work on paper and
/// not in practice: the shell that started Wizard would see the parent exit
/// and print a prompt over the child's screen, `Ctrl-C` would go to the wrong
/// process, and a wrapper that waits on Wizard's pid (a supervisor, `time`, a
/// CI step) would be told the run finished. `exec` has none of those problems
/// because there is no second process.
///
/// Returns only on failure, which is why the success type is uninhabited: a
/// caller cannot accidentally write code after this that it expects to run.
///
/// Windows has no `exec`; see [`become_command`] for what stands in.
pub fn exec_replace(binary: &std::path::Path) -> Result<std::convert::Infallible> {
    let err = become_command(std::process::Command::new(binary));
    Err(anyhow::Error::new(err)
        .context(format!("failed to exec-replace with {}", binary.display())))
}

/// Become `command`, returning only the reason it could not start.
///
/// Windows has no `exec`, so there this process stays behind as a shell for the
/// new one: it waits, deaf to Ctrl-C, and exits with the same code. Whoever
/// waits on it is told the run ended when it did.
pub fn become_command(mut command: std::process::Command) -> std::io::Error {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // `exec` replaces the image on success, so anything it returns is the
        // failure: a binary that is not executable, the wrong architecture, a
        // missing interpreter.
        let err = command.exec();
        restore_sigpipe_ignore();
        err
    }
    #[cfg(not(unix))]
    match command.spawn() {
        Ok(mut child) => {
            super::win::ignore_ctrl_c();
            let code = child.wait().ok().and_then(|status| status.code());
            std::process::exit(code.unwrap_or(1))
        }
        Err(err) => err,
    }
}

/// Put `SIGPIPE` back to `SIG_IGN` after an exec that did not happen.
///
/// [`exec_replace`] does not fork. The standard library ignores `SIGPIPE` at
/// startup, and then restores the default disposition immediately before
/// `execvp` so the new program does not inherit that oddity. For `spawn` that
/// restore happens in the forked child and nothing here notices; for `exec`
/// there is no child, so it happens in *this* process. On success the image is
/// gone and it is exactly right. On failure the call returns, and without this
/// the process keeps running with `SIGPIPE` defaulted.
///
/// The consequence is not theoretical and not confined to the failure being
/// reported. From that point on, any write to a pipe whose reader has gone
/// kills the process outright instead of returning `EPIPE`, the behaviour
/// [`crate::headless::output`] relies on to survive `wizard ... | head`. It reached CI
/// as a suite that died mid-run with signal 13, in a different place each
/// time, because which test wrote to a closed pipe first depends on how the
/// harness scheduled them.
///
/// Deep evolve is the caller that matters: it exec-replaces into a newly built
/// binary, and the whole point of the error path is that a failed swap leaves
/// a *working* agent behind.
#[cfg(unix)]
fn restore_sigpipe_ignore() {
    // SAFETY: `signal` with `SIG_IGN` installs no handler, so there is no
    // async-signal-safety obligation on a callback, and it borrows nothing.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_child_configured_this_way_leads_a_group_of_its_own() {
        // The property the kill side depends on: the child's pid *is* a group
        // id. Without it, `kill(-pid)` has nothing to signal (and the caller's
        // pid belongs to Wizard's own group, which is the accident this
        // prevents).
        let mut child = crate::platform::shell::command("sleep 1")
            .own_process_group()
            .spawn()
            .expect("spawn");
        let pid = child.id();
        let group = unsafe { libc::getpgid(pid as i32) };
        assert_eq!(group, pid as i32, "the child must lead its own group");

        // A child spawned without it inherits ours, which is why the call is
        // not optional at the sites that later kill by group.
        let mut plain = crate::platform::shell::command("sleep 1")
            .spawn()
            .expect("spawn");
        let inherited = unsafe { libc::getpgid(plain.id() as i32) };
        assert_eq!(inherited, unsafe { libc::getpgid(0) });

        kill_group(pid);
        let _ = child.wait();
        let _ = plain.kill();
        let _ = plain.wait();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_group_kill_reaches_a_grandchild_the_shell_forked() {
        use std::process::Stdio;
        use std::time::Duration;

        // The failure this guards: `sh -c` forks the real command, so killing
        // the shell alone leaves the grandchild running and holding the output
        // pipes open. The grandchild here writes a marker file one second in;
        // the assertion happens well after that, so a survivor is visible.
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("survived");
        let script = format!("( sleep 1; : > '{}' ) & wait", marker.display());

        let mut command = crate::platform::shell::tokio_command(&script);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .own_process_group();
        let mut child = command.spawn().expect("spawn");
        let pid = child.id().expect("the child has a pid");

        // Let the shell get as far as forking the subshell.
        tokio::time::sleep(Duration::from_millis(300)).await;
        kill_group(pid);
        let _ = child.kill().await;

        tokio::time::sleep(Duration::from_millis(1_500)).await;
        assert!(
            !marker.exists(),
            "the grandchild outlived the group kill and wrote {}",
            marker.display()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_tree_kill_reaches_what_left_the_group() {
        use std::os::unix::process::CommandExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("pid");
        // job control gives the `sleep` a group of its own; dash has none without a terminal
        let script = format!("set -m; sleep 300 & echo $! > '{}'; wait", file.display());
        let mut shell = std::process::Command::new("bash")
            .args(["-c", &script])
            .process_group(0)
            .spawn()
            .expect("spawn");
        let left = (0..500)
            .find_map(|_| {
                std::thread::sleep(std::time::Duration::from_millis(10));
                std::fs::read_to_string(&file)
                    .ok()?
                    .trim()
                    .parse::<i32>()
                    .ok()
            })
            .expect("the sleep starts");
        assert_eq!(unsafe { libc::getpgid(left) }, left);
        kill_tree(shell.id());
        let _ = shell.wait();
        assert!(wait_until_ended(left, std::time::Duration::from_secs(5)));
    }

    /// Gone, or a zombie nobody has reaped.
    #[cfg(unix)]
    fn ended(pid: i32) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat
                .rsplit(") ")
                .next()
                .is_some_and(|rest| rest.starts_with('Z')),
            // No /proc (macOS): ask ps. A zombie still answers `kill(pid, 0)`.
            Err(_) => std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .map(|out| {
                    let stat = String::from_utf8_lossy(&out.stdout);
                    let stat = stat.trim();
                    stat.is_empty() || stat.starts_with('Z')
                })
                .unwrap_or(false),
        }
    }

    #[cfg(unix)]
    fn wait_until_ended(pid: i32, within: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + within;
        while std::time::Instant::now() < deadline {
            if ended(pid) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        ended(pid)
    }

    #[cfg(unix)]
    #[test]
    fn a_watcher_kills_the_group_once_its_parent_is_gone() {
        // `parent` stands in for Wizard and dies by itself after a second.
        let mut parent = std::process::Command::new("sleep")
            .arg("1")
            .spawn()
            .unwrap();
        let mut server = std::process::Command::new("sleep")
            .arg("300")
            .own_process_group()
            .spawn()
            .unwrap();
        reap_group_with(parent.id(), server.id());
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            !ended(server.id() as i32),
            "killed before its parent was gone"
        );
        let _ = parent.wait();
        let gone = wait_until_ended(server.id() as i32, std::time::Duration::from_secs(5));
        let _ = server.kill();
        let _ = server.wait();
        assert!(gone, "the group outlived its parent");
    }

    #[cfg(unix)]
    #[test]
    fn a_watcher_leaves_a_group_alone_while_its_parent_lives() {
        let mut server = std::process::Command::new("sleep")
            .arg("300")
            .own_process_group()
            .spawn()
            .unwrap();
        // Our own pid is alive for the whole test.
        reap_group_with(std::process::id(), server.id());
        std::thread::sleep(std::time::Duration::from_millis(2_500));
        let alive = !ended(server.id() as i32);
        kill_group(server.id());
        let _ = server.wait();
        assert!(alive, "the watcher killed a group whose parent was alive");
    }

    /// The child half of [`exit_with_parent_ends_a_child_whose_parent_was_killed`]:
    /// asks to die with the parent named in the environment, then waits to be
    /// told. Inert unless that test starts it.
    #[cfg(unix)]
    #[test]
    fn exit_with_parent_probe() {
        if std::env::var_os("WIZARD_EXIT_PROBE").is_none() {
            return;
        }
        exit_with_parent();
        std::thread::sleep(std::time::Duration::from_secs(120));
    }

    #[cfg(unix)]
    #[test]
    fn exit_with_parent_ends_a_child_whose_parent_was_killed() {
        use std::io::{BufRead, BufReader};

        // `sh` is the parent: it names its own pid and starts the probe, which
        // prints nothing the test needs, so the shell reports the probe's pid.
        let mut parent = std::process::Command::new("sh")
            .args([
                "-c",
                r#"WIZARD_PARENT_PID=$$ WIZARD_EXIT_PROBE=1 "$0" exit_with_parent_probe --nocapture >/dev/null 2>&1 & echo $!; wait"#,
            ])
            .arg(std::env::current_exe().unwrap())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(parent.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let probe: i32 = line
            .trim()
            .parse()
            .expect("the shell prints the probe's pid");
        std::thread::sleep(std::time::Duration::from_millis(800));
        assert!(!ended(probe), "the probe left while its parent was alive");
        // No destructor, no signal handler: what `kill -9` does.
        parent.kill().unwrap();
        let _ = parent.wait();
        let gone = wait_until_ended(probe, std::time::Duration::from_secs(10));
        unsafe { libc::kill(probe, libc::SIGKILL) };
        assert!(gone, "the probe outlived its parent");
    }

    /// Environment variable naming the script the child half of
    /// [`exec_replace_becomes_the_named_binary_in_the_same_process`] should
    /// become. Inert unless the parent sets it, because this "test" ends by
    /// replacing the process running it, which would take the whole suite with
    /// it.
    #[cfg(unix)]
    const EXEC_PROBE_ENV: &str = "WIZARD_PLATFORM_EXEC_PROBE";

    #[cfg(unix)]
    #[test]
    fn exec_probe() {
        let Some(script) = std::env::var_os(EXEC_PROBE_ENV) else {
            return;
        };
        // Printed *before* the exec and read by the parent afterwards: same
        // stream, same process, which is the whole claim.
        println!("exec-probe pid={}", std::process::id());
        let err = exec_replace(std::path::Path::new(&script))
            .expect_err("exec_replace returns only on failure");
        panic!("the exec did not happen: {err:#}");
    }

    #[cfg(unix)]
    #[test]
    fn exec_replace_becomes_the_named_binary_in_the_same_process() {
        // A spawn-and-exit would also "run the new binary", and would break
        // every wrapper watching Wizard's pid. What distinguishes the two is
        // that after an exec the pid, the exit status and the open stdout all
        // still belong to the process the parent started, so the assertions
        // are on exactly those three.
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("replacement");
        std::fs::write(
            &script,
            format!(
                "{}\necho exec-probe replaced\nexit 7\n",
                crate::platform::shell::shebang()
            ),
        )
        .expect("write the replacement");
        crate::platform::exe_swap::set_executable(&script).expect("chmod");

        let exe = std::env::current_exe().expect("test binary path");
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "platform::process::tests::exec_probe",
                "--nocapture",
            ])
            .env(EXEC_PROBE_ENV, &script)
            .output()
            .expect("run the exec probe");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();

        assert_eq!(
            output.status.code(),
            Some(7),
            "the replacement's exit status must be the process's:\n{stdout}"
        );
        assert!(
            stdout.contains("exec-probe pid="),
            "the pre-exec line is missing, so nothing below is evidence:\n{stdout}"
        );
        assert!(
            stdout.contains("exec-probe replaced"),
            "the replacement never ran on the inherited stdout:\n{stdout}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn exec_replace_reports_a_binary_it_could_not_become() {
        // The only way this returns at all. The message has to name the path,
        // because the caller (deep evolve) has just installed that file and
        // the user's next question is which one failed.
        let dir = tempfile::tempdir().expect("tempdir");
        let absent = dir.path().join("never-built");
        let err = exec_replace(&absent).expect_err("a missing binary cannot be exec'd");
        assert!(
            format!("{err:#}").contains(&absent.display().to_string()),
            "got: {err:#}"
        );
    }

    /// The failure path must not leave the process a different one than it
    /// found. `exec` resets `SIGPIPE` to the default in this very process
    /// before `execvp`, and when the exec does not happen that reset stands:
    /// the next write to a closed pipe kills a process that was supposed to
    /// get `EPIPE`. This ran as a suite dying with signal 13 somewhere else
    /// entirely, so the assertion belongs next to the call that caused it.
    #[cfg(unix)]
    #[test]
    fn a_failed_exec_leaves_sigpipe_ignored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let absent = dir.path().join("never-built");
        exec_replace(&absent).expect_err("a missing binary cannot be exec'd");

        // Read the disposition without disturbing it: a null `act` queries.
        let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: a null action pointer only reads, and `current` is a valid
        // writable `sigaction` for the duration of the call.
        let rc = unsafe { libc::sigaction(libc::SIGPIPE, std::ptr::null(), &mut current) };
        assert_eq!(rc, 0, "querying the SIGPIPE disposition failed");
        assert_eq!(
            current.sa_sigaction,
            libc::SIG_IGN,
            "a failed exec left SIGPIPE defaulted, so a closed pipe now kills the process"
        );
    }

    #[cfg(unix)]
    #[test]
    fn signalling_a_pid_that_is_not_a_group_leader_still_reaches_it() {
        use std::time::{Duration, Instant};

        // `terminate_group`'s fallback: a child that was never made a leader
        // has no group of its own, so `kill(-pid)` fails and the bare pid is
        // the only thing that works. Without the fallback this child would run
        // for its full sleep.
        let mut child = crate::platform::shell::command("sleep 30")
            .spawn()
            .expect("spawn");
        let started = Instant::now();
        terminate_group(child.id());
        let status = child.wait().expect("wait");
        assert!(!status.success(), "the child should have been signalled");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the signal never reached the child"
        );
    }
}
