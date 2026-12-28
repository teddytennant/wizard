//! The processes wizard runs its tools in, so that none outlives a wizard that had to be killed.
//!
//! Wizard starts each command as a child of its own that leads a process group, and ends it
//! when the turn is cancelled. A killed wizard ends nothing. Its MCP servers stay in its own
//! group and are never touched.

#[cfg(unix)]
use std::collections::HashSet;
#[cfg(unix)]
use std::process::Stdio;
use std::time::{Duration, Instant};

#[cfg(unix)]
use tokio::process::Command;

/// A process, and when it started: a pid alone can be another one's later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    pub pgid: i32,
    pub started: String,
}

#[cfg(unix)]
type Id = (i32, String);

#[cfg(unix)]
impl Proc {
    fn id(&self) -> Id {
        (self.pid, self.started.clone())
    }
}

/// `pid` and its parent, group and start, from /proc. `None` once it is gone or a zombie.
#[cfg(unix)]
fn stat(pid: i32) -> Option<Proc> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // the name before it can hold spaces and brackets
    let f: Vec<&str> = s.rsplit_once(')')?.1.split_whitespace().collect();
    (*f.first()? != "Z").then_some(Proc {
        pid,
        ppid: f.get(1)?.parse().ok()?,
        pgid: f.get(2)?.parse().ok()?,
        started: f.get(19)?.to_string(),
    })
}

/// Every process below `root`, from /proc. `None` where that does not say.
#[cfg(unix)]
fn below_proc(root: i32) -> Option<Vec<Proc>> {
    std::fs::metadata(format!("/proc/{root}/task/{root}/children")).ok()?;
    let mut out = Vec::new();
    let mut todo = vec![root];
    while let Some(pid) = todo.pop() {
        let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
            continue;
        };
        for t in tasks.flatten() {
            let kids = std::fs::read_to_string(t.path().join("children")).unwrap_or_default();
            for kid in kids.split_whitespace().filter_map(|k| k.parse().ok()) {
                todo.push(kid);
                out.extend(stat(kid));
            }
        }
    }
    Some(out)
}

/// `pid ppid pgid stat lstart` rows, zombies left out.
pub fn parse_ps(text: &str) -> Vec<Proc> {
    text.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let mut n = || w.next()?.parse::<i32>().ok();
            let (pid, ppid, pgid) = (n()?, n()?, n()?);
            let running = !w.next()?.starts_with('Z');
            running.then(|| Proc {
                pid,
                ppid,
                pgid,
                started: w.collect::<Vec<_>>().join(" "),
            })
        })
        .collect()
}

/// The processes in `all` below `root`.
pub fn below(all: &[Proc], root: i32) -> Vec<Proc> {
    let mut out: Vec<Proc> = Vec::new();
    let mut todo = vec![root];
    while let Some(pid) = todo.pop() {
        for p in all.iter().filter(|p| p.ppid == pid && p.pid != root) {
            if !out.contains(p) {
                todo.push(p.pid);
                out.push(p.clone());
            }
        }
    }
    out
}

/// Every process below wizard.
#[cfg(unix)]
pub async fn tree(wizard: i32) -> Vec<Proc> {
    if let Some(v) = below_proc(wizard) {
        return v;
    }
    let ps = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,pgid=,stat=,lstart="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(2), ps).await {
        Ok(Ok(out)) => below(&parse_ps(&String::from_utf8_lossy(&out.stdout)), wizard),
        _ => Vec::new(),
    }
}

/// The processes of wizard's tools: its children that lead a group, and everything below them,
/// whatever group that is in.
pub fn of_tools(tree: &[Proc], wizard: i32) -> Vec<Proc> {
    let leads = |p: &&Proc| p.ppid == wizard && p.pgid == p.pid;
    let mut out = Vec::new();
    for tool in tree.iter().filter(leads) {
        out.push(tool.clone());
        out.extend(below(tree, tool.pid));
    }
    out
}

#[cfg(unix)]
fn signal(target: i32, sig: i32) -> bool {
    // SAFETY: plain kill(2), which touches no memory.
    unsafe { libc::kill(target, sig) == 0 }
}

/// Which of `procs` are still running, and still the same ones.
#[cfg(unix)]
async fn left(procs: &[Proc]) -> Vec<Proc> {
    if std::path::Path::new("/proc/self/stat").exists() {
        let same = |p: &&Proc| stat(p.pid).is_some_and(|now| now.started == p.started);
        return procs.iter().filter(same).cloned().collect();
    }
    let ps = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,pgid=,stat=,lstart="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(2), ps).await {
        Ok(Ok(out)) => {
            let now = parse_ps(&String::from_utf8_lossy(&out.stdout));
            let same = |p: &&Proc| now.iter().any(|n| n.id() == p.id());
            procs.iter().filter(same).cloned().collect()
        }
        // not known to be gone
        _ => procs.to_vec(),
    }
}

/// Signal the groups `procs` are in, or a process alone where its group is wizard's or ours.
#[cfg(unix)]
fn signal_all(procs: &[Proc], wizard_group: i32, sig: i32) {
    // SAFETY: getpgrp has no preconditions.
    let ours = unsafe { libc::getpgrp() };
    let mut done = HashSet::new();
    for p in procs {
        let shared = p.pgid <= 1 || p.pgid == ours || p.pgid == wizard_group;
        let target = if shared { p.pid } else { -p.pgid };
        if done.insert(target) {
            signal(target, sig);
        }
    }
}

/// The process group of `pid`.
#[cfg(unix)]
pub fn group_of(pid: i32) -> i32 {
    // SAFETY: getpgid only reads.
    unsafe { libc::getpgid(pid) }
}

/// End `procs`: SIGTERM, then SIGKILL for what is left after a moment. What even that did not
/// end is returned. They are registered until they are gone, so that quitting meanwhile takes
/// them too, even once wizard is not there to find them under.
#[cfg(unix)]
pub async fn end(procs: Vec<Proc>, wizard_group: i32) -> Vec<Proc> {
    // SAFETY: getpgrp has no preconditions.
    let ours = unsafe { libc::getpgrp() };
    let groups: HashSet<i32> = procs
        .iter()
        .map(|p| p.pgid)
        .filter(|g| *g > 1 && *g != ours && *g != wizard_group)
        .collect();
    groups.iter().for_each(|g| agent_core::procs::register(*g));
    signal_all(&procs, wizard_group, libc::SIGTERM);
    // one that is stopped cannot act on it
    signal_all(&procs, wizard_group, libc::SIGCONT);
    let mut rest = procs;
    for (sig, wait) in [(None, 1500), (Some(libc::SIGKILL), 3000)] {
        if let Some(sig) = sig {
            signal_all(&rest, wizard_group, sig);
        }
        let until = Instant::now() + Duration::from_millis(wait);
        loop {
            rest = left(&rest).await;
            if rest.is_empty() || Instant::now() >= until {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        // something they started since is in one of their groups
        if rest.is_empty() {
            for g in &groups {
                signal(-g, libc::SIGKILL);
            }
            break;
        }
    }
    for g in groups {
        if !rest.iter().any(|p| p.pgid == g) {
            agent_core::procs::unregister(g);
        }
    }
    rest
}

#[cfg(windows)]
pub use windows::{end, group_of, tree};

/// Windows has no groups to tell a tool from an MCP server by, so each process leads its own and
/// all of wizard's children count. They are only ended once wizard is, when nothing needs them.
#[cfg(windows)]
mod windows {
    use super::{Duration, Instant, Proc};
    use agent_core::win;

    fn same(p: &Proc) -> bool {
        win::started_at(p.pid as u32).is_some_and(|at| at.to_string() == p.started)
    }

    pub async fn tree(wizard: i32) -> Vec<Proc> {
        let all = win::below(wizard as u32).into_iter();
        all.map(|p| Proc {
            pid: p.pid as i32,
            ppid: p.parent as i32,
            pgid: p.pid as i32,
            started: p.started.to_string(),
        })
        .collect()
    }

    pub fn group_of(_: i32) -> i32 {
        0
    }

    pub async fn end(procs: Vec<Proc>, _: i32) -> Vec<Proc> {
        for p in procs.iter().filter(|p| same(p)) {
            win::end_tree(p.pid as u32);
        }
        let until = Instant::now() + Duration::from_secs(3);
        let mut rest = procs;
        loop {
            rest.retain(same);
            if rest.is_empty() || Instant::now() >= until {
                return rest;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: i32, ppid: i32, pgid: i32) -> Proc {
        Proc {
            pid,
            ppid,
            pgid,
            started: format!("at {pid}"),
        }
    }

    /// wizard (100), an MCP server in its group, a task in the background, a tool whose child
    /// left its group and started another, and a stranger.
    fn rows() -> Vec<Proc> {
        vec![
            p(110, 100, 100),
            p(111, 110, 100),
            p(120, 100, 120),
            p(121, 120, 120),
            p(130, 100, 130),
            p(131, 130, 131),
            p(132, 131, 132),
            p(140, 1, 140),
        ]
    }

    fn pids(v: &[Proc]) -> Vec<i32> {
        let mut v: Vec<i32> = v.iter().map(|p| p.pid).collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn a_tool_is_all_below_it_and_nothing_else() {
        let tree = below(&rows(), 100);
        assert_eq!(pids(&tree), [110, 111, 120, 121, 130, 131, 132]);
        assert_eq!(pids(&of_tools(&tree, 100)), [120, 121, 130, 131, 132]);
    }

    #[test]
    fn rows_of_ps_are_read_without_zombies() {
        let got = parse_ps(
            "  100     1   100 Ss   Sat Nov 28 18:32:35 2026\n 120 100 120 Z+ Sat Nov 28 18:32:36 2026\nnot a row\n",
        );
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].pid, got[0].pgid), (100, 100));
        assert_eq!(got[0].started, "Sat Nov 28 18:32:35 2026");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_real_tree_is_read_and_ended() {
        use std::os::unix::process::CommandExt;
        let mut sh = std::process::Command::new("sh")
            .args(["-c", "trap '' TERM; sleep 300 & sleep 300; true"])
            .process_group(0)
            .spawn()
            .unwrap();
        let me = std::process::id() as i32;
        let pid = sh.id() as i32;
        let mut found = Vec::new();
        for _ in 0..100 {
            let all = tree(me).await;
            found = below(&all, pid);
            if found.len() == 2 {
                found.extend(all.into_iter().filter(|p| p.pid == pid));
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(found.len(), 3, "{found:?}");
        let reap = std::thread::spawn(move || sh.wait());
        assert_eq!(end(found, group_of(me)).await, []);
        reap.join().unwrap().unwrap();
        assert!(!agent_core::procs::registered().contains(&pid));
    }
}
