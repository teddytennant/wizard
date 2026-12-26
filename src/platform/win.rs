//! The Win32 calls behind this module's Windows arms: byte-range locks, the
//! process table, and owner-only ACLs. Nothing outside `platform` uses it.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_SUCCESS, FILETIME, HANDLE, INVALID_HANDLE_VALUE,
    LocalFree, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW, SetSecurityInfo,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, GetAce, GetSecurityDescriptorDacl,
    GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, UnlockFileEx,
};
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::IO::OVERLAPPED;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, INFINITE, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    TerminateProcess, WaitForSingleObject,
};

// ---------------------------------------------------------------------------
// Locks
// ---------------------------------------------------------------------------

/// The byte every lock is taken on, far past the end of any file. Windows
/// locks are mandatory: one over the contents would stop the holder's pid
/// from being read, and a session from being written through another handle.
fn lock_range() -> OVERLAPPED {
    // SAFETY: all zeroes is a valid OVERLAPPED.
    let mut at: OVERLAPPED = unsafe { std::mem::zeroed() };
    at.Anonymous.Anonymous.OffsetHigh = 0x4000_0000;
    at
}

/// Replace whatever lock this handle holds with a shared or an exclusive one.
/// `false` when another handle is in the way; this one then holds nothing.
pub fn lock(file: &std::fs::File, exclusive: bool, wait: bool) -> bool {
    let handle = file.as_raw_handle() as HANDLE;
    let mut flags = 0;
    if exclusive {
        flags |= LOCKFILE_EXCLUSIVE_LOCK;
    }
    if !wait {
        flags |= LOCKFILE_FAIL_IMMEDIATELY;
    }
    // SAFETY: `file` outlives the calls and the ranges are locals. Unlocking
    // first because an exclusive lock conflicts with this handle's own shared
    // one, where `flock` would convert it.
    unsafe {
        UnlockFileEx(handle, 0, 1, 0, &mut lock_range());
        LockFileEx(handle, flags, 0, 1, 0, &mut lock_range()) != 0
    }
}

// ---------------------------------------------------------------------------
// Processes
// ---------------------------------------------------------------------------

fn open_process(pid: u32, access: u32) -> io::Result<OwnedHandle> {
    // SAFETY: takes no pointers; a non-null result is ours to close.
    unsafe {
        let handle = OpenProcess(access, 0, pid);
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(handle as _))
    }
}

/// Whether `pid` is running. One this user may not open is.
pub fn alive(pid: u32) -> bool {
    match open_process(pid, PROCESS_SYNCHRONIZE) {
        // An exited process stays openable while anyone holds a handle to it.
        // SAFETY: the handle is open for the call.
        Ok(process) => unsafe {
            WaitForSingleObject(process.as_raw_handle() as HANDLE, 0) == WAIT_TIMEOUT
        },
        Err(err) => err.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32),
    }
}

/// When `pid` started, in 100ns ticks.
fn started(pid: u32) -> Option<u64> {
    let process = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: the handle is open and every pointer is to a live local.
    let ok = unsafe {
        GetProcessTimes(
            process.as_raw_handle() as HANDLE,
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    (ok != 0).then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

/// Block until `pid` has exited. Returns at once when there is no such process,
/// or when it is one that started after this process did and has only been
/// given the pid.
pub fn wait_for_exit(pid: u32) {
    let Ok(process) = open_process(pid, PROCESS_SYNCHRONIZE) else {
        return;
    };
    let ours = started(std::process::id());
    if ours.zip(started(pid)).is_some_and(|(us, it)| it > us) {
        return;
    }
    // SAFETY: the handle is open for the call.
    unsafe { WaitForSingleObject(process.as_raw_handle() as HANDLE, INFINITE) };
}

/// A process and what it starts from now on, ended by Windows when the last
/// handle to this closes, which is what happens when Wizard is killed. Dropping
/// it lets them go on.
pub struct Job(OwnedHandle);

impl Job {
    pub fn of(pid: u32) -> io::Result<Self> {
        let process = open_process(pid, PROCESS_SET_QUOTA | PROCESS_TERMINATE)?;
        // SAFETY: no attributes and no name; the handle is owned from here on.
        let job = unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            Self(OwnedHandle::from_raw_handle(job.cast()))
        };
        job.limit(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        // SAFETY: both handles are open for the call.
        let ok =
            unsafe { AssignProcessToJobObject(job.handle(), process.as_raw_handle() as HANDLE) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    fn handle(&self) -> HANDLE {
        self.0.as_raw_handle() as HANDLE
    }

    fn limit(&self, flags: u32) -> io::Result<()> {
        // SAFETY: the limits are plain data, passed with their size.
        let ok = unsafe {
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = flags;
            SetInformationJobObject(
                self.handle(),
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                size_of_val(&limits) as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        let _ = self.limit(0);
    }
}

/// Block until reading `file` would not: a pipe has something in it or has been
/// closed. Anything but a pipe counts as ready.
///
/// A read that is waiting on a pipe holds up every other use of that pipe,
/// also by other processes that inherited it, and also just asking whether it
/// is a terminal. So whoever may wait long does it here, and not in the read.
pub fn wait_readable(file: &std::fs::File) {
    let handle = file.as_raw_handle() as HANDLE;
    loop {
        let mut waiting = 0;
        // SAFETY: the handle is open for the call, and only the count is asked
        // for.
        let ok = unsafe {
            PeekNamedPipe(
                handle,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut waiting,
                std::ptr::null_mut(),
            )
        };
        // It fails on what is not a pipe, and at the end of one.
        if ok == 0 || waiting > 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
}

/// End everything this process started, and what those started.
pub fn kill_children() {
    descendants(std::process::id())
        .into_iter()
        .for_each(terminate);
}

/// Every process and the pid that started it, which may be long gone.
fn parents() -> Vec<(u32, u32)> {
    let row = |entry: &PROCESSENTRY32W| (entry.th32ProcessID, entry.th32ParentProcessID);
    processes(row)
}

/// The file name of the program `pid` is running.
pub fn name_of(pid: u32) -> Option<String> {
    let row = |entry: &PROCESSENTRY32W| {
        let len = entry.szExeFile.iter().position(|c| *c == 0);
        let name = &entry.szExeFile[..len.unwrap_or(entry.szExeFile.len())];
        (entry.th32ProcessID == pid).then(|| String::from_utf16_lossy(name))
    };
    processes(row).into_iter().flatten().next()
}

fn processes<T>(row: impl Fn(&PROCESSENTRY32W) -> T) -> Vec<T> {
    let mut found = Vec::new();
    // SAFETY: the snapshot handle is checked and closed here, and `entry`
    // carries its own size as the API requires.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return found;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            found.push(row(&entry));
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    found
}

/// The processes below `root`, parents first. Pids are reused, so a child
/// older than its parent belongs to an earlier owner of that number.
fn descendants(root: u32) -> Vec<u32> {
    let parents = parents();
    let mut found = vec![root];
    let mut at = 0;
    while let Some(&parent) = found.get(at) {
        let since = started(parent);
        for &(pid, _) in parents.iter().filter(|(_, above)| *above == parent) {
            let older = matches!((since, started(pid)), (Some(up), Some(own)) if own < up);
            if pid != 0 && !older && !found.contains(&pid) {
                found.push(pid);
            }
        }
        at += 1;
    }
    found.split_off(1)
}

fn terminate(pid: u32) {
    if let Ok(process) = open_process(pid, PROCESS_TERMINATE) {
        // SAFETY: the handle is open for the call.
        unsafe { TerminateProcess(process.as_raw_handle() as HANDLE, 1) };
    }
}

/// Leave Ctrl-C to the other processes on this console. Children started
/// after this inherit it, so call it once there are no more to start.
pub fn ignore_ctrl_c() {
    // SAFETY: a null handler with TRUE is the documented way to ignore it.
    unsafe { SetConsoleCtrlHandler(None, 1) };
}

/// End `root` and everything below it. The root goes first so it cannot start
/// more, and a second look catches what was being started during the first.
pub fn kill_tree(root: u32) {
    if root == 0 || root == std::process::id() {
        return;
    }
    let below = descendants(root);
    terminate(root);
    below.into_iter().for_each(terminate);
    descendants(root).into_iter().for_each(terminate);
}

// ---------------------------------------------------------------------------
// Owner-only ACLs
// ---------------------------------------------------------------------------

/// Who may be named on a private file besides its user: SYSTEM and the
/// Administrators group, which can take any file anyway, and the two
/// placeholders for whoever owns it.
const TRUSTED: [&str; 4] = ["S-1-5-18", "S-1-5-32-544", "S-1-3-0", "S-1-3-4"];

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

fn check(code: u32) -> io::Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

/// `sid` as `S-1-…`.
///
/// # Safety
///
/// `sid` must point at a valid SID.
unsafe fn sid_string(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: the caller vouches for `sid`; the string is NUL-terminated and
    // freed once copied.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text as _);
        Ok(out)
    }
}

/// The SID this process runs as, looked up once.
fn user_sid() -> io::Result<&'static str> {
    static SID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(sid) = SID.get() {
        return Ok(sid);
    }
    let mut token: HANDLE = std::ptr::null_mut();
    // u64s, so the TOKEN_USER at the front is aligned
    let mut buffer = [0u64; 32];
    let mut len = 0;
    // SAFETY: the token is closed when `_token` drops, and the buffer is
    // larger than a TOKEN_USER with the longest SID.
    let sid = unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let _token = OwnedHandle::from_raw_handle(token as _);
        if GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut len,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        sid_string((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid)?
    };
    Ok(SID.get_or_init(|| sid))
}

/// Run `set` with the DACL `sddl` describes.
fn with_dacl(sddl: &str, set: impl FnOnce(*const ACL) -> u32) -> io::Result<()> {
    let sddl = wide(sddl.as_ref());
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let (mut present, mut defaulted) = (0, 0);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: `sddl` is NUL-terminated, and `dacl` points into `descriptor`,
    // which is freed only after `set` has used it.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let read = GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted);
        let done = if read == 0 {
            Err(io::Error::last_os_error())
        } else {
            check(set(dacl))
        };
        LocalFree(descriptor);
        done
    }
}

/// `inherit` is `OICI` for a directory, so what is created in it is private too.
fn private_sddl(inherit: &str) -> io::Result<String> {
    let user = user_sid()?;
    Ok(format!(
        "D:P(A;{inherit};FA;;;{user})(A;{inherit};FA;;;SY)(A;{inherit};FA;;;BA)"
    ))
}

const REPLACE_DACL: u32 = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;

fn set_by_name(path: &Path, sddl: &str) -> io::Result<()> {
    let name = wide(path.as_os_str());
    with_dacl(sddl, |dacl| {
        // SAFETY: `name` is NUL-terminated and `dacl` is live for the call.
        unsafe {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                REPLACE_DACL,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null(),
            )
        }
    })
}

/// Make `path` private to this user. One that already is stays as it is:
/// everything under a user profile inherits that, and rewriting a directory's
/// DACL walks the whole tree below it.
pub fn restrict(path: &Path) -> io::Result<()> {
    if is_private(path)? {
        return Ok(());
    }
    let inherit = if path.is_dir() { "OICI" } else { "" };
    set_by_name(path, &private_sddl(inherit)?)
}

/// [`restrict`] for an open file, whose handle needs `WRITE_DAC`.
pub fn restrict_open(file: &std::fs::File) -> io::Result<()> {
    with_dacl(&private_sddl("")?, |dacl| {
        // SAFETY: the handle and `dacl` are live for the call.
        unsafe {
            SetSecurityInfo(
                file.as_raw_handle() as HANDLE,
                SE_FILE_OBJECT,
                REPLACE_DACL,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null(),
            )
        }
    })
}

/// Let every local user read `path`.
#[cfg(test)]
pub fn expose(path: &Path) -> io::Result<()> {
    let user = user_sid()?;
    let inherit = if path.is_dir() { "OICI" } else { "" };
    set_by_name(
        path,
        &format!("D:P(A;{inherit};FA;;;{user})(A;{inherit};FRFX;;;WD)"),
    )
}

/// Whether nobody but this user (and [`TRUSTED`]) is let in to `path`.
pub fn is_private(path: &Path) -> io::Result<bool> {
    let user = user_sid()?;
    Ok(allowed(path)?.is_some_and(|sids| {
        sids.iter()
            .all(|sid| sid == user || TRUSTED.contains(&sid.as_str()))
    }))
}

/// The SIDs `path`'s DACL allows anything, or `None` when it has no DACL and
/// so allows everyone, as every file on FAT does.
pub fn allowed(path: &Path) -> io::Result<Option<Vec<String>>> {
    const ACCESS_ALLOWED: u8 = 0;
    const ACCESS_DENIED: u8 = 1;
    let name = wide(path.as_os_str());
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: `dacl` points into `descriptor`, freed at the end; `GetAce`
    // bounds-checks the index and hands back a pointer into it.
    unsafe {
        check(GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        ))?;
        let read = || {
            if dacl.is_null() {
                return Ok(None);
            }
            let mut sids = Vec::new();
            for index in 0..u32::from((*dacl).AceCount) {
                let mut ace = std::ptr::null_mut();
                if GetAce(dacl, index, &mut ace) == 0 {
                    return Err(io::Error::last_os_error());
                }
                let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
                match (*ace).Header.AceType {
                    ACCESS_ALLOWED => {
                        sids.push(sid_string((&raw mut (*ace).SidStart).cast())?);
                    }
                    ACCESS_DENIED => {}
                    // a conditional or object entry: laid out differently, so
                    // it counts as somebody unknown
                    other => sids.push(format!("ace type {other}")),
                }
            }
            Ok(Some(sids))
        };
        let sids = read();
        LocalFree(descriptor);
        sids
    }
}
