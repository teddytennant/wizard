//! Shell command text, split far enough for permission rules.
//!
//! Rules match command text, not a parsed program, and a rule is only as good
//! as the text it can see. So the splitter is conservative in the direction
//! that matters: a deny or ask rule gets to look at every piece it can find
//! (each subcommand, and whatever sits inside `$(...)`, `<(...)`, `>(...)`
//! and backticks), and an allow rule must cover every piece or it does not
//! apply at all.

use crate::platform::paths::Resolve as _;
use crate::platform::shell::Language;

/// Operators that end one command and start another.
const SEPARATORS: [&str; 7] = ["&&", "||", "|&", ";", "|", "&", "\n"];

/// A command line broken into the commands it runs.
#[derive(Debug, PartialEq, Eq)]
pub struct Parts {
    /// Each subcommand, trimmed, in order. Includes commands found inside
    /// substitutions.
    pub commands: Vec<String>,
    /// True when the text could not be split with confidence (an unclosed
    /// quote or substitution, a dangling `&&` or `||`). An allow rule must
    /// not approve such a command.
    pub unparseable: bool,
    /// Each redirection that writes a file: the piece it is in, and the file,
    /// or `None` when only the shell can say which.
    pub writes: Vec<(String, Option<String>)>,
}

/// Split `line` on shell separators outside quotes, and descend into command
/// substitutions.
pub fn split(line: &str) -> Parts {
    split_as(line, crate::platform::shell::language())
}

/// [`split`] for a shell that reads `language`.
///
/// Everything here reads a line as `sh` does. For another shell that is only
/// trusted while the two agree on where each command ends, which a plain
/// `git log | sort` does everywhere. A line on which they may not is
/// unparseable, so no allow rule covers it, and the pieces the other shell
/// would run are added for the deny rules to see.
fn split_as(line: &str, language: Language) -> Parts {
    let mut parts = split_posix(line);
    if language == Language::Posix {
        return parts;
    }
    // `\` separates directories
    let slashed = line.replace('\\', "/");
    parts.writes = split_posix(&slashed).writes;
    if language == Language::PowerShell {
        parts.writes.retain(|(piece, _)| !only_writes_null(piece));
    }
    if reads_differently(line) {
        parts.unparseable = true;
        let opened: String = slashed
            .chars()
            .filter(|c| *c != '`')
            .map(|c| match c {
                '{' | '}' | '(' | ')' | '\r' => ';',
                '\u{2018}'..='\u{201b}' => '\'',
                '\u{201c}'..='\u{201e}' => '"',
                c => c,
            })
            .collect();
        for piece in split_posix(&opened).commands {
            if !parts.commands.contains(&piece) {
                parts.commands.push(piece);
            }
        }
    }
    parts
}

/// `piece` redirects, and only ever to PowerShell's null device.
fn only_writes_null(piece: &str) -> bool {
    let targets = piece.split('>').skip(1);
    !piece.contains(['\'', '"'])
        && targets.clone().count() > 0
        && targets.into_iter().all(|after| {
            after
                .trim_start()
                .strip_prefix("$null")
                .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
        })
}

/// Whether `line` holds anything another shell could take for a different set
/// of commands than `sh` does: its escape character, blocks and expressions,
/// a `\` that `sh` would let escape something, the quotes and spaces only
/// PowerShell knows, and its two verbatim markers.
fn reads_differently(line: &str) -> bool {
    let chars: Vec<char> = line.chars().collect();
    line.contains("--%")
        || chars.iter().enumerate().any(|(i, &c)| {
            let next = chars.get(i + 1).copied();
            match c {
                '`' | '{' | '}' | '(' | ')' | '@' | '#' | '%' | '^' => true,
                '\\' => !next.is_some_and(|n| n.is_alphanumeric() || "._-*".contains(n)),
                '\r' => next != Some('\n'),
                '\u{2013}'..='\u{2015}' | '\u{2018}'..='\u{201e}' => true,
                ' ' | '\t' | '\n' => false,
                c => c.is_whitespace() || c.is_control(),
            }
        })
}

fn split_posix(line: &str) -> Parts {
    let mut parts = Parts {
        commands: Vec::new(),
        unparseable: false,
        writes: Vec::new(),
    };
    split_into(line, &mut parts, 0);
    parts
}

fn split_into(line: &str, parts: &mut Parts, depth: usize) {
    if depth > 8 {
        parts.unparseable = true;
        return;
    }
    let chars: Vec<char> = line.chars().collect();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut dangling = false;
    // what the piece being read redirects output to
    let mut writes = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match quote {
            Some(q) => {
                // `$` stands for `$'…'`, where a backslash escapes a quote too.
                if c == '\\' && q != '\'' && i + 1 < chars.len() {
                    current.push(c);
                    current.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                if q == '"' && c == '$' && chars.get(i + 1) == Some(&'(') {
                    i = take_substitution(&chars, i, &mut current, parts, depth);
                    continue;
                }
                if q == '"' && c == '`' {
                    i = take_backticks(&chars, i, &mut current, parts, depth);
                    continue;
                }
                if c == q || (q == '$' && c == '\'') {
                    quote = None;
                }
                current.push(c);
            }
            None => {
                if c == '\\' && i + 1 < chars.len() {
                    current.push(c);
                    current.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                if c == '$' && matches!(chars.get(i + 1), Some('\'' | '$')) {
                    if chars[i + 1] == '\'' {
                        quote = Some('$');
                    }
                    current.extend(&chars[i..i + 2]);
                    i += 2;
                    dangling = false;
                    continue;
                }
                if c == '\'' || c == '"' {
                    quote = Some(c);
                    current.push(c);
                } else if matches!(c, '$' | '<' | '>') && chars.get(i + 1) == Some(&'(') {
                    i = take_substitution(&chars, i, &mut current, parts, depth);
                    continue;
                } else if c == '`' {
                    i = take_backticks(&chars, i, &mut current, parts, depth);
                    continue;
                } else if matches!(c, '<' | '>') {
                    let (end, write) = redirection(&chars, i);
                    current.extend(&chars[i..end]);
                    writes.extend(write);
                    i = end;
                    dangling = false;
                    continue;
                } else if let Some(op) = operator_at(&chars, i) {
                    flush(&mut current, &mut writes, parts);
                    dangling = op == "&&" || op == "||";
                    i += op.chars().count();
                    continue;
                } else {
                    current.push(c);
                }
            }
        }
        if !c.is_whitespace() {
            dangling = false;
        }
        i += 1;
    }
    if quote.is_some() || dangling {
        parts.unparseable = true;
    }
    flush(&mut current, &mut writes, parts);
}

/// The redirection operator at `chars[start]`: the index after it, and the
/// file it writes, if it writes one. `>|` and `>&` are one operator, so their
/// second character separates nothing.
fn redirection(chars: &[char], start: usize) -> (usize, Option<Option<String>>) {
    let mut end = start;
    // `<(` and `>(` are substitutions, which the caller reads
    while matches!(chars.get(end), Some('<' | '>')) && chars.get(end + 1) != Some(&'(') {
        end += 1;
    }
    let op: String = chars[start..end].iter().collect();
    let copies = chars.get(end) == Some(&'&');
    if copies || (op.ends_with('>') && chars.get(end) == Some(&'|')) {
        end += 1;
    }
    if !op.contains('>') {
        return (end, None);
    }
    let target = redirect_target(&chars[end..]);
    let harmless = target.as_deref().is_some_and(|t| {
        matches!(t, "/dev/null" | "/dev/stdout" | "/dev/stderr")
            || (copies && t.trim_end_matches('-').chars().all(|c| c.is_ascii_digit()))
    });
    (end, (!harmless).then_some(target))
}

/// The word a redirection names, as the shell would read it. `None` when it
/// takes an expansion to know.
fn redirect_target(chars: &[char]) -> Option<String> {
    let mut raw = String::new();
    let mut quote = None;
    let mut rest = chars.iter().skip_while(|c| matches!(c, ' ' | '\t'));
    while let Some(&c) = rest.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if c == '\\' => {
                raw.push(c);
                raw.extend(rest.next());
                continue;
            }
            Some(_) => {}
            None if " \t\n;&|<>()".contains(c) => break,
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == '\\' => {
                raw.push(c);
                raw.extend(rest.next());
                continue;
            }
            None => {}
        }
        raw.push(c);
    }
    if quote.is_some() || raw.contains(['$', '`', '*', '?', '[', '{']) {
        return None;
    }
    let word = bare_words(&raw).into_iter().next()?;
    match raw.strip_prefix('~') {
        None => Some(word),
        // `~name` is someone's home, which is not looked up here
        Some(rest) if rest.starts_with('/') => {
            let home = crate::platform::paths::home_dir()?;
            Some(format!("{}{}", home.display(), &word[1..]))
        }
        Some(_) => None,
    }
}

/// Whether writing `path` lands in a repository's `.git`, links followed.
pub fn in_git_dir(cwd: &std::path::Path, path: &str) -> bool {
    walked(&cwd.join(path)).is_none_or(|real| real.components().any(|c| c.as_os_str() == ".git"))
}

fn operator_at(chars: &[char], i: usize) -> Option<&'static str> {
    SEPARATORS.iter().copied().find(|op| {
        op.chars()
            .enumerate()
            .all(|(k, oc)| chars.get(i + k) == Some(&oc))
    })
}

fn flush(current: &mut String, writes: &mut Vec<Option<String>>, parts: &mut Parts) {
    let trimmed = current.trim();
    let piece = |target| (trimmed.to_string(), target);
    parts.writes.extend(writes.drain(..).map(piece));
    if !trimmed.is_empty() {
        parts.commands.push(trimmed.to_string());
    }
    current.clear();
}

/// Consume `$( ... )`, `<( ... )` or `>( ... )` starting at `chars[start]`;
/// the inner text is split as its own command line. Returns the index after the closing paren.
fn take_substitution(
    chars: &[char],
    start: usize,
    current: &mut String,
    parts: &mut Parts,
    depth: usize,
) -> usize {
    let mut level = 0usize;
    let mut quote: Option<char> = None;
    let mut i = start + 1;
    while i < chars.len() {
        match chars[i] {
            // A paren inside quotes opens and closes nothing.
            '\\' if quote != Some('\'') => i += 1,
            '\'' if quote == Some('$') => quote = None,
            c if quote == Some(c) => quote = None,
            _ if quote.is_some() => {}
            '$' if matches!(chars.get(i + 1), Some('\'' | '$')) => {
                i += 1;
                if chars[i] == '\'' {
                    quote = Some('$');
                }
            }
            c @ ('\'' | '"') => quote = Some(c),
            '(' => level += 1,
            ')' => {
                level -= 1;
                if level == 0 {
                    let inner: String = chars[start + 2..i].iter().collect();
                    split_into(&inner, parts, depth + 1);
                    current.extend(&chars[start..=i]);
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    parts.unparseable = true;
    current.extend(&chars[start..]);
    chars.len()
}

fn take_backticks(
    chars: &[char],
    start: usize,
    current: &mut String,
    parts: &mut Parts,
    depth: usize,
) -> usize {
    match chars[start + 1..].iter().position(|c| *c == '`') {
        Some(offset) => {
            let end = start + 1 + offset;
            let inner: String = chars[start + 1..end].iter().collect();
            split_into(&inner, parts, depth + 1);
            current.extend(&chars[start..=end]);
            end + 1
        }
        None => {
            parts.unparseable = true;
            current.extend(&chars[start..]);
            chars.len()
        }
    }
}

/// A bare number, or one with a `timeout` unit suffix (`5s`, `2m`, `1h`, `1d`).
fn is_duration(word: &str) -> bool {
    let number = word.strip_suffix(['s', 'm', 'h', 'd']).unwrap_or(word);
    number.parse::<f64>().is_ok()
}

/// Words that run another command; rules see the command underneath.
const WRAPPERS: [&str; 5] = ["time", "nohup", "nice", "timeout", "command"];

/// `cmd` with leading `VAR=value` assignments and the process wrappers in
/// [`WRAPPERS`] removed, so `FOO=1 timeout 5 rm x` is matched as `rm x`.
pub fn strip_prefixes(cmd: &str) -> String {
    let mut words: Vec<&str> = cmd.split_whitespace().collect();
    while let Some(first) = words.first().copied() {
        if is_assignment(first) {
            words.remove(0);
        } else if WRAPPERS.contains(&first) {
            words.remove(0);
            // `timeout 5`, `nice -n 5`: drop the wrapper's own arguments.
            while words
                .first()
                .is_some_and(|w| w.starts_with('-') || is_duration(w))
            {
                words.remove(0);
            }
        } else {
            break;
        }
    }
    words.join(" ")
}

/// The command a deny or ask rule should also see: the program and its
/// arguments as the shell hands them over, with what only runs it taken off
/// the front. Only for rules that stop a command, since it throws away options
/// (`env -C dir`) that an allow rule must not ignore.
pub fn unwrapped(cmd: &str) -> String {
    program_words(cmd).join(" ")
}

/// What else `cmd` runs, for the rules that stop a command: the program without
/// its directory, what `eval`, a shell's `-c` or a here-string is handed, and
/// what `find` is told to run.
pub fn also_runs(cmd: &str) -> Vec<String> {
    let mut found = Vec::new();
    find_also_run(cmd, 0, &mut found);
    found
}

fn find_also_run(cmd: &str, depth: u8, found: &mut Vec<String>) {
    run_by(program_words(cmd), cmd, depth, found);
}

/// `words` is a command, unwrapped, and `text` is it as typed.
fn run_by(mut words: Vec<String>, text: &str, depth: u8, found: &mut Vec<String>) {
    let Some(first) = words.first().cloned() else {
        return;
    };
    let plain = plain_name(&first, crate::platform::shell::language());
    if let Some(plain) = &plain {
        words[0] = plain.clone();
        found.push(words.join(" "));
    }
    let first = plain.unwrap_or(first);
    let name = program_name(&first);
    if name != first {
        words[0] = name.to_string();
        found.push(words.join(" "));
    }
    let rest = &words[1..];
    // a few levels is more than anyone writes by hand
    if depth >= 4 {
        return;
    }
    if name == "find" {
        let mut args = rest.iter();
        while args.any(|w| matches!(w.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")) {
            let run: Vec<String> = args
                .by_ref()
                .take_while(|w| !matches!(w.as_str(), ";" | "+"))
                .cloned()
                .collect();
            found.push(run.join(" "));
            let inner = without_wrappers(run);
            found.push(inner.join(" "));
            run_by(inner, "", depth + 1, found);
        }
    }
    let script = match name {
        // `flock file -c script`: the file is already off the front
        "eval" | "-c" | "--command" => Some(rest.join(" ")),
        "pwsh" | "powershell" => rest
            .iter()
            .position(|w| {
                let flag = w.to_ascii_lowercase();
                flag.len() > 1 && "-command".starts_with(&flag)
            })
            .map(|at| rest[at + 1..].join(" "))
            .or_else(|| {
                rest.first()
                    .filter(|w| !w.starts_with('-'))
                    .map(|_| rest.join(" "))
            }),
        "cmd" => rest
            .iter()
            .position(|w| w.eq_ignore_ascii_case("/c") || w.eq_ignore_ascii_case("/k"))
            .map(|at| rest[at + 1..].join(" ")),
        "trap" => rest.iter().find(|w| !w.starts_with('-')).cloned(),
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" => {
            let takes_script =
                |w: &String| w.starts_with('-') && !w.starts_with("--") && w.contains('c');
            match rest.iter().position(takes_script) {
                Some(at) => rest[at + 1..].iter().find(|w| !w.starts_with('-')).cloned(),
                // with no script file named, what it is fed is the script
                None if rest.iter().all(|w| w.starts_with('-')) => here_string(text),
                None => None,
            }
        }
        _ => None,
    };
    if let Some(script) = script {
        for sub in split(&script).commands {
            found.push(unwrapped(&sub));
            find_also_run(&sub, depth + 1, found);
            found.push(sub);
        }
    }
}

/// What rules call `program`, when the shell or Windows takes another spelling
/// of it: any case, an `.exe`, a `\` path, a cmdlet's own name for `rm`.
/// `None` when it is spelled that way already.
fn plain_name(program: &str, language: Language) -> Option<String> {
    if language == Language::Posix {
        return None;
    }
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = name.to_ascii_lowercase();
    let name = [".exe", ".cmd", ".bat", ".com", ".ps1"]
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .unwrap_or(&name);
    let name = match name {
        "remove-item" | "ri" | "del" | "erase" | "rd" | "rmdir" => "rm",
        "move-item" | "mi" | "move" | "ren" | "rni" | "rename-item" => "mv",
        "copy-item" | "cpi" | "copy" => "cp",
        "invoke-webrequest" | "iwr" | "invoke-restmethod" | "irm" => "curl",
        name => name,
    };
    (name != program).then(|| name.to_string())
}

/// The word after an unquoted `<<<`.
fn here_string(cmd: &str) -> Option<String> {
    let mut quote = None;
    let mut escaped = false;
    for (at, c) in cmd.char_indices() {
        match (quote, c) {
            _ if escaped => escaped = false,
            (Some('\'' | '$'), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => {}
            (_, '\\') => escaped = true,
            (Some(_), _) => {}
            (None, '$') if cmd[at + 1..].starts_with('\'') => {
                quote = Some('$');
                // the quote itself is part of the `$'`
                escaped = true;
            }
            (None, '\'' | '"') => quote = Some(c),
            (None, '<') if cmd[at..].starts_with("<<<") => {
                return bare_words(&cmd[at + 3..]).into_iter().next();
            }
            _ => {}
        }
    }
    None
}

/// What follows the `name()` that defines a function, else all of `cmd`.
fn function_body(cmd: &str) -> &str {
    let Some((name, after)) = cmd.split_once('(') else {
        return cmd;
    };
    let is_name = !name.trim().is_empty()
        && name
            .trim()
            .chars()
            .all(|c| c.is_alphanumeric() || "_-:.".contains(c));
    match after.trim_start().strip_prefix(')') {
        Some(body) if is_name => body,
        _ => cmd,
    }
}

/// [`unwrapped`] as words.
fn program_words(cmd: &str) -> Vec<String> {
    let cmd = function_body(cmd)
        .trim_start_matches(['(', '{', ' ', '\t', '\n'])
        .trim_end_matches([')', '}', ' ', '\t']);
    without_wrappers(bare_words(cmd))
}

/// `words` with what only runs the program taken off the front.
fn without_wrappers(words: Vec<String>) -> Vec<String> {
    let mut rest = words.as_slice();
    while let Some((first, mut after)) = rest.split_first() {
        let first = first.trim_start_matches(['(', '{']);
        // the options of a wrapper whose value is the next word
        let name = program_name(first);
        let takes: &[&str] = match name {
            "" | "!" | "if" | "then" | "else" | "elif" | "while" | "until" | "do" | "builtin"
            | "coproc" | "nohup" | "time" | "command" | "setsid" => &[],
            "env" => &["-a", "-u", "-C", "--unset", "--chdir"],
            "exec" => &["-a"],
            "nice" => &["-n", "--adjustment"],
            "flock" => &["-w", "-E", "--timeout", "--wait", "--conflict-exit-code"],
            "chrt" => &["-T", "-P", "-D"],
            "timeout" => &["-s", "-k", "--signal", "--kill-after"],
            "stdbuf" => &["-i", "-o", "-e", "--input", "--output", "--error"],
            "ionice" => &["-c", "-n", "-p"],
            "xargs" => &[
                "-a",
                "-d",
                "-E",
                "-I",
                "-L",
                "-n",
                "-P",
                "-s",
                "--arg-file",
                "--delimiter",
                "--max-args",
                "--max-procs",
            ],
            "sudo" | "doas" => &["-u", "-g", "-C", "-D", "-h", "-p", "-r", "-t", "-U"],
            // `function name`, then the body
            "function" => {
                rest = after.get(1..).unwrap_or_default();
                continue;
            }
            // `case word in pattern)`, then the branch's first command
            "case" => {
                let pattern = after.iter().position(|w| w == "in").map_or(0, |at| at + 1);
                rest = &after[pattern..];
                continue;
            }
            // a `case` pattern, or the `name()` of a function
            _ if first.ends_with(')') => &[],
            _ if is_assignment(first) => &[],
            _ => break,
        };
        while let Some((flag, tail)) = after
            .split_first()
            .filter(|(w, _)| w.starts_with('-') || is_assignment(w))
        {
            after = match takes.contains(&flag.as_str()) {
                true => tail.get(1..).unwrap_or_default(),
                false => tail,
            };
        }
        // the duration, the lock file, the priority
        let operand = match name {
            "timeout" | "chrt" => after.first().is_some_and(|w| is_duration(w)),
            "flock" => !after.is_empty(),
            _ => false,
        };
        if operand {
            after = &after[1..];
        }
        rest = after;
    }
    let mut words = rest.to_vec();
    if let Some(first) = words.first_mut() {
        *first = first.trim_start_matches(['(', '{']).to_string();
    }
    words
}

/// The text of the `$'…'` whose opening quote `chars` follows, and how many
/// of them it takes, the closing quote included.
fn ansi_quoted(chars: &[char]) -> (String, usize) {
    let mut text = String::new();
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        i += 1;
        match c {
            '\'' => break,
            '\\' => {}
            c => {
                text.push(c);
                continue;
            }
        }
        let Some(&escaped) = chars.get(i) else {
            break;
        };
        i += 1;
        // `\xHH` and `\NNN` name a byte
        let (radix, from, most) = match escaped {
            'x' => (16, i, 2),
            '0'..='7' => (8, i - 1, 3),
            _ => (0, i, 0),
        };
        let digits: String = chars[from..]
            .iter()
            .take(most)
            .take_while(|d| d.is_digit(radix))
            .collect();
        if radix > 0
            && let Ok(byte) = u8::from_str_radix(&digits, radix)
        {
            text.push(char::from(byte));
            i = from + digits.len();
            continue;
        }
        match escaped {
            'a' => text.push('\x07'),
            'b' => text.push('\x08'),
            'e' | 'E' => text.push('\x1b'),
            'f' => text.push('\x0c'),
            'n' => text.push('\n'),
            'r' => text.push('\r'),
            't' => text.push('\t'),
            'v' => text.push('\x0b'),
            '\\' | '\'' | '"' | '?' => text.push(escaped),
            other => text.extend(['\\', other]),
        }
    }
    (text, i)
}

/// The words of `cmd` with quotes and backslashes removed and redirections,
/// with the files they name, left out. Nothing is expanded.
fn bare_words(cmd: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    // the next word is what a redirection names
    let mut target = false;
    let mut chars = cmd.chars().peekable();
    let mut end = |word: &mut Option<String>, target: &mut bool| {
        if let Some(word) = word.take()
            && !std::mem::take(target)
        {
            words.push(word);
        }
    };
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' => end(&mut word, &mut target),
            '$' if chars.peek() == Some(&'$') => {
                chars.next();
                word.get_or_insert_default().push_str("$$");
            }
            // `$"…"` is `"…"` to all but a translator
            '$' if chars.peek() == Some(&'"') => {}
            '$' if chars.peek() == Some(&'\'') => {
                let rest: Vec<char> = chars.clone().skip(1).collect();
                let (text, len) = ansi_quoted(&rest);
                word.get_or_insert_default().push_str(&text);
                chars.nth(len);
            }
            '\'' => word
                .get_or_insert_default()
                .extend(chars.by_ref().take_while(|&c| c != '\'')),
            '"' => {
                let word = word.get_or_insert_default();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => word.extend(chars.next()),
                        c => word.push(c),
                    }
                }
            }
            '\\' => word
                .get_or_insert_default()
                .extend(chars.next().filter(|&c| c != '\n')),
            '<' | '>' => {
                // `2>` names a descriptor, not an argument
                if word
                    .as_ref()
                    .is_some_and(|w| w.chars().all(|c| c.is_ascii_digit()))
                {
                    word = None;
                }
                end(&mut word, &mut target);
                while chars.next_if(|c| "<>&|-".contains(*c)).is_some() {}
                target = true;
            }
            c => word.get_or_insert_default().push(c),
        }
    }
    end(&mut word, &mut target);
    words
}

/// The flags a read-only program may get. Any other flag, including a
/// shortened or misspelled long one, makes the command ask.
///
/// A flag's value counts only when it is attached (`-n5`, `--lines=5`): the
/// word after a flag is always checked as a flag or operand in its own
/// right. So a flag listed with the wrong arity can only make the check
/// stricter, never let a word through that the program reads as a flag.
struct Flags {
    /// Short flags that take nothing, clustered as `-la`.
    short: &'static str,
    /// Short flags whose value is the rest of the word, as in `-n5` or `-d,`.
    value: &'static str,
    /// Long flags by full name, with or without `=value`.
    long: &'static [&'static str],
    /// `-5` is a count (`head -5`, `git log -3`), and digits may follow a
    /// flag in a cluster (`git log -n5`).
    count: bool,
}

const fn flags(short: &'static str, value: &'static str, long: &'static [&'static str]) -> Flags {
    Flags {
        short,
        value,
        long,
        count: false,
    }
}

/// The flags of a read-only program, or `None` when it is not one.
fn read_only_flags(program: &str) -> Option<Flags> {
    Some(match program {
        "pwd" => flags("LP", "", &[]),
        "cd" => flags("LPe@", "", &[]),
        "type" => flags("afptP", "", &[]),
        "which" => flags("as", "", &["all"]),
        "whoami" => flags("", "", &[]),
        "printenv" => flags("0", "", &["null"]),
        "dirname" => flags("z", "", &["zero"]),
        "basename" => flags("az", "s", &["multiple", "suffix", "zero"]),
        "uname" => flags(
            "asnrvmpio",
            "",
            &[
                "all",
                "kernel-name",
                "nodename",
                "kernel-release",
                "kernel-version",
                "machine",
                "processor",
                "hardware-platform",
                "operating-system",
            ],
        ),
        "id" => flags(
            "aZgGnruz",
            "",
            &["context", "group", "groups", "name", "real", "user", "zero"],
        ),
        "realpath" => flags(
            "eEmLPqsz",
            "",
            &[
                "canonicalize-existing",
                "canonicalize-missing",
                "logical",
                "physical",
                "quiet",
                "relative-to",
                "relative-base",
                "strip",
                "no-symlinks",
                "zero",
            ],
        ),
        "ls" => flags(
            "aAbBcCdDfFgGhHiklLmnNopqQrRsStuUvxXZ1",
            "IwT",
            &[
                "all",
                "almost-all",
                "author",
                "escape",
                "block-size",
                "ignore-backups",
                "color",
                "directory",
                "dired",
                "classify",
                "file-type",
                "format",
                "full-time",
                "group-directories-first",
                "no-group",
                "human-readable",
                "si",
                "dereference-command-line",
                "dereference-command-line-symlink-to-dir",
                "hide",
                "hyperlink",
                "indicator-style",
                "inode",
                "ignore",
                "kibibytes",
                "literal",
                "numeric-uid-gid",
                "quote-name",
                "quoting-style",
                "reverse",
                "recursive",
                "size",
                "sort",
                "time",
                "time-style",
                "tabsize",
                "width",
                "context",
                "zero",
                "dereference",
            ],
        ),
        "tree" => flags(
            "adlfxqNQpugshDFvtcUriASnCXJ",
            "LPIHT",
            &[
                "gitignore",
                "ignore-case",
                "matchdirs",
                "metafirst",
                "prune",
                "info",
                "noreport",
                "charset",
                "filelimit",
                "si",
                "du",
                "timefmt",
                "inodes",
                "device",
                "dirsfirst",
                "filesfirst",
                "sort",
                "nolinks",
                "fromfile",
            ],
        ),
        "cat" => flags(
            "AbeEnstTuv",
            "",
            &[
                "show-all",
                "number-nonblank",
                "show-ends",
                "number",
                "squeeze-blank",
                "show-tabs",
                "show-nonprinting",
            ],
        ),
        "head" => Flags {
            count: true,
            ..flags(
                "qvz",
                "cn",
                &[
                    "bytes",
                    "lines",
                    "quiet",
                    "silent",
                    "verbose",
                    "zero-terminated",
                ],
            )
        },
        "tail" => Flags {
            count: true,
            ..flags(
                "fFqvz",
                "cns",
                &[
                    "bytes",
                    "follow",
                    "lines",
                    "pid",
                    "quiet",
                    "silent",
                    "retry",
                    "sleep-interval",
                    "verbose",
                    "zero-terminated",
                    "max-unchanged-stats",
                ],
            )
        },
        "wc" => flags(
            "clmwL",
            "",
            &[
                "bytes",
                "chars",
                "lines",
                "words",
                "max-line-length",
                "files0-from",
                "total",
            ],
        ),
        "nl" => flags(
            "p",
            "bdfhilnsvw",
            &[
                "body-numbering",
                "section-delimiter",
                "footer-numbering",
                "header-numbering",
                "line-increment",
                "join-blank-lines",
                "number-format",
                "no-renumber",
                "number-separator",
                "starting-line-number",
                "number-width",
            ],
        ),
        "seq" => Flags {
            count: true,
            ..flags("w", "fs", &["format", "separator", "equal-width"])
        },
        "cut" => flags(
            "nsz",
            "bcdf",
            &[
                "bytes",
                "characters",
                "delimiter",
                "fields",
                "complement",
                "only-delimited",
                "output-delimiter",
                "zero-terminated",
            ],
        ),
        "tr" => flags(
            "cCdst",
            "",
            &["complement", "delete", "squeeze-repeats", "truncate-set1"],
        ),
        "stat" => flags(
            "Lft",
            "c",
            &[
                "dereference",
                "file-system",
                "format",
                "printf",
                "terse",
                "cached",
            ],
        ),
        "du" => flags(
            "0abcDhHklLmPsSx",
            "BdtX",
            &[
                "null",
                "all",
                "apparent-size",
                "block-size",
                "bytes",
                "total",
                "dereference-args",
                "max-depth",
                "human-readable",
                "inodes",
                "si",
                "dereference",
                "count-links",
                "no-dereference",
                "separate-dirs",
                "summarize",
                "threshold",
                "time",
                "time-style",
                "exclude-from",
                "exclude",
                "one-file-system",
                "files0-from",
            ],
        ),
        "df" => flags(
            "ahHiklPTv",
            "Btx",
            &[
                "all",
                "block-size",
                "human-readable",
                "si",
                "inodes",
                "local",
                "no-sync",
                "sync",
                "output",
                "portability",
                "print-type",
                "type",
                "exclude-type",
                "total",
            ],
        ),
        // Not `-o`/`--output` or `--compress-program`.
        "sort" => flags(
            "bdfgiMhnRrVcCmsuz",
            "kStT",
            &[
                "ignore-leading-blanks",
                "dictionary-order",
                "ignore-case",
                "general-numeric-sort",
                "ignore-nonprinting",
                "month-sort",
                "human-numeric-sort",
                "numeric-sort",
                "random-sort",
                "random-source",
                "reverse",
                "sort",
                "version-sort",
                "batch-size",
                "check",
                "debug",
                "files0-from",
                "key",
                "merge",
                "parallel",
                "buffer-size",
                "field-separator",
                "temporary-directory",
                "unique",
                "zero-terminated",
                "stable",
            ],
        ),
        "uniq" => flags(
            "cdDiuz",
            "fsw",
            &[
                "count",
                "repeated",
                "all-repeated",
                "skip-fields",
                "group",
                "ignore-case",
                "skip-chars",
                "unique",
                "zero-terminated",
                "check-chars",
            ],
        ),
        // Not `-s`/`--set`.
        "date" => flags(
            "Ru",
            "dfrI",
            &[
                "date",
                "file",
                "iso-8601",
                "rfc-email",
                "rfc-3339",
                "reference",
                "utc",
                "universal",
                "debug",
                "resolution",
            ],
        ),
        // Not `-C`/`--compile`, which writes a `.mgc`, or `-p`, which resets access times.
        "file" => flags(
            "bcEhiklLnNrsSvz0Z",
            "eFfmP",
            &[
                "brief",
                "checking-printout",
                "exclude",
                "exclude-quiet",
                "separator",
                "files-from",
                "no-dereference",
                "mime",
                "mime-type",
                "mime-encoding",
                "keep-going",
                "list",
                "dereference",
                "magic-file",
                "no-buffer",
                "no-pad",
                "print0",
                "parameter",
                "raw",
                "special-files",
                "uncompress",
                "uncompress-noreport",
                "extension",
                "apple",
            ],
        ),
        // Never an operand, which would set it.
        "hostname" => flags(
            "aAdfiIsy",
            "",
            &[
                "alias",
                "all-fqdns",
                "domain",
                "fqdn",
                "long",
                "ip-address",
                "all-ip-addresses",
                "short",
                "yp",
                "nis",
            ],
        ),
        "grep" => Flags {
            count: true,
            ..flags(
                "EFGPiyvwxcLloqsbHhnTZzaIrRU",
                "efmABCdD",
                &[
                    "extended-regexp",
                    "fixed-strings",
                    "basic-regexp",
                    "perl-regexp",
                    "regexp",
                    "file",
                    "ignore-case",
                    "no-ignore-case",
                    "word-regexp",
                    "line-regexp",
                    "null-data",
                    "no-messages",
                    "invert-match",
                    "max-count",
                    "byte-offset",
                    "line-number",
                    "no-line-number",
                    "line-buffered",
                    "with-filename",
                    "no-filename",
                    "label",
                    "only-matching",
                    "quiet",
                    "silent",
                    "binary-files",
                    "text",
                    "directories",
                    "devices",
                    "recursive",
                    "dereference-recursive",
                    "include",
                    "exclude",
                    "exclude-from",
                    "exclude-dir",
                    "files-without-match",
                    "files-with-matches",
                    "count",
                    "initial-tab",
                    "null",
                    "before-context",
                    "after-context",
                    "context",
                    "color",
                    "colour",
                    "binary",
                ],
            )
        },
        // Not `--pre`, `--search-zip`/`-z` or `--hostname-bin`, which run programs.
        "rg" => flags(
            "abcFHhiIlLnNopqsSuUvwx0.",
            "ABCefgtTmjMEdr",
            &[
                "after-context",
                "before-context",
                "context",
                "regexp",
                "file",
                "glob",
                "iglob",
                "type",
                "type-not",
                "type-add",
                "max-count",
                "threads",
                "max-columns",
                "encoding",
                "replace",
                "max-depth",
                "max-filesize",
                "color",
                "colors",
                "sort",
                "sortr",
                "path-separator",
                "case-sensitive",
                "ignore-case",
                "smart-case",
                "fixed-strings",
                "word-regexp",
                "line-regexp",
                "invert-match",
                "count",
                "count-matches",
                "files",
                "files-with-matches",
                "files-without-match",
                "line-number",
                "no-line-number",
                "only-matching",
                "pretty",
                "heading",
                "no-heading",
                "with-filename",
                "no-filename",
                "hidden",
                "no-hidden",
                "no-ignore",
                "no-ignore-vcs",
                "no-ignore-dot",
                "no-ignore-global",
                "no-ignore-parent",
                "no-ignore-exclude",
                "follow",
                "multiline",
                "multiline-dotall",
                "json",
                "vimgrep",
                "column",
                "byte-offset",
                "null",
                "text",
                "trim",
                "quiet",
                "stats",
                "unrestricted",
                "max-columns-preview",
                "passthru",
                "no-messages",
                "type-list",
                "debug",
                "crlf",
                "pcre2",
                "auto-hybrid-regex",
                "engine",
                "binary",
                "no-config",
                "ignore-file",
                "one-file-system",
                "no-require-git",
                "block-buffered",
                "line-buffered",
                "field-match-separator",
                "field-context-separator",
                "context-separator",
                "no-unicode",
                "unicode",
                "include-zero",
                "mmap",
                "no-mmap",
                "glob-case-insensitive",
                "ignore-file-case-insensitive",
            ],
        ),
        // Not `-l`/`--paginate`, which runs `pr`.
        "diff" => flags(
            "abBcdeEfhHiknNpPqrsStTuvwyZ",
            "CDFILSUWxX",
            &[
                "normal",
                "brief",
                "report-identical-files",
                "context",
                "unified",
                "ed",
                "rcs",
                "side-by-side",
                "width",
                "left-column",
                "suppress-common-lines",
                "show-c-function",
                "show-function-line",
                "label",
                "expand-tabs",
                "initial-tab",
                "tabsize",
                "suppress-blank-empty",
                "new-file",
                "unidirectional-new-file",
                "ignore-case",
                "ignore-file-name-case",
                "no-ignore-file-name-case",
                "ignore-tab-expansion",
                "ignore-trailing-space",
                "ignore-space-change",
                "ignore-all-space",
                "ignore-blank-lines",
                "ignore-matching-lines",
                "text",
                "strip-trailing-cr",
                "recursive",
                "no-dereference",
                "exclude",
                "exclude-from",
                "starting-file",
                "from-file",
                "to-file",
                "minimal",
                "speed-large-files",
                "horizon-lines",
                "color",
                "palette",
                "old-line-format",
                "new-line-format",
                "unchanged-line-format",
                "line-format",
                "old-group-format",
                "new-group-format",
                "changed-group-format",
                "unchanged-group-format",
            ],
        ),
        _ => return None,
    })
}

/// Git subcommands that do not change the repository.
const READ_ONLY_GIT: [&str; 9] = [
    "status",
    "diff",
    "log",
    "show",
    "blame",
    "rev-parse",
    "ls-files",
    "describe",
    "shortlog",
];

/// Options of the read-only git subcommands. Short ones are read as taking
/// nothing unless git always gives them a value (`-S`, `-G`, `-L`, `-O`).
/// Not `--output`, `--ext-diff`, `--textconv` or `--show-signature`, which
/// write a file or run a configured program.
const GIT_FLAGS: Flags = Flags {
    short: "abcdefhilmnpqrstuvwxzBCDEFHIMNPRUW",
    value: "SGLO",
    long: &[
        "stat",
        "numstat",
        "shortstat",
        "dirstat",
        "name-only",
        "name-status",
        "raw",
        "patch",
        "no-patch",
        "summary",
        "patch-with-stat",
        "patch-with-raw",
        "compact-summary",
        "oneline",
        "graph",
        "decorate",
        "no-decorate",
        "all",
        "branches",
        "tags",
        "remotes",
        "abbrev-commit",
        "no-abbrev-commit",
        "abbrev",
        "full-index",
        "binary",
        "color",
        "no-color",
        "word-diff",
        "word-diff-regex",
        "color-words",
        "color-moved",
        "no-color-moved",
        "ignore-space-change",
        "ignore-all-space",
        "ignore-blank-lines",
        "ignore-space-at-eol",
        "ignore-cr-at-eol",
        "minimal",
        "patience",
        "histogram",
        "diff-algorithm",
        "find-renames",
        "find-copies",
        "no-renames",
        "relative",
        "text",
        "cached",
        "staged",
        "merge-base",
        "no-index",
        "exit-code",
        "quiet",
        "check",
        "no-ext-diff",
        "no-textconv",
        "unified",
        "inter-hunk-context",
        "function-context",
        "src-prefix",
        "dst-prefix",
        "no-prefix",
        "format",
        "pretty",
        "date",
        "since",
        "after",
        "until",
        "before",
        "author",
        "committer",
        "grep",
        "invert-grep",
        "all-match",
        "regexp-ignore-case",
        "extended-regexp",
        "fixed-strings",
        "perl-regexp",
        "max-count",
        "skip",
        "first-parent",
        "merges",
        "no-merges",
        "reverse",
        "follow",
        "topo-order",
        "date-order",
        "author-date-order",
        "left-right",
        "cherry-pick",
        "cherry-mark",
        "cherry",
        "boundary",
        "ancestry-path",
        "simplify-by-decoration",
        "full-history",
        "no-walk",
        "walk-reflogs",
        "children",
        "parents",
        "encoding",
        "notes",
        "no-notes",
        "expand-tabs",
        "no-expand-tabs",
        "log-size",
        "source",
        "use-mailmap",
        "mailmap",
        "numbered",
        "email",
        "group",
        "ignore-submodules",
        "submodule",
        "stat-width",
        "stat-name-width",
        "stat-count",
        "line-prefix",
        "output-indicator-new",
        "output-indicator-old",
        "output-indicator-context",
        "diff-filter",
        "pickaxe-all",
        "pickaxe-regex",
        "porcelain",
        "short",
        "long",
        "branch",
        "show-stash",
        "verbose",
        "untracked-files",
        "ignored",
        "column",
        "no-column",
        "ahead-behind",
        "no-ahead-behind",
        "renames",
        "null",
        "show-toplevel",
        "git-dir",
        "absolute-git-dir",
        "git-common-dir",
        "is-inside-work-tree",
        "is-inside-git-dir",
        "is-bare-repository",
        "is-shallow-repository",
        "show-cdup",
        "show-prefix",
        "abbrev-ref",
        "symbolic-full-name",
        "symbolic",
        "verify",
        "sq",
        "show-object-format",
        "git-path",
        "path-format",
        "default",
        "deleted",
        "modified",
        "others",
        "stage",
        "killed",
        "directory",
        "no-empty-directory",
        "unmerged",
        "exclude",
        "exclude-from",
        "exclude-standard",
        "error-unmatch",
        "full-name",
        "eol",
        "deduplicate",
        "contains",
        "candidates",
        "exact-match",
        "match",
        "always",
        "dirty",
        "broken",
        "root",
        "show-stats",
        "line-porcelain",
        "incremental",
        "contents",
        "progress",
        "no-progress",
        "ignore-rev",
        "ignore-revs-file",
        "show-name",
        "show-number",
        "show-email",
        "color-lines",
        "color-by-age",
    ],
    count: true,
};

/// `find` primaries that only test or print to stdout. Not `-exec`,
/// `-execdir`, `-ok`, `-okdir`, `-delete`, or the `-f*` ones that write a file.
const FIND_PRIMARIES: &[&str] = &[
    "-name",
    "-iname",
    "-path",
    "-ipath",
    "-wholename",
    "-iwholename",
    "-regex",
    "-iregex",
    "-regextype",
    "-lname",
    "-ilname",
    "-type",
    "-xtype",
    "-maxdepth",
    "-mindepth",
    "-newer",
    "-anewer",
    "-cnewer",
    "-mtime",
    "-mmin",
    "-atime",
    "-amin",
    "-ctime",
    "-cmin",
    "-used",
    "-size",
    "-perm",
    "-user",
    "-group",
    "-uid",
    "-gid",
    "-nouser",
    "-nogroup",
    "-links",
    "-inum",
    "-samefile",
    "-empty",
    "-readable",
    "-writable",
    "-executable",
    "-fstype",
    "-print",
    "-print0",
    "-printf",
    "-ls",
    "-prune",
    "-quit",
    "-true",
    "-false",
    "-not",
    "-and",
    "-or",
    "-a",
    "-o",
    "-depth",
    "-d",
    "-xdev",
    "-mount",
    "-follow",
    "-daystart",
    "-noleaf",
    "-ignore_readdir_race",
    "-noignore_readdir_race",
    "-L",
    "-H",
    "-P",
];

/// True when one subcommand cannot change anything: a read-only program
/// with only flags known to be harmless, no redirection that writes, and no
/// substitution that could smuggle something in. Anything it cannot
/// classify is not read-only.
pub fn is_read_only(cmd: &str) -> bool {
    let Some(words) = words(cmd) else {
        return false;
    };
    let Some((program, args)) = words.split_first() else {
        return false;
    };
    if program.kind != Kind::Exact {
        return false;
    }
    let language = crate::platform::shell::language();
    if language == Language::PowerShell && reads_only_cmdlet(&program.text) {
        return true;
    }
    match program.text.as_str() {
        // Nothing they are given can make them write or run anything.
        "echo" | "true" | "false" | "test" => true,
        "git" => git_reads(args),
        "find" => args.iter().all(|w| match w.kind {
            Kind::Unknown | Kind::LongFlag => false,
            Kind::Operands => true,
            // A value that starts with `-` (`-mtime -7`) is checked as a
            // primary too, and a number is never one.
            Kind::Exact => {
                !w.text.starts_with('-')
                    || FIND_PRIMARIES.contains(&w.text.as_str())
                    || w.text[1..].parse::<f64>().is_ok()
            }
        }),
        program => {
            let Some(allowed) = read_only_flags(program) else {
                return false;
            };
            let Some(operands) = operands(args, &allowed) else {
                return false;
            };
            match program {
                // `uniq in out` writes `out`.
                "uniq" => operands.len() <= 1,
                "hostname" => operands.is_empty(),
                _ => true,
            }
        }
    }
}

/// Cmdlets that change nothing whatever they are given. What they could be
/// given that runs, a block or an expression, makes a line unparseable.
fn reads_only_cmdlet(name: &str) -> bool {
    [
        "compare-object",
        "convertfrom-json",
        "convertto-json",
        "format-list",
        "format-table",
        "get-childitem",
        "get-command",
        "get-content",
        "get-date",
        "get-filehash",
        "get-item",
        "get-itemproperty",
        "get-location",
        "get-process",
        "measure-object",
        "out-string",
        "resolve-path",
        "select-object",
        "select-string",
        "sort-object",
        "split-path",
        "test-path",
        "write-output",
        "gci",
        "gc",
        "gi",
        "dir",
    ]
    .contains(&name.to_ascii_lowercase().as_str())
}

/// `git [-C dir] [--no-pager] <read-only subcommand> ...` with only
/// [`GIT_FLAGS`]. Every other global option is refused: `-c` and
/// `--config-env` can name a program (`core.fsmonitor`, `core.pager`) and
/// `--exec-path` moves where git finds its own.
fn git_reads(args: &[Word]) -> bool {
    let mut rest = args.iter();
    while let Some(word) = rest.next() {
        if word.kind != Kind::Exact {
            return false;
        }
        match word.text.as_str() {
            "-C" => {
                if rest.next().is_none_or(|dir| dir.kind != Kind::Exact) {
                    return false;
                }
            }
            "--no-pager" | "-P" | "--no-optional-locks" => {}
            sub => {
                return READ_ONLY_GIT.contains(&sub)
                    && operands(rest.as_slice(), &GIT_FLAGS).is_some();
            }
        }
    }
    false
}

/// The operands among `args`, or `None` when a word is a flag `allowed`
/// does not list, or could expand to one.
fn operands<'a>(args: &'a [Word], allowed: &Flags) -> Option<Vec<&'a Word>> {
    let mut operands = Vec::new();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        match word.kind {
            Kind::Unknown => return None,
            Kind::Operands => operands.push(word),
            Kind::LongFlag | Kind::Exact if word.text.starts_with("--") && word.text != "--" => {
                let long = &word.text[2..];
                let name = long.split_once('=').map_or(long, |(name, _)| name);
                if !allowed.long.contains(&name) {
                    return None;
                }
            }
            Kind::LongFlag => return None,
            Kind::Exact if word.text == "--" => {
                // The rest are operands, but each must still be one word.
                for word in words.by_ref() {
                    if word.kind == Kind::Unknown {
                        return None;
                    }
                    operands.push(word);
                }
            }
            Kind::Exact if !is_option(&word.text) => operands.push(word),
            Kind::Exact => {
                if !cluster_allowed(&word.text[1..], allowed) {
                    return None;
                }
            }
        }
    }
    Some(operands)
}

/// `cluster` (a short-flag word without its `-`) holds only flags `allowed`
/// lists, up to the first one whose value is the rest of the word.
fn cluster_allowed(cluster: &str, allowed: &Flags) -> bool {
    for c in cluster.chars() {
        if allowed.value.contains(c) {
            return true;
        }
        if !(allowed.short.contains(c) || allowed.count && c.is_ascii_digit()) {
            return false;
        }
    }
    true
}

/// `-x`, `--long` or `-`, the last being stdin rather than a file.
fn is_option(word: &str) -> bool {
    word.starts_with('-') && word != "-"
}

/// Some word in `args` is, or could expand to, one of the given options: a
/// letter of `short` anywhere in a `-abc` cluster, or a `--long` name or any
/// prefix of one, since GNU getopt reads `--out` as `--output`.
fn has_flag(args: &[Word], short: &str, long: &[&str]) -> bool {
    args.iter().any(|w| match w.kind {
        Kind::Unknown | Kind::LongFlag => true,
        Kind::Operands => false,
        Kind::Exact => match w.text.strip_prefix("--") {
            Some("") => false,
            Some(rest) => {
                let name = rest.split('=').next().unwrap_or(rest);
                long.iter().any(|l| l.starts_with(name))
            }
            None => w
                .text
                .strip_prefix('-')
                .is_some_and(|cluster| cluster.chars().any(|c| short.contains(c))),
        },
    })
}

/// How much the read-only check can know about one word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The program gets exactly this text.
    Exact,
    /// Zero or more words, none starting with `-`: a glob or `~` or a quoted
    /// variable after a literal start (`src/*.rs`, `~/x`, `"a$X"`).
    Operands,
    /// One or more words, each the same `--name=` and then something: the
    /// literal start fixes which flag it is (`--include=*.rs`).
    LongFlag,
    /// Anything at all, flags included (`$X` splits into words, `*` can
    /// match a file named `-delete`, `"$X"` can be `--output=f`).
    Unknown,
}

/// One word of a command with its quotes removed.
#[derive(Debug)]
struct Word {
    text: String,
    kind: Kind,
}

/// A word being read.
#[derive(Default)]
struct Scan {
    text: String,
    started: bool,
    lead: Option<char>,
    expands: bool,
    /// Expands before any literal character, so it can start with `-`.
    head_expands: bool,
    /// Holds an unquoted `$`, which word splitting can turn into many words.
    splits: bool,
    /// How much of `text` came before the first expansion.
    literal_len: Option<usize>,
}

impl Scan {
    fn literal(&mut self, c: char) {
        self.started = true;
        self.lead.get_or_insert(c);
        self.text.push(c);
    }

    fn expansion(&mut self, c: char, splits: bool) {
        if self.lead.is_none() {
            self.head_expands = true;
        }
        self.started = true;
        self.expands = true;
        self.splits |= splits;
        self.literal_len.get_or_insert(self.text.len());
        self.text.push(c);
    }

    fn word(self) -> Word {
        let kind = if !self.expands {
            Kind::Exact
        } else if !self.splits && !self.head_expands && self.lead != Some('-') {
            Kind::Operands
        } else if !self.splits
            && self.text.starts_with("--")
            && self
                .literal_len
                .is_some_and(|len| self.text[..len].contains('='))
        {
            Kind::LongFlag
        } else {
            Kind::Unknown
        };
        Word {
            text: self.text,
            kind,
        }
    }
}

/// The words of one subcommand, quotes removed and harmless redirections
/// (`< in`, `2>/dev/null`) dropped. `None` when it holds anything a word list
/// cannot describe: a substitution of any kind, a subshell, a separator, an
/// unclosed quote, or a redirection that writes a file.
fn words(cmd: &str) -> Option<Vec<Word>> {
    let chars: Vec<char> = cmd.chars().collect();
    let mut out = Vec::new();
    let mut scan = Scan::default();
    // `<` or `>` still waiting for the word it names.
    let mut redirect: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            ' ' | '\t' => finish(&mut scan, &mut redirect, &mut out)?,
            '\'' => {
                let len = chars[i + 1..].iter().position(|&q| q == '\'')?;
                scan.started = true;
                for &q in &chars[i + 1..i + 1 + len] {
                    scan.literal(q);
                }
                i += len + 1;
            }
            '"' => {
                scan.started = true;
                i += 1;
                loop {
                    match *chars.get(i)? {
                        '"' => break,
                        '\\' if matches!(chars.get(i + 1), Some('$' | '`' | '"' | '\\')) => {
                            scan.literal(chars[i + 1]);
                            i += 1;
                        }
                        '\\' if chars.get(i + 1) == Some(&'\n') => i += 1,
                        '$' if chars.get(i + 1) == Some(&'(') => return None,
                        '$' => scan.expansion('$', false),
                        '`' => return None,
                        q => scan.literal(q),
                    }
                    i += 1;
                }
            }
            '\\' => {
                let escaped = next?;
                if escaped != '\n' {
                    scan.literal(escaped);
                }
                i += 1;
            }
            '$' if next == Some('(') => return None,
            '$' if next == Some('"') => {}
            '$' if next == Some('\'') => {
                let (text, len) = ansi_quoted(&chars[i + 2..]);
                if chars.get(i + 1 + len) != Some(&'\'') {
                    return None;
                }
                scan.started = true;
                text.chars().for_each(|q| scan.literal(q));
                i += len + 1;
            }
            '$' => scan.expansion('$', true),
            '*' | '?' | '[' | '{' => scan.expansion(c, false),
            '~' if !scan.started => {
                scan.literal('~');
                scan.expands = true;
            }
            '`' | '(' | ')' | ';' | '&' | '|' | '\n' => return None,
            '<' | '>' => {
                if next == Some('(') {
                    return None;
                }
                // The digits of `2>` name a descriptor, not an argument.
                if scan.started && !scan.expands && scan.text.chars().all(|d| d.is_ascii_digit()) {
                    scan = Scan::default();
                }
                finish(&mut scan, &mut redirect, &mut out)?;
                let mut j = i;
                while chars.get(j) == Some(&c) {
                    j += 1;
                }
                if c == '>' && chars.get(j) == Some(&'|') {
                    j += 1;
                }
                // `>&`, `<&`, `<>`: descriptor games and read-write opens.
                if matches!(chars.get(j), Some('&' | '<' | '>')) || redirect.is_some() {
                    return None;
                }
                redirect = Some(c);
                i = j;
                continue;
            }
            _ => scan.literal(c),
        }
        i += 1;
    }
    finish(&mut scan, &mut redirect, &mut out)?;
    redirect.is_none().then_some(out)
}

/// End the word being read. A word a `<` names is dropped; one a `>` names
/// must be `/dev/null`.
fn finish(scan: &mut Scan, redirect: &mut Option<char>, out: &mut Vec<Word>) -> Option<()> {
    if !scan.started {
        return Some(());
    }
    let word = std::mem::take(scan).word();
    match redirect.take() {
        Some('>') if !(word.kind == Kind::Exact && word.text == "/dev/null") => return None,
        Some(_) => {}
        None => out.push(word),
    }
    Some(())
}

/// Programs that run other code: a shell, an interpreter, another machine. A
/// rule for `bash:*` or `python:*` is a rule for anything at all.
const RUNNERS: [&str; 30] = [
    "pwsh",
    "powershell",
    "cmd",
    "nu",
    "iex",
    "invoke-expression",
    "icm",
    "invoke-command",
    "start",
    "saps",
    "start-process",
    "wsl",
    "&",
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "ksh",
    "eval",
    "source",
    ".",
    "ssh",
    "su",
    "python",
    "python3",
    "node",
    "perl",
    "ruby",
    "parallel",
];

/// Wrappers [`program_words`] looks past.
const RUNS_WHAT_FOLLOWS: [&str; 17] = [
    "builtin", "coproc", "nohup", "time", "command", "setsid", "env", "exec", "nice", "timeout",
    "stdbuf", "ionice", "xargs", "sudo", "flock", "chrt", "trap",
];

/// `/bin/rm` is `rm`.
fn program_name(word: &str) -> &str {
    let word = word.trim_start_matches(['(', '{']);
    word.rsplit('/').next().unwrap_or(word)
}

/// True when what one subcommand does is in its arguments and not its first
/// word, so no rule may cover more than the text that was approved.
pub fn runs_another(cmd: &str) -> bool {
    let first = bare_words(cmd)
        .into_iter()
        .find(|word| !is_assignment(word))
        .unwrap_or_default();
    let language = crate::platform::shell::language();
    let first = plain_name(&first, language).unwrap_or(first);
    let first = program_name(&first);
    if RUNS_WHAT_FOLLOWS.contains(&first) || first == "doas" {
        return true;
    }
    let words = program_words(cmd);
    let plain = words.first().and_then(|word| plain_name(word, language));
    let program = plain
        .as_deref()
        .unwrap_or_else(|| words.first().map_or("", |word| program_name(word)));
    RUNNERS.contains(&program)
        || (program == "find"
            && words
                .iter()
                .any(|word| matches!(word.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")))
}

/// True when one subcommand is `rm` with anything to remove.
pub fn removes(cmd: &str) -> bool {
    let words = program_words(cmd);
    words.len() > 1 && {
        let plain = plain_name(&words[0], crate::platform::shell::language());
        plain.as_deref().unwrap_or(program_name(&words[0])) == "rm"
    }
}

/// True when one subcommand throws work away with no way back: a recursive
/// or forced `rm`, `git reset --hard`, a forced `git clean` or `git push`,
/// `find -delete`, and the disk tools. `sudo`, `xargs` and the other wrappers
/// in front are looked past. This reads the text, so it is a seat belt and not a sandbox: a
/// script that deletes is not seen.
pub fn is_destructive(cmd: &str) -> bool {
    let mut words = program_words(cmd);
    if let Some(first) = words.first_mut()
        && let Some(plain) = plain_name(first, crate::platform::shell::language())
    {
        *first = plain;
        // `-Recurse`, or any start of it
        words
            .iter_mut()
            .for_each(|word| word.make_ascii_lowercase());
    }
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let Some((program, rest)) = words.split_first() else {
        return false;
    };
    // `-rf` carries `r` and `f`; `--force` is itself.
    let flag = |short: char, long: &str| {
        rest.iter().any(|word| match word.strip_prefix("--") {
            Some(name) => name == long || name.starts_with(&format!("{long}-")),
            None => word.starts_with('-') && word.contains(short),
        })
    };
    match *program {
        "rm" => flag('r', "recursive") || flag('R', "recursive") || flag('f', "force"),
        "git" => match git_subcommand(rest.iter().copied()) {
            Some("reset") => rest.contains(&"--hard"),
            Some("clean" | "push") => flag('f', "force"),
            _ => false,
        },
        "find" => rest.contains(&"-delete"),
        "dd" | "shred" | "wipefs" => true,
        other => other.starts_with("mkfs"),
    }
}

/// The subcommand in the words after `git`. `-C` and `-c` take a value,
/// which is skipped: `git -C dir reset` is a `reset`.
fn git_subcommand<'a>(mut words: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    while let Some(word) = words.next() {
        if matches!(word, "-C" | "-c") {
            words.next();
        } else if !word.starts_with('-') {
            return Some(word);
        }
    }
    None
}

/// Programs `acceptEdits` runs without asking, because all they do is
/// create, move, copy or rewrite files inside the project.
const FILE_COMMANDS: [&str; 7] = ["mkdir", "touch", "rm", "rmdir", "mv", "cp", "sed"];

/// True when one subcommand is a [`FILE_COMMANDS`] program whose every
/// operand stays inside `cwd`. Operands that cannot be resolved by reading
/// them (`~`, `$VAR`, globs that climb out) are not inside.
pub fn is_file_command(cmd: &str, cwd: &std::path::Path) -> bool {
    is_file_command_in(cmd, cwd, &[])
}

/// [`is_file_command`] with more directories that count as inside.
pub fn is_file_command_in(cmd: &str, cwd: &std::path::Path, extra: &[std::path::PathBuf]) -> bool {
    is_file_command_as(cmd, cwd, extra, crate::platform::shell::language())
}

fn is_file_command_as(
    cmd: &str,
    cwd: &std::path::Path,
    extra: &[std::path::PathBuf],
    language: Language,
) -> bool {
    if cmd.contains(['$', '~']) {
        return false;
    }
    let mut cmd = strip_prefixes(cmd);
    if language != Language::Posix {
        // `-Destination:C:\x` and `a,b` hide paths from the check below, and
        // `HKLM:\x` is one that is not a file
        let hides = |word: &str| {
            let word = word.trim_start_matches(['"', '\'']);
            let drive = word.as_bytes().get(1) == Some(&b':');
            word.contains(',')
                || word.matches(':').count() > usize::from(drive)
                || (word.starts_with('-')
                    && !["-r", "-f", "-recurse", "-force"]
                        .contains(&word.to_ascii_lowercase().as_str()))
        };
        if reads_differently(&cmd) || cmd.split_whitespace().any(hides) {
            return false;
        }
        cmd = cmd.replace('\\', "/");
    }
    let Some(words) = words(&cmd) else {
        return false;
    };
    let Some((program, args)) = words.split_first() else {
        return false;
    };
    let operands = match program.text.as_str() {
        _ if program.kind != Kind::Exact => return false,
        "sed" => match sed_files(args) {
            Some(files) => files,
            None => return false,
        },
        // `-t dir` and `--suffix` name a destination the operands don't show.
        "cp" | "mv" if has_flag(args, "tS", &["target-directory", "suffix"]) => return false,
        name if FILE_COMMANDS.contains(&name) => {
            args.iter().filter(|w| !is_option(&w.text)).collect()
        }
        _ => return false,
    };
    operands.iter().all(|w| within(cwd, extra, &w.text))
}

/// The files a `sed` command edits, or `None` unless every script is
/// [`plain_sed`] and every option is one this check knows. `-f` reads a
/// script nothing here can see, and an `-i` suffix with a `/` puts the
/// backup in another directory.
fn sed_files(args: &[Word]) -> Option<Vec<&Word>> {
    let mut scripts = Vec::new();
    let mut files = Vec::new();
    let mut rest = args.iter();
    while let Some(word) = rest.next() {
        if matches!(word.kind, Kind::Unknown | Kind::LongFlag) {
            return None;
        }
        let text = word.text.as_str();
        if word.kind == Kind::Operands {
            files.push(word);
            continue;
        }
        if let Some(long) = text.strip_prefix("--").filter(|l| !l.is_empty()) {
            let (name, value) = long.split_once('=').unzip();
            match name.unwrap_or(long) {
                "expression" => scripts.push(match value {
                    Some(script) => script,
                    None => rest.next()?.text.as_str(),
                }),
                "in-place" if !value.is_some_and(|v| v.contains('/')) => {}
                "quiet" | "silent" | "regexp-extended" | "null-data" | "separate" | "posix"
                | "debug" | "sandbox" | "unbuffered" => {}
                _ => return None,
            }
        } else if let Some(cluster) = text.strip_prefix('-').filter(|c| !c.is_empty()) {
            for (at, flag) in cluster.char_indices() {
                let tail = &cluster[at + 1..];
                match flag {
                    'n' | 'E' | 'r' | 's' | 'z' | 'u' => {}
                    'i' if !tail.contains('/') => break,
                    'e' if tail.is_empty() => {
                        scripts.push(rest.next()?.text.as_str());
                        break;
                    }
                    'e' => {
                        scripts.push(tail);
                        break;
                    }
                    _ => return None,
                }
            }
        } else {
            files.push(word);
        }
    }
    if scripts.is_empty() {
        let script = files.first().filter(|w| w.kind == Kind::Exact)?;
        scripts.push(script.text.as_str());
        files.remove(0);
    }
    scripts.into_iter().all(plain_sed).then_some(files)
}

/// A sed script made only of `s`, `d` and `p` commands, each with an
/// optional address of line numbers, `$` or `/regex/`. `e`, `w`, `r` and the
/// `s` flags `e` and `w` run programs or touch files no operand names.
fn plain_sed(script: &str) -> bool {
    let s: Vec<char> = script.chars().collect();
    let mut i = 0;
    loop {
        while s.get(i).is_some_and(|c| c.is_whitespace() || *c == ';') {
            i += 1;
        }
        if i == s.len() {
            return true;
        }
        for _ in 0..2 {
            if s[i] == '/' {
                let Some(end) = past_delimiter(&s, i + 1, '/', true) else {
                    return false;
                };
                i = end;
            } else {
                while s.get(i).is_some_and(|c| c.is_ascii_digit() || *c == '$') {
                    i += 1;
                }
            }
            if s.get(i) != Some(&',') {
                break;
            }
            i += 1;
        }
        if s.get(i) == Some(&'!') {
            i += 1;
        }
        match s.get(i) {
            Some('d' | 'p') => i += 1,
            Some('s') => {
                let Some(&delim) = s.get(i + 1).filter(|d| !d.is_whitespace() && **d != '\\')
                else {
                    return false;
                };
                let Some(end) = past_delimiter(&s, i + 2, delim, true)
                    .and_then(|mid| past_delimiter(&s, mid, delim, false))
                else {
                    return false;
                };
                i = end;
                while s
                    .get(i)
                    .is_some_and(|c| "gpiImM".contains(*c) || c.is_ascii_digit())
                {
                    i += 1;
                }
            }
            _ => return false,
        }
        if !s.get(i).is_none_or(|c| c.is_whitespace() || *c == ';') {
            return false;
        }
    }
}

/// The index just past the next `delim` at or after `from` that no
/// backslash escapes. In a regex an unescaped `[` gives up: GNU sed reads
/// `[/]` as a bracket, so the delimiter inside it would end nothing.
fn past_delimiter(s: &[char], mut from: usize, delim: char, regex: bool) -> Option<usize> {
    while from < s.len() {
        match s[from] {
            '\\' => from += 2,
            '[' if regex => return None,
            c if c == delim => return Some(from + 1),
            _ => from += 1,
        }
    }
    None
}

/// `path`, resolved against `cwd` the way the kernel would walk it, is under
/// `cwd` or any directory in `extra`.
pub fn within(cwd: &std::path::Path, extra: &[std::path::PathBuf], path: &str) -> bool {
    let Some(target) = walked(&cwd.join(path)) else {
        return false;
    };
    std::iter::once(cwd)
        .chain(extra.iter().map(|dir| dir.as_path()))
        .any(|dir| walked(dir).is_some_and(|dir| target.starts_with(dir)))
}

/// Absolute `path` with every link followed and `..` applied to where the
/// link led. Components that do not exist yet are kept as written. `None` for
/// a link whose target cannot be resolved.
fn walked(path: &std::path::Path) -> Option<std::path::PathBuf> {
    use std::path::Component;
    let mut real = std::path::PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                real.pop();
            }
            Component::CurDir => {}
            other => {
                real.push(other.as_os_str());
                if real.symlink_metadata().is_ok_and(|meta| meta.is_symlink()) {
                    real = real.resolved().ok()?;
                }
            }
        }
    }
    Some(real)
}

/// True when the command line has a `cd` next to something that is not read
/// only: Claude Code will not guess which directory the rest runs in.
pub fn changes_directory(commands: &[String]) -> bool {
    commands
        .iter()
        .any(|cmd| strip_prefixes(cmd).split_whitespace().next() == Some("cd"))
}

fn is_assignment(word: &str) -> bool {
    match word.split_once('=') {
        Some((name, _)) => {
            !name.is_empty()
                && !name.starts_with(|c: char| c.is_ascii_digit())
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powershell_lines_that_read_differently_are_never_allowed() {
        for line in [
            "echo a`;rm x",
            "ls | % { rm $_ }",
            "ls | ForEach-Object Delete #\nrm x",
            r#"echo "C:\"; rm x"#,
            "echo (rm x)",
            "echo \u{2018}a; rm x\u{2019}",
            "git log --% | rm x",
            "echo hi\rrm x",
        ] {
            assert!(split_as(line, Language::PowerShell).unparseable, "{line}");
        }
        for line in [
            r"Get-Content src\main.rs",
            "git log -3 | sort",
            "git status; git diff",
            r"rm .\build",
        ] {
            assert!(!split_as(line, Language::PowerShell).unparseable, "{line}");
        }
    }

    #[test]
    fn powershell_deny_rules_see_inside_blocks_and_past_a_backslash() {
        for line in [
            "ls | % { rm x }",
            r#"echo "C:\"; rm x"#,
            "echo (rm x)",
            "echo hi\rrm x",
            "r`m x",
        ] {
            let commands = split_as(line, Language::PowerShell).commands;
            assert!(commands.iter().any(|c| c == "rm x"), "{line}: {commands:?}");
        }
    }

    #[test]
    fn a_powershell_redirect_names_the_file_it_writes() {
        let writes = |line| split_as(line, Language::PowerShell).writes;
        assert_eq!(writes(r"echo a > ..\x")[0].1.as_deref(), Some("../x"));
        assert!(writes("git log 2> $null").is_empty());
        assert_eq!(writes("git log > $nullify").len(), 1);
        assert_eq!(writes("git log > $null > x").len(), 2);
    }

    #[test]
    fn windows_spellings_have_one_name() {
        let plain = |name| plain_name(name, Language::PowerShell);
        assert_eq!(plain("Remove-Item").as_deref(), Some("rm"));
        assert_eq!(plain(r"C:\Git\bin\GIT.exe").as_deref(), Some("git"));
        assert_eq!(plain("git"), None);
        assert_eq!(plain_name("RM", Language::Posix), None);
    }

    #[test]
    fn powershell_file_commands_stay_inside() {
        let dir = tempfile::tempdir().unwrap();
        let inside = |cmd| is_file_command_as(cmd, dir.path(), &[], Language::PowerShell);
        assert!(inside(r"rm -Recurse build\out"));
        assert!(inside("mkdir a"));
        for cmd in [
            r"rm ..\x",
            r"cp a -Destination:C:\Windows",
            r"rm a,..\b",
            r"rm HKLM:\Software\x",
            r"rm C:\Windows\x",
        ] {
            assert!(!inside(cmd), "{cmd}");
        }
    }

    fn cmds(line: &str) -> Vec<String> {
        split(line).commands
    }

    #[test]
    fn splits_on_every_operator() {
        assert_eq!(
            cmds("a && b || c ; d | e |& f & g\nh"),
            ["a", "b", "c", "d", "e", "f", "g", "h"]
        );
    }

    #[test]
    fn quotes_hide_operators() {
        assert_eq!(
            cmds(r#"echo "a && b" 'c ; d'"#),
            [r#"echo "a && b" 'c ; d'"#]
        );
    }

    #[cfg(unix)]
    #[test]
    fn substitutions_are_commands_too() {
        let parts = split("echo $(rm x) `ls`");
        assert!(parts.commands.contains(&"rm x".to_string()));
        assert!(parts.commands.contains(&"ls".to_string()));
        assert!(!parts.unparseable);
        let parts = split(r#"echo "$(rm x)""#);
        assert!(parts.commands.contains(&"rm x".to_string()));
        let parts = split("diff <(rm x) >(rm y)");
        assert!(parts.commands.contains(&"rm x".to_string()));
        assert!(parts.commands.contains(&"rm y".to_string()));
    }

    #[test]
    fn a_dangling_operator_or_open_quote_is_unparseable() {
        assert!(split("a &&").unparseable);
        assert!(split("echo 'oops").unparseable);
        assert!(split("echo $(oops").unparseable);
        assert!(!split("a && b").unparseable);
    }

    #[test]
    fn read_only_commands_are_recognised() {
        for yes in [
            "echo hi",
            "ls -la",
            "git status",
            "git -C x diff --stat",
            "find . -name x",
            "cat a b",
        ] {
            assert!(is_read_only(yes), "{yes}");
        }
        for no in [
            "touch x",
            "echo hi > out",
            "echo $(rm x)",
            "git push",
            "git commit -m x",
            "find . -delete",
            "find . -exec rm {} ;",
            "rm -rf x",
            "",
        ] {
            assert!(!is_read_only(no), "{no}");
        }
    }

    #[test]
    fn read_only_sees_through_quotes_substitutions_and_write_flags() {
        for no in [
            "cat <(touch x)",
            "diff <(ls) >(tee x)",
            "cat <> x",
            "echo hi >| x",
            "cat x 2>out",
            "find . '-exec' rm {} +",
            r"find . \-delete",
            r#"find . -ex"ec" rm {} +"#,
            "find . -okdir rm {} +",
            "find . -fprint0 out",
            "find . -fls out",
            "find . $X",
            "sort -o out in",
            "sort -uo out in",
            "sort --output=out in",
            "sort --out=out in",
            "sort --compress-program=sh in",
            "sort $X in",
            "git diff --output=out",
            "git log --output out",
            "git -c core.fsmonitor=./x status",
            "git --config-env=core.pager=X log",
            "git --exec-path=/tmp status",
            "git -C $D status",
            "git $SUB",
            "git log \"$REV\"",
            "uniq in out",
            "uniq -c in out",
            "tree -o out",
            "tree -R",
            "file -C -m x",
            "date -s now",
            "date --set=now",
            "hostname evil",
            "hostname -F f",
            "rg --pre=sh x",
            "rg --hostname-bin=sh x",
            "rg x \"$F\"",
            // `"$F"` can be any flag at all.
            "cat \"$F\"",
        ] {
            assert!(!is_read_only(no), "{no}");
        }
        for yes in [
            "grep '>' file",
            "grep -n 'a|b' file",
            "cat < in",
            "ls 2>/dev/null",
            "git log --oneline -5",
            "git -C /x --no-pager diff --stat",
            "git show HEAD@{1}",
            "sort -u in",
            "sort -t, -k2 in",
            "uniq -c in",
            "rg foo src/*.rs ~/notes",
            "rg --pretty foo",
            "find . -name '*.rs' -type f",
            "date +%s",
            "hostname -f",
            "tree -L 2",
            "file -b x",
            "echo $HOME",
            "cat \"a$F\"",
        ] {
            assert!(is_read_only(yes), "{yes}");
        }
    }

    #[test]
    fn an_unknown_or_shortened_flag_asks() {
        for no in [
            "ls --frobnicate",
            "cat -Z x",
            "ls --al",
            "sort --rev in",
            "grep --colour-me x f",
            "git log --frobnicate",
            "git diff --ext-diff",
            "git log --show-signature",
            "diff -l a b",
            "file -p x",
            "rg -z foo",
            "find . -newerXY x",
            "head -x f",
        ] {
            assert!(!is_read_only(no), "{no}");
        }
        for yes in [
            "head -n5 f",
            "head -5 f",
            "tail -n +3 f",
            "grep -rn --include=*.rs foo .",
            "grep -A3 -e -x f",
            "sort -k2,2n -t, f",
            "git log -n5 --stat -- src",
            "git diff -U3 --name-only HEAD~1",
            "git log -S foo --oneline",
            "find . -mtime -7 -type f -o -name '*.rs' -print",
            "find . ! \\( -name a \\) -perm -644",
            "date -Iseconds",
            "uniq -f1 in",
            "ls -la --color=auto",
            "wc -l -- -odd-name",
        ] {
            assert!(is_read_only(yes), "{yes}");
        }
    }

    #[test]
    fn commands_that_throw_work_away_are_destructive() {
        for yes in [
            "rm -rf build",
            "rm -r build",
            "rm -f a.txt",
            "rm --recursive --force x",
            "sudo rm -rf /",
            "FOO=1 timeout 5 rm -fr x",
            "xargs -0 rm -rf",
            "git reset --hard HEAD~1",
            "git -C sub reset --hard",
            "git clean -fd",
            "git push --force-with-lease origin main",
            "git push -f",
            r"\rm -rf build",
            r#""rm" -rf build"#,
            "setsid rm -rf build",
            "stdbuf -oL rm -rf build",
            ">/dev/null rm -rf build",
            "find . -name '*.o' -delete",
            "dd if=/dev/zero of=disk.img",
            "mkfs.ext4 /dev/sdb1",
        ] {
            assert!(is_destructive(yes), "{yes}");
        }
        for no in [
            "rm a.txt",
            "rmdir empty",
            "git reset HEAD a.txt",
            "git clean -n",
            "git push origin main",
            "git commit -m 'rm -rf'",
            "echo rm -rf build",
            "cargo build --release",
            "find . -name '*.o'",
            "",
        ] {
            assert!(!is_destructive(no), "{no}");
        }
    }

    #[test]
    fn prefixes_and_wrappers_are_stripped() {
        assert_eq!(strip_prefixes("FOO=1 BAR=2 rm x"), "rm x");
        assert_eq!(strip_prefixes("timeout 5 rm x"), "rm x");
        assert_eq!(strip_prefixes("timeout 5s rm x"), "rm x");
        assert_eq!(strip_prefixes("timeout 1.5m rm x"), "rm x");
        assert_eq!(strip_prefixes("nice -n 5 time rm x"), "rm x");
        assert_eq!(strip_prefixes("rm FOO=1"), "rm FOO=1");
    }

    #[cfg(unix)]
    #[test]
    fn a_quoted_paren_does_not_end_a_substitution() {
        let parts = split(r#"echo $(printf "(" ; rm x)"#);
        assert!(parts.commands.contains(&"rm x".to_string()), "{parts:?}");
        assert!(!parts.unparseable);
    }

    #[test]
    fn unwrapped_finds_the_program() {
        for line in [
            "(rm x)",
            "{ rm x",
            "then rm x",
            "env rm x",
            "exec rm x",
            "env -u HOME A=1 rm x",
            "( FOO=1 exec -a y rm x )",
        ] {
            assert_eq!(unwrapped(line), "rm x", "{line}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_project_is_not_inside_it() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, project.join("out")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("gone"), project.join("dangling")).unwrap();
        std::os::unix::fs::symlink(project.join("src"), project.join("alias")).unwrap();

        for path in ["out/x", "out", "dangling", "out/../project/../x"] {
            assert!(!within(&project, &[], path), "{path}");
        }
        for path in ["src/new.rs", "alias/new.rs", "new/dir/file"] {
            assert!(within(&project, &[], path), "{path}");
        }
        assert!(within(&project, std::slice::from_ref(&outside), "out/x"));
    }
}
