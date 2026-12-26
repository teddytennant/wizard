//! Stdout and stderr writes that survive a reader hanging up.

use std::io::Write;

/// Wait until `file`, a pipe that may stay silent for good, can be read. Only
/// Windows needs it: see [`super::win::wait_readable`].
pub fn wait_readable(file: &std::fs::File) {
    #[cfg(windows)]
    super::win::wait_readable(file);
    #[cfg(not(windows))]
    let _ = file;
}

/// Write `text` to stdout, and keep going when nobody is reading it.
///
/// `print!` and `println!` panic when the write fails, and the write fails as
/// soon as the reader hangs up: `wizard -p "…" | head -20` closes the pipe the
/// moment `head` has its twenty lines. Rust ignores `SIGPIPE`, so instead of
/// the usual quiet death the process takes a panic, inside the printer task,
/// which is where the run's whole output goes, and what the user sees is the
/// run stopping partway through with a panic message stapled to it. Every
/// other tool in the pipeline just ends.
///
/// A closed stdout is not a reason to abandon the work. The agent is editing
/// files and running commands; those effects are the point, and the run has to
/// reach its end (and its exit code) whether or not anyone is still reading
/// the commentary. So a broken pipe is swallowed here and the run carries on
/// writing into a stream that discards it.
///
/// Any other write error (a full disk under `> answer.txt`) does not stop the
/// run either, but it loses what was asked for: [`stdout_lost`] has it.
pub fn print_str(text: &str) {
    note_stdout(write_chunk(&mut std::io::stdout().lock(), text, false));
}

static STDOUT_LOST: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Remember a write to stdout that failed for a reason other than a closed pipe.
pub fn note_stdout(written: std::io::Result<()>) {
    if let Err(err) = written
        && err.kind() != std::io::ErrorKind::BrokenPipe
    {
        let _ = STDOUT_LOST.set(err.to_string());
    }
}

/// Why something written to stdout never arrived, if anything did not.
pub fn stdout_lost() -> Option<&'static str> {
    STDOUT_LOST.get().map(String::as_str)
}

/// [`print_str`] for stderr, for text that does not end its line, the
/// non-panicking `eprint!`.
pub fn eprint_str(text: &str) {
    let _ = write_chunk(&mut std::io::stderr().lock(), text, false);
}

/// A line on stderr, the non-panicking `eprintln!`.
///
/// stderr gets the same treatment because it is redirected as readily as
/// stdout (`2>&1 | head`, a log collector that restarts, a supervisor closing
/// the pipe on shutdown), and a headless run dying on the way to reporting an
/// error is the worst possible moment to lose it.
pub fn eprint_line(line: &str) {
    let _ = write_chunk(&mut std::io::stderr().lock(), line, true);
}

/// The shared body of the helpers above, generic over the destination so
/// the "a failed write is not fatal" contract can be tested against a stream
/// that always fails, which is exactly what stdout becomes the moment the
/// process on the other side of the pipe exits.
pub(crate) fn write_chunk(out: &mut impl Write, text: &str, newline: bool) -> std::io::Result<()> {
    out.write_all(text.as_bytes())?;
    if newline {
        out.write_all(b"\n")?;
    }
    out.flush()
}
