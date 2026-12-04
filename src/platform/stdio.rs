//! Stdout and stderr writes that survive a reader hanging up.

use std::io::Write;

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
/// Every other kind of write error is swallowed too, for the same reason and
/// with less ceremony: there has never been a useful response to "the terminal
/// would not take this line" beyond not dying of it.
pub fn print_str(text: &str) {
    write_chunk(&mut std::io::stdout().lock(), text, false);
}

/// [`print_str`] for stderr, for text that does not end its line, the
/// non-panicking `eprint!`.
pub fn eprint_str(text: &str) {
    write_chunk(&mut std::io::stderr().lock(), text, false);
}

/// A line on stderr, the non-panicking `eprintln!`.
///
/// stderr gets the same treatment because it is redirected as readily as
/// stdout (`2>&1 | head`, a log collector that restarts, a supervisor closing
/// the pipe on shutdown), and a headless run dying on the way to reporting an
/// error is the worst possible moment to lose it.
pub fn eprint_line(line: &str) {
    write_chunk(&mut std::io::stderr().lock(), line, true);
}

/// The shared body of the helpers above, generic over the destination so
/// the "a failed write is not fatal" contract can be tested against a stream
/// that always fails, which is exactly what stdout becomes the moment the
/// process on the other side of the pipe exits.
pub(crate) fn write_chunk(out: &mut impl Write, text: &str, newline: bool) {
    let _ = out.write_all(text.as_bytes());
    if newline {
        let _ = out.write_all(b"\n");
    }
    let _ = out.flush();
}
