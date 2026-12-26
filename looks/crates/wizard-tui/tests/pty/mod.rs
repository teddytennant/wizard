//! A program in a Windows pseudoconsole, with a terminal emulator for its screen.

use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, InitializeProcThreadAttributeList, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject, EXTENDED_STARTUPINFO_PRESENT,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

pub struct Pty {
    console: HPCON,
    process: HANDLE,
    input: Arc<Mutex<File>>,
    screen: Arc<Mutex<vt100::Parser>>,
}

fn pipe() -> (HANDLE, HANDLE) {
    let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: two places for the handles.
    let ok = unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) };
    assert_ne!(ok, 0);
    (read, write)
}

impl Pty {
    /// Run `line`, a command line, with this process's environment.
    pub fn spawn(line: &str, cwd: &std::path::Path, rows: u16, cols: u16) -> Pty {
        let ((in_read, in_write), (out_read, out_write)) = (pipe(), pipe());
        let size = COORD {
            X: cols as i16,
            Y: rows as i16,
        };
        // SAFETY: every pointer is to a local that outlives its use, the attribute list is as
        // large as it asked to be, and each handle has one owner afterwards.
        let (console, process, input, mut output) = unsafe {
            let mut console: HPCON = std::mem::zeroed();
            assert_eq!(
                CreatePseudoConsole(size, in_read, out_write, 0, &mut console),
                0
            );
            CloseHandle(in_read);
            CloseHandle(out_write);
            let mut len = 0;
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut len);
            let mut list = vec![0usize; len.div_ceil(size_of::<usize>())];
            let list = list.as_mut_ptr().cast();
            assert_ne!(InitializeProcThreadAttributeList(list, 1, 0, &mut len), 0);
            let set = UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                console as *const _,
                size_of::<HPCON>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            assert_ne!(set, 0);
            let mut start: STARTUPINFOEXW = std::mem::zeroed();
            start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            // or it would get the pipes the test runner gave us
            start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            start.lpAttributeList = list;
            let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
            let (mut line, cwd) = (wide(line.as_ref()), wide(cwd.as_os_str()));
            let mut made: PROCESS_INFORMATION = std::mem::zeroed();
            let ok = CreateProcessW(
                std::ptr::null(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT,
                std::ptr::null(),
                cwd.as_ptr(),
                &start.StartupInfo,
                &mut made,
            );
            assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
            CloseHandle(made.hThread);
            (
                console,
                made.hProcess,
                File::from_raw_handle(in_write.cast()),
                File::from_raw_handle(out_read.cast()),
            )
        };
        let input = Arc::new(Mutex::new(input));
        let screen = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, 1000)));
        let (answers, drawn) = (input.clone(), screen.clone());
        std::thread::spawn(move || {
            let mut buf = [0; 8192];
            while let Ok(n @ 1..) = output.read(&mut buf) {
                // newer consoles ask the terminal what it is and wait for the answer
                if buf[..n].windows(3).any(|w| w == b"\x1b[c") {
                    let _ = answers.lock().unwrap().write_all(b"\x1b[?62;22c");
                }
                drawn.lock().unwrap().process(&buf[..n]);
            }
        });
        Pty {
            console,
            process,
            input,
            screen,
        }
    }

    pub fn send(&self, bytes: &str) {
        self.input
            .lock()
            .unwrap()
            .write_all(bytes.as_bytes())
            .unwrap();
    }

    pub fn text(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    pub fn alternate(&self) -> bool {
        self.screen.lock().unwrap().screen().alternate_screen()
    }

    pub fn resize(&self, rows: u16, cols: u16) {
        self.screen.lock().unwrap().set_size(rows, cols);
        let size = COORD {
            X: cols as i16,
            Y: rows as i16,
        };
        // SAFETY: the console is open until this is dropped.
        unsafe { ResizePseudoConsole(self.console, size) };
    }

    /// Wait until the screen is as `ok` wants it, and return it.
    pub fn until(&self, what: &str, ok: impl Fn(&str) -> bool) -> String {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let text = self.text();
            if ok(&text) {
                return text;
            }
            assert!(Instant::now() < end, "{what}, but the screen is:\n{text}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// The exit code, or `None` when it is still running after a while.
    pub fn wait(&self) -> Option<u32> {
        let mut code = 0;
        // SAFETY: the process handle is open until this is dropped.
        unsafe {
            if WaitForSingleObject(self.process, 15_000) != 0 {
                return None;
            }
            GetExitCodeProcess(self.process, &mut code);
        }
        Some(code)
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        // SAFETY: both are open, and closed once.
        unsafe {
            TerminateProcess(self.process, 1);
            CloseHandle(self.process);
            ClosePseudoConsole(self.console);
        }
    }
}
