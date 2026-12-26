//! What the looks ask Windows for: the processes there are, ending them, and the local time.
//!
//! There are no process groups here. A "group" is a process with everything below it, and its
//! id is the pid of the first.

use std::ffi::c_void;

use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, TerminateProcess, WaitForSingleObject, INFINITE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};

/// A process, and when it started: a pid alone can be another one's later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    pub started: u64,
}

/// An open handle.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by whoever made this, and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

fn open(pid: u32, rights: u32) -> Option<Handle> {
    // SAFETY: takes no pointers.
    let h: *mut c_void = unsafe { OpenProcess(rights, 0, pid) };
    (!h.is_null()).then_some(Handle(h))
}

fn started(h: &Handle) -> Option<u64> {
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut made, mut a, mut b, mut c) = (zero, zero, zero, zero);
    // SAFETY: a valid handle, and four FILETIMEs to fill.
    let ok = unsafe { GetProcessTimes(h.0, &mut made, &mut a, &mut b, &mut c) } != 0;
    ok.then_some(u64::from(made.dwHighDateTime) << 32 | u64::from(made.dwLowDateTime))
}

fn running(h: &Handle) -> bool {
    // SAFETY: a valid handle that may be waited for.
    unsafe { WaitForSingleObject(h.0, 0) == WAIT_TIMEOUT }
}

/// When `pid` started, or `None` when it is not running.
pub fn started_at(pid: u32) -> Option<u64> {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE)?;
    running(&h).then(|| started(&h)).flatten()
}

/// Every process below `root`, parents before their children.
pub fn below(root: u32) -> Vec<Process> {
    let mut all: Vec<(u32, u32)> = Vec::new();
    // SAFETY: the snapshot is closed when dropped, and the entry says its own size.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let snapshot = Handle(snapshot);
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot.0, &mut entry);
        while more != 0 {
            all.push((entry.th32ProcessID, entry.th32ParentProcessID));
            more = Process32NextW(snapshot.0, &mut entry);
        }
    }
    let mut out: Vec<Process> = Vec::new();
    let mut todo: Vec<(u32, u64)> = started_at(root).map(|s| (root, s)).into_iter().collect();
    while let Some((parent, since)) = todo.pop() {
        for &(pid, _) in all.iter().filter(|(pid, p)| *p == parent && *pid != root) {
            // the pid of a parent that is gone can be a newer process's
            let Some(at) = started_at(pid).filter(|at| *at >= since) else {
                continue;
            };
            if !out.iter().any(|p| p.pid == pid) {
                out.push(Process {
                    pid,
                    parent,
                    started: at,
                });
                todo.push((pid, at));
            }
        }
    }
    out
}

/// End one process, if it is still the one that started then.
pub fn end(p: &Process) {
    let rights = PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION;
    if let Some(h) = open(p.pid, rights).filter(|h| started(h) == Some(p.started)) {
        // SAFETY: a valid handle that may be terminated.
        unsafe { TerminateProcess(h.0, 1) };
    }
}

/// End `pid` and everything below it.
pub fn end_tree(pid: u32) {
    let Some(started) = started_at(pid) else {
        return;
    };
    let kids = below(pid);
    // the first one goes first, so that it starts nothing more
    end(&Process {
        pid,
        parent: 0,
        started,
    });
    kids.iter().for_each(end);
}

/// Wait until `pid` is gone. At once when it is not there, or is a newer process than this one.
pub fn wait_for(pid: u32) {
    let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    let Some(h) = open(pid, rights) else {
        return;
    };
    let ours = started_at(std::process::id());
    if ours.zip(started(&h)).is_some_and(|(us, it)| it > us) {
        return;
    }
    // SAFETY: a valid handle that may be waited for.
    while unsafe { WaitForSingleObject(h.0, INFINITE) } != WAIT_OBJECT_0 {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// The hour (0 to 23) and minute now.
pub fn local_time() -> (u32, u32) {
    // SAFETY: a SYSTEMTIME is plain data, and GetLocalTime fills it.
    let now = unsafe {
        let mut now = std::mem::zeroed();
        GetLocalTime(&mut now);
        now
    };
    (u32::from(now.wHour), u32::from(now.wMinute))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn a_tree_is_found_and_ended() {
        let mut shell = std::process::Command::new("cmd")
            .args(["/c", "ping -n 60 127.0.0.1 >nul & rem"])
            .spawn()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        let mut kids = below(shell.id());
        while kids.is_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
            kids = below(shell.id());
        }
        assert!(!kids.is_empty());
        assert!(below(std::process::id())
            .iter()
            .any(|p| p.pid == shell.id()));
        end_tree(shell.id());
        shell.wait().unwrap();
        while kids.iter().any(|p| started_at(p.pid) == Some(p.started)) {
            assert!(Instant::now() < until, "a child survived");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_process_that_is_gone_is_not_waited_for() {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "exit"])
            .spawn()
            .unwrap();
        child.wait().unwrap();
        wait_for(child.id());
        assert_eq!(started_at(child.id()), None);
    }
}
