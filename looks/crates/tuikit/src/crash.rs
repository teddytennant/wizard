//! A crash (SIGSEGV, SIGBUS, SIGILL, SIGFPE, SIGABRT) gives the terminal back and takes the
//! backend's processes with it, then ends the process as it would have.
//!
//! It runs inside the signal, with the program in any state: nothing here allocates, waits
//! for a lock, or calls what is not safe in a signal handler.

use std::io::{self, Write};
use std::os::raw::{c_int, c_void};
use std::sync::OnceLock;

const SIGNALS: [c_int; 5] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGABRT,
];

/// The terminal as it was before raw mode.
static COOKED: OnceLock<libc::termios> = OnceLock::new();
/// What handled each signal before (Rust has one, for stack overflows).
static BEFORE: OnceLock<[libc::sigaction; SIGNALS.len()]> = OnceLock::new();

/// Remember the terminal's modes. Call it before raw mode.
pub fn remember() {
    // SAFETY: a termios is plain data, and tcgetattr only writes to the one it is given.
    unsafe {
        let mut now: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(0, &mut now) == 0 {
            let _ = COOKED.set(now);
        }
    }
}

/// A fixed buffer that goes to stdout in one write.
struct Raw {
    buf: [u8; 512],
    len: usize,
}

impl Write for Raw {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = b.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&b[..n]);
        self.len += n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Finds the process groups below this process, as `agent_core::procs::descendant_groups`
/// does, without allocating: wizard runs each tool in a group of its own, and once wizard is
/// gone nothing leads to them.
#[cfg(target_os = "linux")]
mod below {
    use std::io::Write;
    use std::os::raw::c_int;

    const MOST: usize = 512;

    /// All the space there is. A signal's stack has room for little.
    pub struct Space {
        pids: [i32; MOST],
        groups: [i32; MOST],
        names: [u64; 256],
        text: [u8; 2048],
    }

    impl Space {
        pub const fn new() -> Space {
            Space {
                pids: [0; MOST],
                groups: [0; MOST],
                names: [0; 256],
                text: [0; 2048],
            }
        }
    }

    /// A path in a fixed buffer, with the zero at its end, or `None` when it does not fit.
    fn path(parts: std::fmt::Arguments) -> Option<[u8; 64]> {
        let mut buf = [0u8; 64];
        let mut rest = &mut buf[..63];
        rest.write_fmt(parts).ok()?;
        Some(buf)
    }

    /// Open `parts`, or -1.
    fn open(parts: std::fmt::Arguments, flags: c_int) -> c_int {
        match path(parts) {
            // SAFETY: the buffer ends with a zero, as its last byte is never written.
            Some(p) => unsafe { libc::open(p.as_ptr().cast(), flags | libc::O_CLOEXEC) },
            None => -1,
        }
    }

    /// Calls `each` with every number in `text`, which ends at something that is not a digit.
    /// Returns where a number that goes on past the end began.
    fn numbers(text: &[u8], mut each: impl FnMut(i32)) -> usize {
        let (mut n, mut from) = (0i32, None);
        for (i, b) in text.iter().enumerate() {
            if b.is_ascii_digit() {
                from = from.or(Some(i));
                n = n.wrapping_mul(10).wrapping_add(i32::from(b - b'0'));
            } else if from.take().is_some() {
                each(std::mem::take(&mut n));
            }
        }
        from.unwrap_or(text.len())
    }

    /// SIGKILL every group below this process but its own.
    pub fn kill(space: &mut Space) {
        let Space {
            pids,
            groups,
            names,
            text,
        } = space;
        // SAFETY: all of these are system calls, given buffers with their lengths, and
        // descriptors that were opened here. A number from /proc is only read about, or is
        // the group of a process below this one.
        unsafe {
            let ours = libc::getpgrp();
            pids[0] = libc::getpid();
            let (mut next, mut found, mut kept) = (0, 1, 0);
            while next < found {
                let pid = pids[next];
                next += 1;
                let dir = open(format_args!("/proc/{pid}/task"), libc::O_DIRECTORY);
                if dir < 0 {
                    continue;
                }
                loop {
                    let size = std::mem::size_of_val(names);
                    let n = libc::syscall(libc::SYS_getdents64, dir, names.as_mut_ptr(), size);
                    if n <= 0 {
                        break;
                    }
                    let entries =
                        std::slice::from_raw_parts(names.as_ptr().cast::<u8>(), n as usize);
                    let mut at = 0;
                    // inode 8, offset 8, length 2, type 1, then the name and a zero
                    while at + 19 < entries.len() {
                        let len = u16::from_ne_bytes([entries[at + 16], entries[at + 17]]) as usize;
                        if len < 20 || at + len > entries.len() {
                            break;
                        }
                        let mut task = 0;
                        numbers(&entries[at + 19..at + len], |t| task = t);
                        at += len;
                        if task <= 0 {
                            continue;
                        }
                        let list = format_args!("/proc/{pid}/task/{task}/children");
                        let file = open(list, libc::O_RDONLY);
                        if file < 0 {
                            continue;
                        }
                        let mut held = 0;
                        loop {
                            let room = text.len() - held;
                            let n = libc::read(file, text[held..].as_mut_ptr().cast(), room);
                            if n <= 0 {
                                break;
                            }
                            let end = held + n as usize;
                            let rest = numbers(&text[..end], |child| {
                                if found < MOST {
                                    pids[found] = child;
                                    found += 1;
                                }
                            });
                            text.copy_within(rest..end, 0);
                            held = end - rest;
                        }
                        libc::close(file);
                    }
                }
                libc::close(dir);
            }
            // all are found before any is ended: what it started would be out of reach
            for pid in &pids[1..found] {
                let group = libc::getpgid(*pid);
                if group > 1 && group != ours && !groups[..kept].contains(&group) {
                    groups[kept] = group;
                    kept += 1;
                }
            }
            for group in &groups[..kept] {
                libc::kill(-group, libc::SIGKILL);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::process::CommandExt;
        use std::process::Command;

        #[test]
        fn numbers_are_whole_even_when_a_read_ends_in_one() {
            let mut got = Vec::new();
            assert_eq!(numbers(b"12 345 67", |n| got.push(n)), 7);
            assert_eq!(numbers(b"678 ", |n| got.push(n)), 4);
            assert_eq!(numbers(b"1234\0\0\0", |n| got.push(n)), 7);
            assert_eq!(numbers(b"", |n| got.push(n)), 0);
            assert_eq!(got, [12, 345, 678, 1234]);
        }

        /// Run by the test below, in a process of its own: everything under it is killed.
        #[test]
        #[ignore]
        fn kills_what_is_below() {
            // in a group of its own, under a shell that has one too, started by a thread
            let start = || {
                Command::new("sh")
                    .args(["-c", "setsid sleep 20 >/dev/null & echo $!; wait"])
                    .process_group(0)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            };
            let mut child = std::thread::spawn(start).join().unwrap();
            let mut line = String::new();
            let out = child.stdout.take().unwrap();
            std::io::BufRead::read_line(&mut std::io::BufReader::new(out), &mut line).unwrap();
            let sleep: i32 = line.trim().parse().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            // SAFETY: signal 0 only asks whether the process is there.
            assert_eq!(unsafe { libc::kill(sleep, 0) }, 0);
            kill(&mut Space::new());
            let _ = child.wait();
            let stat = || std::fs::read_to_string(format!("/proc/{sleep}/stat"));
            for _ in 0..40 {
                // gone, or dead and waiting for its new parent to notice
                if stat().map_or(true, |s| s.contains(") Z ")) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            panic!("{sleep} is still running");
        }

        #[test]
        fn a_tool_in_a_group_of_its_own_is_found_and_killed() {
            let me = std::env::current_exe().unwrap();
            let name = "crash::below::tests::kills_what_is_below";
            let run = Command::new(me)
                .args([name, "--exact", "--ignored"])
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&run.stdout);
            assert!(run.status.success() && said.contains("1 passed"), "{said}");
        }
    }
}

/// The space `below` works in. Only the first crash uses it.
#[cfg(target_os = "linux")]
struct Once(std::cell::UnsafeCell<below::Space>);
// SAFETY: `FIRST` lets one handler, once, use what is inside.
#[cfg(target_os = "linux")]
unsafe impl Sync for Once {}
#[cfg(target_os = "linux")]
static SPACE: Once = Once(std::cell::UnsafeCell::new(below::Space::new()));
static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

extern "C" fn crashed(sig: c_int, info: *mut libc::siginfo_t, _: *mut c_void) {
    if FIRST.swap(false, std::sync::atomic::Ordering::SeqCst) {
        #[cfg(target_os = "linux")]
        // SAFETY: this is the one use of it: nothing sets `FIRST` again.
        below::kill(unsafe { &mut *SPACE.0.get() });
        agent_core::procs::kill_registered();
    }
    super::term::restore_crashed(|leave| {
        let mut out = Raw {
            buf: [0; 512],
            len: 0,
        };
        // the crash may be in the middle of a sequence: this ends it
        let _ = out.write(b"\x18");
        leave(&mut out);
        // SAFETY: one valid pollfd, a buffer of the length passed, and a termios that was
        // filled in. All three calls are safe in a signal handler.
        unsafe {
            let mut fd = libc::pollfd {
                fd: 1,
                events: libc::POLLOUT,
                revents: 0,
            };
            // a terminal that takes nothing is not waited for
            if libc::poll(&mut fd, 1, 100) == 1 && fd.revents & libc::POLLOUT != 0 {
                libc::write(1, out.buf.as_ptr().cast(), out.len);
            }
            if let Some(cooked) = COOKED.get() {
                libc::tcsetattr(0, libc::TCSANOW, cooked);
            }
        }
    });
    let before = SIGNALS
        .iter()
        .position(|s| *s == sig)
        .and_then(|i| BEFORE.get().map(|b| &b[i]));
    // SAFETY: `info` is what the kernel passed, `before` is what sigaction returned, and
    // sigaction and raise are safe in a signal handler.
    unsafe {
        // sent by someone, or by abort: it does not happen again by itself
        let sent = sig == libc::SIGABRT || info.is_null() || (*info).si_code <= 0;
        match before.filter(|_| !sent) {
            // it does: back to the instruction that failed, for whoever handled it before
            Some(before) => {
                libc::sigaction(sig, before, std::ptr::null_mut());
            }
            None => {
                let mut default: libc::sigaction = std::mem::zeroed();
                default.sa_sigaction = libc::SIG_DFL;
                libc::sigaction(sig, &default, std::ptr::null_mut());
                // held back until this returns
                libc::raise(sig);
            }
        }
    }
}

/// Handle crashes from now on.
pub fn install() {
    // SAFETY: a sigaction is plain data. The handler has the signature SA_SIGINFO asks for,
    // and runs on the stack Rust sets up for overflows.
    unsafe {
        let mut ours: libc::sigaction = std::mem::zeroed();
        ours.sa_sigaction = crashed as *const () as usize;
        ours.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        libc::sigemptyset(&mut ours.sa_mask);
        // what there is now is kept before any of it is replaced
        let mut before: [libc::sigaction; SIGNALS.len()] = std::mem::zeroed();
        for (sig, b) in SIGNALS.iter().zip(&mut before) {
            libc::sigaction(*sig, std::ptr::null(), b);
        }
        if BEFORE.set(before).is_ok() {
            for sig in SIGNALS {
                libc::sigaction(sig, &ours, std::ptr::null_mut());
            }
        }
    }
}
