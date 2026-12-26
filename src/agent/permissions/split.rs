//! A shell command line taken apart into the commands it runs.
//!
//! This reads what `sh` and `bash` read before they run anything: quotes,
//! comments, here-documents, `${…}`, `$(…)`, backticks and the odd `)` of a
//! `case`. Getting one of them wrong hides a command from every rule, so where
//! the text ends in the middle of one, or shells disagree, it says
//! [`Parts::unparseable`] and the rules take that for the worst.

use super::shell::{bare_words, is_assignment, program_name, program_words};
use crate::platform::shell::Language;

/// Operators that end one command and start another.
const SEPARATORS: [&str; 7] = ["&&", "||", "|&", ";", "|", "&", "\n"];

/// How deep substitutions, quotes and `${…}` may nest.
const DEEPEST: usize = 24;

/// How far to look for the ends of `((…))`s, all together.
const ARITHMETIC: usize = 1 << 16;

/// Programs that run what they are fed as commands. One of these anywhere in
/// the line makes every here-document in it a script.
const FED: [&str; 10] = [
    "sh", "bash", "zsh", "dash", "ksh", "fish", "eval", "ssh", "parallel", "busybox",
];

/// Others that do, whose names are words people write: only as the program.
const FED_AS_PROGRAM: [&str; 5] = [".", "source", "su", "at", "batch"];

/// A command line broken into the commands it runs.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Parts {
    /// Each subcommand, trimmed, in order, without comments and with the
    /// here-documents it reads. Includes commands found inside substitutions.
    pub commands: Vec<String>,
    /// True when the text could not be split with confidence (an unclosed
    /// quote or substitution, a dangling `&&` or `||`). An allow rule must
    /// not approve such a command, and a deny rule has to.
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
pub(super) fn split_as(line: &str, language: Language) -> Parts {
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
                // or a comment or a here-document hides what is after it
                '#' | '<' => ' ',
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
pub(super) fn reads_differently(line: &str) -> bool {
    let chars: Vec<char> = line.chars().collect();
    line.contains("--%")
        || chars.iter().enumerate().any(|(i, &c)| {
            let next = chars.get(i + 1).copied();
            match c {
                '`' | '{' | '}' | '(' | ')' | '@' | '#' | '<' | '%' | '^' => true,
                '\\' => !next.is_some_and(|n| n.is_alphanumeric() || "._-*".contains(n)),
                '\r' => next != Some('\n'),
                '\u{2013}'..='\u{2015}' | '\u{2018}'..='\u{201e}' => true,
                ' ' | '\t' | '\n' => false,
                c => c.is_whitespace() || c.is_control(),
            }
        })
}

fn split_posix(line: &str) -> Parts {
    let mut found = Found::default();
    Lexer::over(line, 0, &mut found).commands(End::OfText);
    let mut next = 0;
    while let Some(body) = found.bodies.get(next) {
        next += 1;
        let on_its_line = &found.pieces[body.pieces.clone()];
        // Inside `bash -c "$(cat <<EOF…)"` the shell comes after it.
        let fed = on_its_line.iter().any(Piece::runs_input);
        let near = fed || body.nested && found.pieces.iter().any(Piece::runs_input);
        // It may be written to a file that a later command runs.
        if !near && !found.pieces.iter().any(Piece::runs_input) {
            continue;
        }
        let (text, readable) = (body.text.clone(), !found.unparseable);
        // a script can hold here-documents of its own, but not for ever
        Lexer::over(&text, next, &mut found).commands(End::OfText);
        // Prose for a file is no script, and need not be readable as one.
        found.unparseable &= near || !readable;
    }
    Parts {
        writes: found
            .writes
            .into_iter()
            .map(|(piece, target)| (found.pieces[piece].text.clone(), target))
            .collect(),
        commands: found.pieces.into_iter().map(|piece| piece.text).collect(),
        unparseable: found.unparseable,
    }
}

/// Stands for the first substitution in [`Piece::bare`]; the next one is one
/// up. These are characters nobody uses.
const INSIDE: u32 = 0xE000;
const INSIDES: usize = 0x1900;

/// `cmd`, one of [`Parts::commands`], as text whose spaces and quotes are its
/// own, and what is `inside` its substitutions, for [`Flat::restore`].
pub(super) struct Flat {
    pub text: String,
    inside: Vec<String>,
}

pub(super) fn flat(cmd: &str) -> Flat {
    let mut found = Found::default();
    Lexer::over(cmd, 0, &mut found).commands(End::OfText);
    match found.outermost {
        Some(piece) => {
            let piece = found.pieces.swap_remove(piece);
            Flat {
                text: piece.bare,
                inside: piece.inside,
            }
        }
        None => Flat {
            text: cmd.to_string(),
            inside: Vec::new(),
        },
    }
}

/// Whether `c` is where a substitution was.
pub(super) fn is_inside(c: char) -> bool {
    (INSIDE..INSIDE + INSIDES as u32).contains(&(c as u32))
}

impl Flat {
    /// `word`, taken from the text, with the substitutions back in it.
    pub fn restore(&self, word: &str) -> String {
        let mut out = String::with_capacity(word.len());
        for c in word.chars() {
            let at = (c as u32).wrapping_sub(INSIDE) as usize;
            match self.inside.get(at) {
                Some(inside) => out.push_str(inside),
                None => out.push(c),
            }
        }
        out
    }
}

#[derive(Default)]
struct Found {
    pieces: Vec<Piece>,
    /// The first piece that is inside nothing.
    outermost: Option<usize>,
    bodies: Vec<Body>,
    writes: Vec<(usize, Option<String>)>,
    unparseable: bool,
}

/// What a here-document holds.
struct Body {
    text: String,
    /// The pieces of the line it is for.
    pieces: std::ops::Range<usize>,
    /// It is inside a substitution.
    nested: bool,
}

/// One subcommand.
#[derive(Default)]
struct Piece {
    text: String,
    /// See [`flat`].
    bare: String,
    inside: Vec<String>,
}

impl Piece {
    fn push(&mut self, c: char) {
        self.text.push(c);
        self.bare.push(c);
    }

    fn extend(&mut self, chars: &[char]) {
        self.text.extend(chars);
        self.bare.extend(chars);
    }

    fn substitution(&mut self, chars: &[char]) {
        self.text.extend(chars);
        if self.inside.len() < INSIDES {
            let stands = char::from_u32(INSIDE + self.inside.len() as u32);
            self.bare.extend(stands);
            self.inside.push(chars.iter().collect());
        }
    }

    /// The command runs what it is fed, or may.
    fn runs_input(&self) -> bool {
        let words = program_words(&self.bare);
        words.first().is_some_and(|first| {
            FED_AS_PROGRAM.contains(&program_name(first))
                || first.starts_with(|c| c == '$' || is_inside(c))
        }) || bare_words(&self.bare)
            .iter()
            .any(|word| FED.contains(&program_name(word)))
    }
}

/// A `<<word` whose text starts on the next line.
struct Heredoc {
    word: String,
    /// `<<-`: tabs before a line are no part of it.
    tabs: bool,
    /// The word was quoted, so nothing in the text is expanded.
    literal: bool,
    /// The piece that reads it, once that has ended.
    piece: Option<usize>,
}

/// Where a run of commands ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    OfText,
    /// At the `)` of a substitution.
    Paren,
    /// The same for `$((…))`, where `#` and `<<` are operators.
    Arithmetic,
}

struct Lexer<'a> {
    chars: Vec<char>,
    at: usize,
    depth: usize,
    /// What is left of [`ARITHMETIC`].
    budget: usize,
    /// The text was between backticks.
    backticks: bool,
    found: &'a mut Found,
}

impl<'a> Lexer<'a> {
    fn over(text: &str, depth: usize, found: &'a mut Found) -> Self {
        Lexer {
            chars: text.chars().collect(),
            at: 0,
            depth,
            budget: ARITHMETIC,
            backticks: false,
            found,
        }
    }

    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn skip(&mut self, count: usize) {
        self.at = (self.at + count).min(self.chars.len());
    }

    /// Stop here: what is left cannot be told apart from what is quoted.
    fn give_up(&mut self) {
        self.found.unparseable = true;
        self.at = self.chars.len();
    }

    /// Read one level down with `read`, unless that is too deep to be honest.
    fn deeper(&mut self, read: impl FnOnce(&mut Self)) {
        if self.depth >= DEEPEST {
            return self.give_up();
        }
        self.depth += 1;
        read(self);
        self.depth -= 1;
    }

    /// Commands up to `end`, whose `)` is read too.
    fn commands(&mut self, end: End) {
        if self.depth > DEEPEST {
            return self.give_up();
        }
        let mut piece = Piece::default();
        let mut writes = Vec::new();
        let mut heredocs: Vec<Heredoc> = Vec::new();
        // For each `(` that is open, how many `case`s are inside it: the `)`
        // of a pattern closes nothing.
        let mut cases = vec![0usize];
        // Where a `((…))` ends.
        let mut arithmetic = if end == End::Arithmetic {
            usize::MAX
        } else {
            0
        };
        // A `#` here starts a comment.
        let mut fresh = true;
        let mut dangling = false;
        let mut line = self.found.pieces.len();
        loop {
            let next = self.peek(0);
            if !fresh && next.is_none_or(|c| " \t\n;&|()<>".contains(c)) {
                let open = cases.last_mut().expect("one is always open");
                match keyword(&piece.bare) {
                    Some("case") => *open += 1,
                    Some("esac") => *open = open.saturating_sub(1),
                    _ => {}
                }
            }
            let Some(c) = next else {
                self.found.unparseable |= end != End::OfText;
                break;
            };
            let in_arithmetic = self.at < arithmetic;
            if !(blank(c) || c == '#' && fresh) {
                dangling = false;
            }
            let was_fresh = std::mem::replace(&mut fresh, false);
            match c {
                '\\' => {
                    if self.peek(1) == Some('\n') {
                        fresh = was_fresh;
                    } else {
                        piece.push(c);
                        piece.text.extend(self.peek(1));
                        piece.bare.extend(self.peek(1));
                    }
                    self.skip(2);
                }
                '#' if was_fresh => {
                    if in_arithmetic {
                        // `dash` has no `((…))` and takes this for a comment.
                        self.found.unparseable = true;
                    }
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                    fresh = true;
                }
                '\'' | '"' | '$' | '`' => {
                    self.found.unparseable |= in_arithmetic && c == '\'';
                    let lines = self.at;
                    self.word_part(&mut piece, false);
                    if !heredocs.is_empty() && self.chars[lines..self.at].contains(&'\n') {
                        // Shells differ on whether the text started in there.
                        self.found.unparseable = true;
                    }
                }
                '<' | '>' if self.peek(1) == Some('(') => self.substitution(&mut piece),
                '<' if !in_arithmetic && self.peek(1) == Some('<') && self.peek(2) != Some('<') => {
                    heredocs.extend(self.heredoc(&mut piece));
                }
                '<' | '>' | '&' if c != '&' || self.peek(1) == Some('>') => {
                    let ampersand = usize::from(c == '&');
                    let (to, write) = redirection(&self.chars, self.at + ampersand);
                    piece.extend(&self.chars[self.at..to]);
                    writes.extend(write);
                    self.at = to;
                    fresh = true;
                }
                '(' if !in_arithmetic && gets_array(&piece.bare) => {
                    let lines = self.at;
                    self.array(&mut piece);
                    if !heredocs.is_empty() && self.chars[lines..self.at].contains(&'\n') {
                        self.found.unparseable = true;
                    }
                }
                '(' => {
                    if was_fresh && !in_arithmetic {
                        arithmetic = arithmetic.max(self.arithmetic_end().unwrap_or(0));
                    }
                    cases.push(0);
                    piece.push(c);
                    self.at += 1;
                    fresh = true;
                }
                ')' => {
                    self.at += 1;
                    fresh = true;
                    let pattern = cases.last().is_some_and(|open| *open > 0);
                    if !pattern && cases.len() == 1 {
                        if end != End::OfText {
                            break;
                        }
                        self.found.unparseable = true;
                    } else if !pattern {
                        cases.pop();
                    }
                    piece.push(c);
                    if pattern {
                        piece.push(' '); // what it runs is a word of its own
                    }
                }
                _ => {
                    if let Some(op) = operator_at(&self.chars, self.at) {
                        self.flush(&mut piece, &mut writes, &mut heredocs);
                        dangling = op == "&&" || op == "||";
                        self.at += op.len();
                        fresh = true;
                        if op == "\n" {
                            let pieces = line..self.found.pieces.len();
                            for heredoc in heredocs.drain(..) {
                                self.body(heredoc, end, pieces.clone());
                            }
                            line = self.found.pieces.len();
                        }
                    } else {
                        fresh = blank(c);
                        piece.push(c);
                        self.at += 1;
                    }
                }
            }
        }
        self.found.unparseable |= dangling || cases != [0];
        self.flush(&mut piece, &mut writes, &mut heredocs);
        // A here-document that never starts is empty to some and an error to others.
        self.found.unparseable |= !heredocs.is_empty();
    }

    fn flush(
        &mut self,
        piece: &mut Piece,
        writes: &mut Vec<Option<String>>,
        heredocs: &mut [Heredoc],
    ) {
        let done = std::mem::take(piece);
        let text = done.text.trim_matches(blank);
        if text.is_empty() {
            return;
        }
        let index = self.found.pieces.len();
        self.found.pieces.push(Piece {
            text: text.to_string(),
            bare: done.bare,
            inside: done.inside,
        });
        if self.depth == 0 {
            self.found.outermost.get_or_insert(index);
        }
        self.found
            .writes
            .extend(writes.drain(..).map(|target| (index, target)));
        for heredoc in heredocs.iter_mut() {
            heredoc.piece.get_or_insert(index);
        }
    }

    /// One quoted string, expansion or substitution. `quoted` is inside `"…"`.
    fn word_part(&mut self, piece: &mut Piece, quoted: bool) {
        match (self.peek(0), self.peek(1)) {
            (Some('\''), _) if !quoted => {
                let from = self.at;
                self.at += 1;
                while self.peek(0).is_some_and(|c| c != '\'') {
                    self.at += 1;
                }
                self.closing(from, piece);
            }
            // `$'…'`, where a backslash escapes a quote too
            (Some('$'), Some('\'')) if !quoted => {
                let from = self.at;
                self.skip(2);
                while let Some(c) = self.peek(0).filter(|c| *c != '\'') {
                    self.skip(if c == '\\' { 2 } else { 1 });
                }
                self.closing(from, piece);
            }
            (Some('"'), _) => {
                piece.push('"');
                self.at += 1;
                self.deeper(|lexer| lexer.until('"', true, false, piece));
            }
            (Some('$'), Some('(')) => self.substitution(piece),
            (Some('$'), Some('{')) => self.parameter(piece, quoted),
            // `$$` is a number, whatever comes after it
            (Some('$'), Some('$')) => self.take(2, piece),
            (Some('`'), _) => self.backticks(piece, quoted),
            _ => self.take(1, piece),
        }
    }

    fn take(&mut self, count: usize, piece: &mut Piece) {
        let from = self.at;
        self.skip(count);
        piece.extend(&self.chars[from..self.at]);
    }

    /// The quote at `at` ends the string that began at `from`.
    fn closing(&mut self, from: usize, piece: &mut Piece) {
        self.found.unparseable |= self.at >= self.chars.len();
        self.skip(1);
        piece.extend(&self.chars[from..self.at]);
    }

    /// The inside of `"…"` or `${…}`, and what closes it. `singles` is
    /// whether `'` quotes in there.
    fn until(&mut self, close: char, quoted: bool, singles: bool, piece: &mut Piece) {
        loop {
            match self.peek(0) {
                None => return self.give_up(),
                Some(c) if c == close => return self.take(1, piece),
                Some('\\') => self.take(2, piece),
                Some('\'') if singles => self.word_part(piece, false),
                Some('\'') if close == '}' => self.either_way(piece),
                Some('$') if singles && self.peek(1) == Some('\'') => self.word_part(piece, false),
                Some('<' | '>') if !quoted && self.peek(1) == Some('(') => {
                    self.substitution(piece);
                }
                Some('"' | '$' | '`') => self.word_part(piece, quoted),
                Some(_) => self.take(1, piece),
            }
        }
    }

    /// The `'` here is in `"${x:-…}"`. Bash looks for the `}` past the next one, and `sh`
    /// takes it for a letter, so what is between them has to read the same both ways.
    fn either_way(&mut self, piece: &mut Piece) {
        let rest = &self.chars[self.at + 1..];
        match rest.iter().position(|c| "'\"$`\\}".contains(*c)) {
            Some(len) if rest[len] == '\'' => self.take(len + 2, piece),
            _ => self.give_up(),
        }
    }

    /// `${…}`. A `'` in it quotes, except in `"${x:-it's}"` ([`Self::either_way`]).
    fn parameter(&mut self, piece: &mut Piece, quoted: bool) {
        let mut ahead = 2;
        if matches!(self.peek(ahead), Some('!' | '#')) {
            ahead += 1;
        }
        while self
            .peek(ahead)
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            ahead += 1;
        }
        if ahead == 2 {
            match self.peek(ahead) {
                // `${ rm x; }` and `${|rm x; }` run it, in a new enough bash
                Some(c) if c.is_whitespace() || c == '|' => self.found.unparseable = true,
                _ => ahead += 1,
            }
        }
        // `"${a[@]}"`: what is in the brackets is read below, with the rest
        if self.peek(ahead) == Some('[') {
            let subscript = |c: &char| c.is_alphanumeric() || "_@*${} +-".contains(*c);
            let rest = &self.chars[self.at + ahead + 1..];
            let len = rest.iter().take_while(|c| subscript(c)).count();
            if rest.get(len) == Some(&']') {
                ahead += len + 2;
            }
        }
        let singles = match self.peek(ahead) {
            _ if !quoted => true,
            Some('#' | '%' | '/' | '^' | ',') => true,
            Some('}' | ':' | '-' | '+' | '=' | '?' | '@' | '*') => false,
            _ => {
                self.found.unparseable = true;
                false
            }
        };
        let from = self.at;
        self.skip(2);
        if self.peek(0) == Some('$') {
            self.skip(1); // `${$}`
        }
        let mut inside = Piece::default();
        self.deeper(|lexer| lexer.until('}', quoted, singles, &mut inside));
        if !quoted && piece.bare.trim().is_empty() && !self.found.unparseable {
            // `${PAGER:-less} f`: what it is without the variable is a command
            let word = inside
                .text
                .trim_start_matches(|c: char| c.is_alphanumeric() || c == '_');
            if let Some(word) = word.strip_suffix('}')
                && word.starts_with([':', '-', '=', '+'])
            {
                let word = word.trim_start_matches([':', '-', '=', '+']);
                Lexer::over(word, self.depth + 1, self.found).commands(End::OfText);
            }
        }
        let text = &self.chars[from..self.at];
        let plain = |c: &char| c.is_alphanumeric() || "${}_".contains(*c);
        match text.iter().all(plain) {
            true => piece.extend(text),
            false => piece.substitution(text),
        }
    }

    /// `$(…)`, `<(…)` or `>(…)`: commands of their own.
    fn substitution(&mut self, piece: &mut Piece) {
        let from = self.at;
        self.at += 1;
        let end = match self.arithmetic_end() {
            Some(_) if self.chars[from] == '$' => End::Arithmetic,
            _ => End::Paren,
        };
        self.at += 1;
        self.deeper(|lexer| lexer.commands(end));
        piece.substitution(&self.chars[from..self.at]);
    }

    /// The `(…)` of `a=(x y)`: words over any number of lines, and what they expand.
    fn array(&mut self, piece: &mut Piece) {
        let from = self.at;
        let mut words = Piece::default();
        let mut fresh = true;
        self.at += 1;
        loop {
            let Some(c) = self.peek(0) else {
                self.give_up();
                break;
            };
            let was_fresh = std::mem::replace(&mut fresh, blank(c));
            match c {
                ')' => {
                    self.at += 1;
                    break;
                }
                '#' if was_fresh => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                }
                '\\' => {
                    fresh = was_fresh && self.peek(1) == Some('\n');
                    self.skip(2);
                }
                '\'' | '"' | '$' | '`' => self.deeper(|lexer| lexer.word_part(&mut words, false)),
                '<' | '>' if self.peek(1) == Some('(') => self.substitution(&mut words),
                '(' | '<' | '>' | ';' | '&' | '|' => {
                    self.found.unparseable = true;
                    self.at += 1;
                }
                _ => self.at += 1,
            }
        }
        self.at = self.at.min(self.chars.len());
        piece.substitution(&self.chars[from..self.at]);
    }

    /// Where the `((` here ends, if it is one: with two `)` together that
    /// close it. `((a); (b))` is two subshells.
    fn arithmetic_end(&mut self) -> Option<usize> {
        if (self.peek(0), self.peek(1)) != (Some('('), Some('(')) {
            return None;
        }
        let mut level = 0usize;
        for ahead in 1.. {
            if self.budget == 0 {
                self.give_up();
                return None;
            }
            self.budget -= 1;
            match self.peek(ahead)? {
                '(' => level += 1,
                ')' => level -= 1,
                _ => {}
            }
            if level == 0 {
                return (self.peek(ahead + 1) == Some(')')).then_some(self.at + ahead);
            }
        }
        None
    }

    /// `` `…` ``, where a backslash hides a backtick from the outer one.
    fn backticks(&mut self, piece: &mut Piece, quoted: bool) {
        let from = self.at;
        let mut inner = String::new();
        self.at += 1;
        loop {
            match (self.peek(0), self.peek(1)) {
                (None, _) => {
                    self.found.unparseable = true;
                    break;
                }
                (Some('`'), _) => break,
                (Some('\\'), Some(c)) => {
                    if !("`\\$".contains(c) || quoted && c == '"') {
                        inner.push('\\');
                    }
                    inner.push(c);
                    self.skip(2);
                }
                (Some(c), _) => {
                    inner.push(c);
                    self.at += 1;
                }
            }
        }
        self.skip(1);
        let mut lexer = Lexer::over(&inner, self.depth + 1, self.found);
        lexer.backticks = true;
        lexer.commands(End::OfText);
        piece.substitution(&self.chars[from..self.at]);
    }

    /// `<<word`, up to the end of the word.
    fn heredoc(&mut self, piece: &mut Piece) -> Option<Heredoc> {
        self.take(2, piece);
        let tabs = self.peek(0) == Some('-');
        if tabs {
            self.take(1, piece);
        }
        while matches!(self.peek(0), Some(' ' | '\t')) {
            self.take(1, piece);
        }
        let from = self.at;
        while let Some(c) = self.peek(0).filter(|c| !" \t\n;&|<>()".contains(*c)) {
            match c {
                '\\' => self.skip(2),
                '\'' | '"' => {
                    self.at += 1;
                    while self.peek(0).is_some_and(|q| q != c && q != '\n') {
                        self.at += 1;
                    }
                    if self.peek(0) != Some(c) {
                        self.found.unparseable = true;
                    }
                    self.at += 1;
                }
                // Shells do not agree on what these are in here.
                '$' | '`' => {
                    self.found.unparseable = true;
                    self.at += 1;
                }
                _ => self.at += 1,
            }
        }
        self.at = self.at.min(self.chars.len());
        let raw: String = self.chars[from..self.at].iter().collect();
        piece.extend(&self.chars[from..self.at]);
        if raw.is_empty() {
            self.found.unparseable = true;
            return None;
        }
        Some(Heredoc {
            word: bare_words(&raw).into_iter().next().unwrap_or_default(),
            tabs,
            literal: raw.contains(['\'', '"', '\\']),
            piece: None,
        })
    }

    /// The lines of a here-document, which start here, to the one that is its word.
    fn body(&mut self, heredoc: Heredoc, end: End, pieces: std::ops::Range<usize>) {
        let from = self.at;
        let mut text = String::new();
        let mut joined = false;
        let mut closed = false;
        while self.at < self.chars.len() && !closed {
            let rest = &self.chars[self.at..];
            let len = rest.iter().position(|c| *c == '\n').unwrap_or(rest.len());
            let line: String = rest[..len].iter().collect();
            self.skip(len + 1);
            let line = match heredoc.tabs {
                true => line.trim_start_matches('\t'),
                false => &line,
            };
            closed = !joined && line == heredoc.word;
            if !closed {
                text.push_str(line);
                text.push('\n');
            }
            // A line that goes on in the next one is not over, so that is not the word.
            let slashes = line.len() - line.trim_end_matches('\\').len();
            joined = !heredoc.literal && slashes % 2 == 1;
        }
        if !closed && end != End::OfText {
            self.found.unparseable = true;
        }
        if let Some(piece) = heredoc.piece {
            let text = &mut self.found.pieces[piece].text;
            text.push('\n');
            text.extend(&self.chars[from..self.at]);
        }
        if !heredoc.literal {
            Lexer::over(&text, self.depth + 1, self.found).expansions();
        }
        self.found.bodies.push(Body {
            text,
            pieces,
            nested: self.backticks || end != End::OfText,
        });
    }

    /// The substitutions in the text of a here-document, where quotes are only text.
    fn expansions(&mut self) {
        let mut piece = Piece::default();
        while let Some(c) = self.peek(0) {
            match c {
                '\\' => self.skip(2),
                '$' | '`' => self.word_part(&mut piece, true),
                _ => self.at += 1,
            }
        }
    }
}

/// What bash takes for a blank. To it, a carriage return or a no-break space is a letter, and
/// a `#` after one starts no comment.
fn blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n')
}

/// A `(` after `piece` begins an array: `a=(`, `a+=(`.
fn gets_array(piece: &str) -> bool {
    let word = piece.rsplit(blank).next().unwrap_or_default();
    word.ends_with('=') && is_assignment(word)
}

/// `case` or `esac`, if that is the last word of `piece` and stands where a
/// command does.
fn keyword(piece: &str) -> Option<&'static str> {
    let piece = piece.trim_end();
    let word = ["case", "esac"]
        .into_iter()
        .find(|word| piece.ends_with(word))?;
    let before = &piece[..piece.len() - word.len()];
    if !before.is_empty() && !before.ends_with([' ', '\t', '(', ')']) {
        return None;
    }
    let before = before.trim_end();
    let mut words = before.rsplit([' ', '\t']);
    let last = words.next().unwrap_or_default();
    // `function f case …`, `coproc NAME case …`
    let named = words.find(|word| !word.is_empty());
    let starts = before.is_empty()
        || before.ends_with(['(', ')'])
        || matches!(named, Some("function" | "coproc"))
        || [
            "if", "then", "else", "elif", "while", "until", "do", "!", "{", "time", "-p", "in",
            "coproc",
        ]
        .contains(&last);
    starts.then_some(word)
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

fn operator_at(chars: &[char], i: usize) -> Option<&'static str> {
    SEPARATORS.iter().copied().find(|op| {
        op.chars()
            .enumerate()
            .all(|(k, oc)| chars.get(i + k) == Some(&oc))
    })
}
