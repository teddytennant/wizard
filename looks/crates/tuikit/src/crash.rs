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

extern "C" fn crashed(sig: c_int, info: *mut libc::siginfo_t, _: *mut c_void) {
    agent_core::procs::kill_registered();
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
