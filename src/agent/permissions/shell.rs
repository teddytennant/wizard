//! Shell command text, split far enough for permission rules.
//!
//! Rules match command text, not a parsed program, and a rule is only as good
//! as the text it can see. So the splitter is conservative in the direction
//! that matters: a deny or ask rule gets to look at every piece it can find
//! (each subcommand, and whatever sits inside `$(...)`, `<(...)`, `>(...)`
//! and backticks), and an allow rule must cover every piece or it does not
//! apply at all.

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
}

/// Split `line` on shell separators outside quotes, and descend into command
/// substitutions.
pub fn split(line: &str) -> Parts {
    let mut parts = Parts {
        commands: Vec::new(),
        unparseable: false,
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
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match quote {
            Some(q) => {
                if c == '\\' && q == '"' && i + 1 < chars.len() {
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
                if c == q {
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
                if c == '\'' || c == '"' {
                    quote = Some(c);
                    current.push(c);
                } else if matches!(c, '$' | '<' | '>') && chars.get(i + 1) == Some(&'(') {
                    i = take_substitution(&chars, i, &mut current, parts, depth);
                    continue;
                } else if c == '`' {
                    i = take_backticks(&chars, i, &mut current, parts, depth);
                    continue;
                } else if let Some(op) = operator_at(&chars, i) {
                    flush(&mut current, parts);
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
    flush(&mut current, parts);
}

fn operator_at(chars: &[char], i: usize) -> Option<&'static str> {
    SEPARATORS.iter().copied().find(|op| {
        op.chars()
            .enumerate()
            .all(|(k, oc)| chars.get(i + k) == Some(&oc))
    })
}

fn flush(current: &mut String, parts: &mut Parts) {
    let trimmed = current.trim();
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
    let mut i = start + 1;
    while i < chars.len() {
        match chars[i] {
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

/// Programs that only read, whatever flags they get. Claude Code runs these
/// without asking in every mode that would otherwise ask, and so does
/// Wizard's `dontAsk`: a compound like `touch x && echo done` needs a rule
/// for `touch` and none for `echo`. Programs that read unless given a
/// particular flag are checked in [`is_read_only`].
const READ_ONLY: [&str; 29] = [
    "echo", "pwd", "ls", "cat", "head", "tail", "wc", "grep", "which", "whoami", "uname", "true",
    "false", "stat", "du", "df", "printenv", "cut", "tr", "diff", "basename", "dirname",
    "realpath", "id", "nl", "seq", "cd", "type", "test",
];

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

/// `find` actions that write or run something.
const FIND_ACTIONS: [&str; 9] = [
    "-exec", "-execdir", "-ok", "-okdir", "-delete", "-fls", "-fprint", "-fprint0", "-fprintf",
];

/// True when one subcommand cannot change anything: a read-only program,
/// with no redirection that writes, no substitution that could smuggle
/// something in, and no flag that makes it write or run a program. Anything
/// it cannot classify is not read-only.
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
    match program.text.as_str() {
        "git" => git_reads(args),
        "find" => !args.iter().any(|w| {
            w.kind == Kind::Unknown
                || (w.kind == Kind::Exact && FIND_ACTIONS.contains(&w.text.as_str()))
        }),
        "sort" => !has_flag(args, "o", &["output", "compress-program"]),
        "rg" => !has_flag(args, "", &["pre", "hostname-bin"]),
        "date" => !has_flag(args, "s", &["set"]),
        "file" => !has_flag(args, "C", &["compile"]),
        "tree" => !has_flag(args, "oR", &[]),
        // `uniq in out` writes `out`.
        "uniq" => {
            args.iter().all(|w| w.kind == Kind::Exact)
                && args.iter().filter(|w| !is_option(&w.text)).count() <= 1
        }
        // `hostname name` sets it.
        "hostname" => {
            args.iter()
                .all(|w| w.kind == Kind::Exact && is_option(&w.text))
                && !has_flag(args, "Fb", &["file", "boot"])
        }
        other => READ_ONLY.contains(&other),
    }
}

/// `git [-C dir] [--no-pager] <read-only subcommand> ...` with no
/// `--output`. Every other global option is refused: `-c` and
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
                return READ_ONLY_GIT.contains(&sub) && !has_flag(rest.as_slice(), "", &["output"]);
            }
        }
    }
    false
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
        Kind::Unknown => true,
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
        self.text.push(c);
    }

    fn word(self) -> Word {
        let kind = if !self.expands {
            Kind::Exact
        } else if !self.splits && !self.head_expands && self.lead != Some('-') {
            Kind::Operands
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
    if cmd.contains(['$', '~']) {
        return false;
    }
    let Some(words) = words(&strip_prefixes(cmd)) else {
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
        if word.kind == Kind::Unknown {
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

/// `path`, resolved against `cwd` with `..` folded away, is under `cwd` or
/// any directory in `extra`.
pub fn within(cwd: &std::path::Path, extra: &[std::path::PathBuf], path: &str) -> bool {
    use std::path::Component;
    let joined = cwd.join(path);
    let mut folded = std::path::PathBuf::new();
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                folded.pop();
            }
            Component::CurDir => {}
            other => folded.push(other.as_os_str()),
        }
    }
    folded.starts_with(cwd) || extra.iter().any(|dir| folded.starts_with(dir))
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
            "cat \"$F\"",
        ] {
            assert!(is_read_only(yes), "{yes}");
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
}
