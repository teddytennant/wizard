//! The Windows console as a stream of bytes, the way a Unix terminal gives them.
//!
//! The console is asked for escape sequences, so pastes, the mouse and answers to queries come
//! as they do elsewhere and one decoder reads both. What a sequence cannot say (shift+enter) is
//! lost that way, so a terminal without the kitty protocol is also asked for win32-input-mode
//! (`CSI ? 9001 h`): every key as `CSI Vk ; Sc ; Uc ; Kd ; Cs ; Rc _`, which [`Keys`] turns into
//! what the other terminals send.

use std::ffi::c_void;
use std::io;
use std::sync::Mutex;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Console::{
    GetConsoleMode, ReadConsoleInputW, SetConsoleCtrlHandler, SetConsoleMode, ENABLE_ECHO_INPUT,
    ENABLE_EXTENDED_FLAGS, ENABLE_LINE_INPUT, ENABLE_MOUSE_INPUT, ENABLE_PROCESSED_INPUT,
    ENABLE_PROCESSED_OUTPUT, ENABLE_QUICK_EDIT_MODE, ENABLE_VIRTUAL_TERMINAL_INPUT,
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, ENABLE_WINDOW_INPUT, INPUT_RECORD, KEY_EVENT,
    WINDOW_BUFFER_SIZE_EVENT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, MAPVK_VK_TO_CHAR};

/// A handle that is closed when dropped.
pub struct Owned(HANDLE);
// SAFETY: a kernel handle can be used from any thread.
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: opened here, and closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// The console's `CONIN$` or `CONOUT$`, whatever the standard streams are.
fn open(name: &str) -> io::Result<Owned> {
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: a string that ends with a zero, and no other pointers.
    let h = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(Owned(h))
}

/// The modes the console had before [`raw`]: input, then output.
static BEFORE: Mutex<Option<(u32, u32)>> = Mutex::new(None);

fn modes(h: &Owned) -> io::Result<u32> {
    let mut mode = 0;
    // SAFETY: a valid handle and somewhere to write.
    if unsafe { GetConsoleMode(h.0, &mut mode) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(mode)
}

fn set_modes(h: &Owned, mode: u32) -> io::Result<()> {
    // SAFETY: takes no pointers.
    if unsafe { SetConsoleMode(h.0, mode) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Keys as they are pressed, and escape sequences both ways. With `mouse`, the console leaves
/// selecting text to the program.
pub fn raw(mouse: bool) -> io::Result<()> {
    let (input, output) = (open("CONIN$")?, open("CONOUT$")?);
    let was = (modes(&input)?, modes(&output)?);
    let mut before = BEFORE.lock().unwrap_or_else(|e| e.into_inner());
    let (cooked, shown) = *before.get_or_insert(was);
    let mut mode = cooked & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT);
    mode |= ENABLE_WINDOW_INPUT | ENABLE_EXTENDED_FLAGS | ENABLE_VIRTUAL_TERMINAL_INPUT;
    if mouse {
        mode = mode & !ENABLE_QUICK_EDIT_MODE | ENABLE_MOUSE_INPUT;
    }
    set_modes(&input, mode)?;
    let drawn = shown | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
    set_modes(&output, drawn)
}

/// Put back what [`raw`] changed.
pub fn cooked() {
    let was = BEFORE.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some((input, output)) = was {
        let _ = open("CONIN$").and_then(|h| set_modes(&h, input));
        let _ = open("CONOUT$").and_then(|h| set_modes(&h, output));
    }
}

/// Run `leave` when the window is closed, the user logs off or ctrl+break is pressed. The
/// process ends when it returns.
pub fn on_close(leave: fn()) {
    static LEAVE: Mutex<Option<fn()>> = Mutex::new(None);
    unsafe extern "system" fn closing(_: u32) -> i32 {
        let leave = LEAVE.lock().map_or(None, |l| *l);
        if let Some(leave) = leave {
            leave();
        }
        0
    }
    *LEAVE.lock().unwrap_or_else(|e| e.into_inner()) = Some(leave);
    // SAFETY: the handler is a function that lives as long as the program.
    unsafe { SetConsoleCtrlHandler(Some(closing), 1) };
}

/// Ends a [`Reader`]'s wait from another thread.
pub struct Waker(Owned);

impl Waker {
    pub fn new() -> io::Result<Waker> {
        // SAFETY: no attributes, no name: an event that resets when a wait sees it.
        let h: *mut c_void = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Waker(Owned(h)))
    }

    pub fn wake(&self) {
        // SAFETY: a valid event.
        unsafe { SetEvent(self.0 .0) };
    }
}

/// What a read of the console came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Read {
    Bytes(Vec<u8>),
    Resized,
    TimedOut,
    Woken,
}

pub struct Reader {
    input: Owned,
    keys: Keys,
}

impl Reader {
    pub fn open() -> io::Result<Reader> {
        Ok(Reader {
            input: open("CONIN$")?,
            keys: Keys::default(),
        })
    }

    /// Part of a sequence was read, so the next read should be given a time.
    pub fn pending(&self) -> bool {
        !self.keys.held.is_empty()
    }

    /// Wait for input, `waker`, or `timeout`.
    pub fn read(&mut self, waker: Option<&Waker>, timeout: Option<Duration>) -> io::Result<Read> {
        let ms = timeout.map_or(INFINITE, |t| t.as_millis().min(60_000) as u32);
        let handles = [waker.map_or(std::ptr::null_mut(), |w| w.0 .0), self.input.0];
        let handles = if waker.is_some() {
            &handles[..]
        } else {
            &handles[1..]
        };
        // SAFETY: an array of valid handles, with its length.
        let got = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, ms) };
        if got == WAIT_TIMEOUT {
            let held = self.keys.flush();
            return Ok(if held.is_empty() {
                Read::TimedOut
            } else {
                Read::Bytes(held)
            });
        }
        if waker.is_some() && got == WAIT_OBJECT_0 {
            return Ok(Read::Woken);
        }
        if got >= WAIT_OBJECT_0 + handles.len() as u32 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: records are plain data, the length is the array's, and the kernel says how
        // many it filled.
        let (records, n) = unsafe {
            let mut records: [INPUT_RECORD; 256] = std::mem::zeroed();
            let mut n = 0;
            if ReadConsoleInputW(self.input.0, records.as_mut_ptr(), 256, &mut n) == 0 {
                return Err(io::Error::last_os_error());
            }
            (records, n as usize)
        };
        let (mut out, mut resized) = (Vec::new(), false);
        for r in &records[..n] {
            match u32::from(r.EventType) {
                // SAFETY: the type says which of the union it is.
                KEY_EVENT => unsafe {
                    let k = &r.Event.KeyEvent;
                    self.keys.record(
                        &Key {
                            vk: k.wVirtualKeyCode,
                            unit: k.uChar.UnicodeChar,
                            down: k.bKeyDown != 0,
                            state: k.dwControlKeyState,
                            repeat: k.wRepeatCount,
                        },
                        &mut out,
                    );
                },
                WINDOW_BUFFER_SIZE_EVENT => resized = true,
                _ => {}
            }
        }
        // the size is asked for by whoever wants it, so nothing is lost by keys coming first
        self.keys.resized |= resized;
        if out.is_empty() && std::mem::take(&mut self.keys.resized) {
            return Ok(Read::Resized);
        }
        Ok(Read::Bytes(out))
    }

    /// A resize came along with the last keys.
    pub fn resized(&mut self) -> bool {
        std::mem::take(&mut self.keys.resized)
    }
}

/// A key as the console tells of it.
#[derive(Clone, Copy, Debug, Default)]
struct Key {
    vk: u16,
    unit: u16,
    down: bool,
    state: u32,
    repeat: u16,
}

const RIGHT_ALT: u32 = 1;
const ALT: u32 = 1 | 2;
const LEFT_CTRL: u32 = 8;
const CTRL: u32 = 4 | 8;
const SHIFT: u32 = 16;
const VK_MENU: u16 = 0x12;

#[derive(Default)]
struct Keys {
    /// The start of what may be a win32-input-mode sequence.
    held: Vec<u8>,
    /// The first half of a character outside the BMP: of the records, and of the keys that
    /// sequences in them tell of.
    high: [Option<u16>; 2],
    resized: bool,
}

impl Keys {
    /// One record of the console. With sequences on, all of them carry characters of one.
    fn record(&mut self, k: &Key, out: &mut Vec<u8>) {
        // alt with digits typed gives its character when alt is let go
        if !k.down && !(k.vk == VK_MENU && k.unit != 0) {
            return;
        }
        // ctrl+space, whose character is the one that means none
        let nul = k.unit == 0 && k.state & CTRL != 0 && matches!(k.vk, 0x20 | 0x32);
        if k.unit == 0 && !nul {
            return;
        }
        for _ in 0..k.repeat.clamp(1, 64) {
            self.unit(k.unit, out);
        }
    }

    fn unit(&mut self, unit: u16, out: &mut Vec<u8>) {
        let Some(c) = self.char(0, unit) else { return };
        let fits = match self.held.len() {
            0 => c == '\x1b',
            1 => c == '[',
            _ => c.is_ascii_digit() || c == ';' || c == '_',
        };
        if !fits || self.held.len() > 64 {
            out.append(&mut self.held);
            if c == '\x1b' {
                self.held.push(0x1b);
                return;
            }
            push(c, out);
            return;
        }
        self.held.push(c as u8);
        if c == '_' {
            let whole = std::mem::take(&mut self.held);
            match win32(&whole) {
                Some(k) => self.key(&k, out),
                None => out.extend(whole),
            }
        }
    }

    /// What is held was not the start of one after all.
    fn flush(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.held)
    }

    fn char(&mut self, from: usize, unit: u16) -> Option<char> {
        if (0xd800..0xdc00).contains(&unit) {
            self.high[from] = Some(unit);
            return None;
        }
        let units = self.high[from].take().into_iter().chain([unit]);
        char::decode_utf16(units).last()?.ok()
    }

    /// A key of win32-input-mode as another terminal would send it.
    fn key(&mut self, k: &Key, out: &mut Vec<u8>) {
        if !k.down && !(k.vk == VK_MENU && k.unit != 0) {
            return;
        }
        let one = self.encode(k);
        for _ in 0..k.repeat.clamp(1, 64) {
            out.extend_from_slice(&one);
        }
    }

    fn encode(&mut self, k: &Key) -> Vec<u8> {
        let mut out = Vec::new();
        // AltGr is right alt with a left ctrl nobody pressed, and types a character
        let altgr = k.state & RIGHT_ALT != 0 && k.state & LEFT_CTRL != 0 && k.unit >= 0x20;
        let (shift, alt, ctrl) = if altgr || k.vk == VK_MENU {
            (false, false, false)
        } else {
            (
                k.state & SHIFT != 0,
                k.state & ALT != 0,
                k.state & CTRL != 0,
            )
        };
        let mods = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
        let plain = mods == 1;
        let csi_u = |code: u32| format!("\x1b[{code};{mods}u").into_bytes();
        let letter = |l: char| match plain {
            true => format!("\x1b[{l}").into_bytes(),
            false => format!("\x1b[1;{mods}{l}").into_bytes(),
        };
        let tilde = |n: u8| match plain {
            true => format!("\x1b[{n}~").into_bytes(),
            false => format!("\x1b[{n};{mods}~").into_bytes(),
        };
        match k.vk {
            0x08 | 0x09 | 0x0d | 0x1b if !plain => {
                return match (k.vk, mods) {
                    (0x09, 2) => b"\x1b[Z".to_vec(),
                    (0x08, _) => csi_u(127),
                    (vk, _) => csi_u(u32::from(vk)),
                };
            }
            0x08 => return vec![0x7f],
            0x21 => return tilde(5),
            0x22 => return tilde(6),
            0x23 => return letter('F'),
            0x24 => return letter('H'),
            0x25 => return letter('D'),
            0x26 => return letter('A'),
            0x27 => return letter('C'),
            0x28 => return letter('B'),
            0x2d => return tilde(2),
            0x2e => return tilde(3),
            0x70..=0x7b => {
                const F: [u8; 12] = [11, 12, 13, 14, 15, 17, 18, 19, 20, 21, 23, 24];
                return tilde(F[usize::from(k.vk - 0x70)]);
            }
            _ => {}
        }
        if ctrl || alt {
            // the key's own character, as the layout has it without modifiers
            // SAFETY: takes no pointers.
            let base = unsafe { MapVirtualKeyW(u32::from(k.vk), MAPVK_VK_TO_CHAR) } & 0xffff;
            if let Some(c) = char::from_u32(base).filter(|c| *c >= ' ') {
                return csi_u(c.to_lowercase().next().unwrap_or(c) as u32);
            }
        }
        if k.unit != 0 {
            if let Some(c) = self.char(1, k.unit) {
                push(c, &mut out);
            }
        }
        out
    }
}

fn push(c: char, out: &mut Vec<u8>) {
    out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
}

/// `CSI Vk ; Sc ; Uc ; Kd ; Cs ; Rc _`. What is left out is zero, and the count one.
fn win32(seq: &[u8]) -> Option<Key> {
    let text = std::str::from_utf8(seq).ok()?;
    let text = text.strip_prefix("\x1b[")?.strip_suffix('_')?;
    let mut n = [0u32, 0, 0, 0, 0, 1];
    for (i, part) in text.split(';').enumerate() {
        if !part.is_empty() {
            *n.get_mut(i)? = part.parse().ok()?;
        }
    }
    Some(Key {
        vk: n[0].try_into().ok()?,
        unit: n[2].try_into().ok()?,
        down: n[3] != 0,
        state: n[4],
        repeat: n[5].try_into().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What comes out for text the console gives one unit at a time.
    fn through(text: &str) -> String {
        let (mut keys, mut out) = (Keys::default(), Vec::new());
        for unit in text.encode_utf16() {
            let k = Key {
                unit,
                down: true,
                repeat: 1,
                ..Key::default()
            };
            keys.record(&k, &mut out);
        }
        out.extend(keys.flush());
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn sequences_and_text_pass_as_they_are() {
        for text in [
            "héllo 日本 🧙",
            "\x1b",
            "\x1b\x1b[A",
            "\x1b[200~a\r\nb\x1b[201~",
            "\x1b[<64;10;5M",
            "\x1b]11;rgb:1/2/3\x1b\\\x1b[?62;4c",
            "\x1b[13;2u",
        ] {
            assert_eq!(through(text), text);
        }
    }

    #[test]
    fn win32_keys_are_what_other_terminals_send() {
        for (key, want) in [
            // a, A, enter, escape
            ("65;30;97;1;0;1", "a"),
            ("65;30;65;1;16;1", "A"),
            ("13;28;13;1;0;1", "\r"),
            ("27;1;27;1;0;1", "\x1b"),
            // shift+enter, ctrl+enter, shift+tab, backspace, ctrl+backspace
            ("13;28;13;1;16;1", "\x1b[13;2u"),
            ("13;28;10;1;8;1", "\x1b[13;5u"),
            ("9;15;9;1;16;1", "\x1b[Z"),
            ("8;14;8;1;0;1", "\x7f"),
            ("8;14;127;1;8;1", "\x1b[127;5u"),
            // ctrl+c, alt+b, ctrl+space
            ("67;46;3;1;8;1", "\x1b[99;5u"),
            ("66;48;98;1;2;1", "\x1b[98;3u"),
            ("32;57;0;1;8;1", "\x1b[32;5u"),
            // up, ctrl+left, delete, f5, held right
            ("38;72;0;1;256;1", "\x1b[A"),
            ("37;75;0;1;264;1", "\x1b[1;5D"),
            ("46;83;0;1;256;1", "\x1b[3~"),
            ("116;63;0;1;0;1", "\x1b[15~"),
            ("39;77;0;1;256;3", "\x1b[C\x1b[C\x1b[C"),
            // AltGr+q on a German layout, a key let go, shift alone
            ("81;16;64;1;9;1", "@"),
            ("65;30;97;0;0;1", ""),
            ("16;42;0;1;16;1", ""),
            // characters of a paste have no key
            ("0;0;8364;1;0;1", "€"),
        ] {
            assert_eq!(through(&format!("\x1b[{key}_")), want, "{key}");
        }
        // both halves of an emoji
        assert_eq!(through("\x1b[0;0;55358;1;0;1_\x1b[0;0;56793;1;0;1_"), "🧙");
    }
}
