//! The setup screens' widgets: the select list, the checklist, the text
//! input, the transient notice, and the terminal they draw on.

use std::io::Stdout;
use std::time::Duration;

use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::tui::theme::{self, Token};
use crate::tui::ui::{truncate_width, wrap_lines};

/// Ctrl-C on any screen: the whole wizard is over, not just the step. Esc is
/// the step's own back button; this is the door. Raised as an error so it
/// passes through every `?` between the widget and the entry point, which
/// turns it into "nothing saved" and a clean exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled with ctrl-c")
    }
}

impl std::error::Error for Interrupted {}

/// Below this width the option rows drop their detail column: at 40 columns
/// a label plus its detail is cut mid-word, and the label alone is the
/// answer.
const DETAIL_MIN_WIDTH: u16 = 60;

/// Fewer columns than this beside a label and its detail goes on the next line.
const DETAIL_MIN_COLUMN: usize = 24;

// The wizard paints with the same semantic tokens as the main TUI, so
// `NO_COLOR`, `WIZARD_COLOR` and `WIZARD_THEME` mean here what they mean
// everywhere else. Constants of its own would make first-run setup the one
// screen that ignores all three: a machine with no config is exactly where a
// user who sets `NO_COLOR=1` meets Wizard first. Under the default
// theme the three tokens below are the same white/gray/darkgray, so nothing
// looks different unless the user asked for it.

/// The one accent: titles, the selection marker, the input caret.
pub(super) fn accent() -> Style {
    theme::style(Token::Accent)
}

/// Dim chrome: borders, hints, footers.
pub(super) fn dim() -> Style {
    theme::style(Token::Faint)
}

/// Secondary text: subtitles and option details.
pub(super) fn text_dim() -> Style {
    theme::style(Token::Muted)
}

pub(super) type Tui = Terminal<CrosstermBackend<Stdout>>;

pub(super) fn setup_terminal() -> Result<Tui> {
    crossterm::terminal::enable_raw_mode().context("enabling raw mode")?;
    let mut stdout = std::io::stdout();
    crossterm::execute!(stdout, crossterm::terminal::EnterAlternateScreen)
        .context("entering alternate screen")?;
    Terminal::new(CrosstermBackend::new(stdout)).context("creating terminal")
}

/// Restore the terminal if (and only if) raw mode is active. Safe on any exit
/// path; idempotent.
pub(super) fn restore_terminal_best_effort() {
    if crossterm::terminal::is_raw_mode_enabled().unwrap_or(false) {
        let _ = crossterm::execute!(std::io::stdout(), crossterm::terminal::LeaveAlternateScreen);
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

/// One selectable row.
pub(super) struct Opt {
    label: String,
    detail: String,
}

impl Opt {
    pub(super) fn new(label: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
        }
    }
}

/// True when `key` is Esc, the step's back button. Ctrl-C is [`Interrupted`]:
/// the wizard ends, whatever screen it was on.
pub(super) fn cancelled(key: &KeyEvent) -> Result<bool> {
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
        return Err(Interrupted.into());
    }
    Ok(matches!(key.code, KeyCode::Esc))
}

/// Render a vertical list of options; navigate with ↑/↓, confirm with Enter.
/// Returns the selected index, or `None` on Esc/Ctrl-C.
pub(super) fn select(
    terminal: &mut Tui,
    title: &str,
    subtitle: &str,
    options: &[Opt],
    default: usize,
) -> Result<Option<usize>> {
    let mut selected = default.min(options.len().saturating_sub(1));
    loop {
        terminal.draw(|frame| draw_select(frame, title, subtitle, options, selected))?;
        let Some(key) = next_key()? else { continue };
        if cancelled(&key)? {
            return Ok(None);
        }
        match key.code {
            KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => {
                selected = if selected == 0 {
                    options.len().saturating_sub(1)
                } else {
                    selected - 1
                };
            }
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => {
                selected = if selected + 1 >= options.len() {
                    0
                } else {
                    selected + 1
                };
            }
            KeyCode::Home => selected = 0,
            KeyCode::End => selected = options.len().saturating_sub(1),
            KeyCode::Enter => return Ok(Some(selected)),
            _ => {}
        }
    }
}

/// Render a checklist of options; ↑/↓ move, Space toggles the current row,
/// Enter confirms. Returns the per-row checked state, or `None` on Esc/Ctrl-C.
/// All rows start unchecked.
pub(super) fn multi_select(
    terminal: &mut Tui,
    title: &str,
    subtitle: &str,
    options: &[Opt],
) -> Result<Option<Vec<bool>>> {
    let mut checked = vec![false; options.len()];
    let mut selected = 0usize;
    loop {
        terminal
            .draw(|frame| draw_multi_select(frame, title, subtitle, options, &checked, selected))?;
        let Some(key) = next_key()? else { continue };
        if cancelled(&key)? {
            return Ok(None);
        }
        match key.code {
            KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => {
                selected = if selected == 0 {
                    options.len().saturating_sub(1)
                } else {
                    selected - 1
                };
            }
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => {
                selected = if selected + 1 >= options.len() {
                    0
                } else {
                    selected + 1
                };
            }
            KeyCode::Char(' ') => {
                if let Some(slot) = checked.get_mut(selected) {
                    *slot = !*slot;
                }
            }
            KeyCode::Enter => return Ok(Some(checked)),
            _ => {}
        }
    }
}

/// Free-text input step. Enter accepts (empty submits the default); Esc/Ctrl-C
/// cancels. Returns the entered (or default) value.
pub(super) fn text_input(
    terminal: &mut Tui,
    title: &str,
    subtitle: &str,
    default: &str,
) -> Result<Option<String>> {
    input(terminal, title, subtitle, default, "", false)
}

/// [`text_input`] starting from what was typed there before.
pub(super) fn text_again(
    terminal: &mut Tui,
    title: &str,
    subtitle: &str,
    default: &str,
    typed: &str,
) -> Result<Option<String>> {
    input(terminal, title, subtitle, default, typed, false)
}

/// [`text_input`] for a secret: the screen shows the first characters and
/// dots for the rest. No default. `typed` is what it starts from.
pub(super) fn secret_input(
    terminal: &mut Tui,
    title: &str,
    subtitle: &str,
    typed: &str,
) -> Result<Option<String>> {
    input(terminal, title, subtitle, "", typed, true)
}

fn input(
    terminal: &mut Tui,
    title: &str,
    subtitle: &str,
    default: &str,
    typed: &str,
    secret: bool,
) -> Result<Option<String>> {
    let mut buffer = typed.to_string();
    loop {
        terminal.draw(|frame| draw_input(frame, title, subtitle, &buffer, default, secret))?;
        let Some(key) = next_key()? else { continue };
        if cancelled(&key)? {
            return Ok(None);
        }
        match key.code {
            KeyCode::Enter => {
                let value = if buffer.trim().is_empty() {
                    default.to_string()
                } else {
                    buffer.trim().to_string()
                };
                return Ok(Some(value));
            }
            KeyCode::Backspace => {
                buffer.pop();
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                buffer.push(c);
            }
            _ => {}
        }
    }
}

/// Show a transient message until the user presses a key (used for validation
/// errors). Always returns once a key is read.
pub(super) fn notice(terminal: &mut Tui, message: &str) -> Result<()> {
    loop {
        terminal.draw(|frame| draw_notice(frame, message, "press any key to continue"))?;
        if let Some(key) = next_key()?
            && (cancelled(&key)? || matches!(key.code, KeyCode::Enter | KeyCode::Char(_)))
        {
            return Ok(());
        }
    }
}

/// A yes-or-back question: Enter is `true`, Esc is `false`.
pub(super) fn confirm(terminal: &mut Tui, message: &str) -> Result<bool> {
    loop {
        terminal.draw(|frame| draw_notice(frame, message, "enter continue · esc back"))?;
        if let Some(key) = next_key()? {
            if cancelled(&key)? {
                return Ok(false);
            }
            if key.code == KeyCode::Enter {
                return Ok(true);
            }
        }
    }
}

/// Block until the next key *press* (ignoring releases), polling so the draw
/// loop stays responsive. `None` means "nothing yet, redraw".
fn next_key() -> Result<Option<KeyEvent>> {
    if event::poll(Duration::from_millis(150)).context("polling terminal events")?
        && let Event::Key(key) = event::read().context("reading terminal event")?
        && key.kind != KeyEventKind::Release
    {
        return Ok(Some(key));
    }
    Ok(None)
}

/// Compose the outer frame (header + bordered body + footer) and return the
/// inner content area for the step to fill. The box is `rows` tall inside,
/// as far as the screen allows, and the footer sits right under it, so four
/// options are not a page of border with the keys at the bottom of it. The
/// subtitle wraps, since it says what to type and where it is stored; the
/// title and footer are cut to the width with `…`.
fn frame_body(
    frame: &mut ratatui::Frame,
    title: &str,
    subtitle: &str,
    footer: &str,
    rows: usize,
) -> Rect {
    let area = frame.area();
    // Too short for the chrome and one row inside it: the rows matter more
    // than the border, then than the subtitle and the keys.
    let tight = area.height < 7;
    let width = area.width.saturating_sub(2) as usize;
    let subtitle = wrap_lines(
        Text::from(Line::styled(format!("  {subtitle}"), text_dim())),
        width,
    );
    let (head_height, foot_height, border) = match tight {
        // the title, the subtitle's lines and a blank one, leaving the box
        // and the keys their rows
        false => {
            let wanted = u16::try_from(subtitle.len() + 2).unwrap_or(u16::MAX);
            (wanted.min(area.height - 4), 1, 2)
        }
        true => (u16::from(area.height > 1), u16::from(area.height > 3), 0),
    };
    let box_height = u16::try_from(rows.max(1) + border)
        .unwrap_or(u16::MAX)
        .min(area.height.saturating_sub(head_height + foot_height));
    let [header, body, foot, _] = Layout::vertical([
        Constraint::Length(head_height),
        Constraint::Length(box_height),
        Constraint::Length(foot_height),
        Constraint::Min(0),
    ])
    .areas(area);

    let mut header_lines = vec![Line::from(Span::styled(
        truncate_width(&format!("  {title}"), width),
        accent().add_modifier(Modifier::BOLD),
    ))];
    header_lines.extend(subtitle);
    frame.render_widget(Paragraph::new(Text::from(header_lines)), header);

    let mut block = Block::default()
        .borders(if tight { Borders::NONE } else { Borders::ALL })
        .border_type(theme::border_type())
        .border_style(dim());
    // a title takes a row even with no border to sit on
    if !tight {
        block = block.title(Span::styled(" wizard setup ", dim()));
    }
    let inner = block.inner(body);
    frame.render_widget(block, body);

    frame.render_widget(
        Paragraph::new(Span::styled(
            truncate_width(&format!("  {footer}"), width),
            dim(),
        )),
        foot,
    );
    inner
}

/// The slice of `count` rows a box `height` tall shows with `selected` in
/// view: the window slides so the selected row is never off the bottom.
fn list_window(count: usize, height: usize, selected: usize) -> std::ops::Range<usize> {
    if height == 0 || count <= height {
        return 0..count;
    }
    let start = selected.saturating_sub(height - 1).min(count - height);
    start..start + height
}

/// One option: the marker, the label, and the detail when the screen has
/// room for it, wrapped under itself when it does not fit on the row. A label
/// too long for the screen is cut with `…`.
fn option_lines(option: &Opt, active: bool, prefix: &str, width: u16) -> Vec<Line<'static>> {
    let marker = if active { "▸ " } else { "  " };
    let label_style = if active {
        accent().add_modifier(Modifier::BOLD)
    } else {
        text_dim()
    };
    let mut head = Line::from(vec![
        Span::styled(format!(" {marker}{prefix}"), accent()),
        Span::styled(option.label.clone(), label_style),
    ]);
    if option.detail.is_empty() || width < DETAIL_MIN_WIDTH {
        return vec![crate::tui::ui::truncate_line(head, width as usize)];
    }
    let width = width as usize;
    let beside = head.width() + 3;
    // a label that leaves no real column beside it has its detail below
    let under = width.saturating_sub(beside) < DETAIL_MIN_COLUMN;
    let column = if under { 5 + prefix.len() } else { beside };
    let mut detail = wrap_lines(
        Text::from(Line::styled(option.detail.clone(), dim())),
        width.saturating_sub(column),
    )
    .into_iter();
    if under {
        head = crate::tui::ui::truncate_line(head, width);
    } else if let Some(first) = detail.next() {
        head.spans.push(Span::raw("   "));
        head.spans.extend(first.spans);
    }
    let mut lines = vec![head];
    lines.extend(detail.map(|mut line| {
        line.spans.insert(0, Span::raw(" ".repeat(column)));
        line
    }));
    lines
}

/// The lines of every option, and which of them each one covers.
fn option_list(
    options: &[Opt],
    selected: usize,
    prefix: impl Fn(usize) -> &'static str,
    width: u16,
) -> (Vec<Line<'static>>, Vec<std::ops::Range<usize>>) {
    let mut lines = Vec::new();
    let mut spans = Vec::with_capacity(options.len());
    for (index, option) in options.iter().enumerate() {
        let start = lines.len();
        lines.extend(option_lines(
            option,
            index == selected,
            prefix(index),
            width,
        ));
        spans.push(start..lines.len());
    }
    (lines, spans)
}

/// The width inside the box on this screen, known before the box is drawn so
/// it can be made tall enough for the wrapped rows.
fn inner_width(frame: &ratatui::Frame) -> u16 {
    let area = frame.area();
    if area.height < 7 {
        area.width
    } else {
        area.width.saturating_sub(2)
    }
}

fn draw_select(
    frame: &mut ratatui::Frame,
    title: &str,
    subtitle: &str,
    options: &[Opt],
    selected: usize,
) {
    let (lines, spans) = option_list(options, selected, |_| "", inner_width(frame));
    let inner = frame_body(
        frame,
        title,
        subtitle,
        "↑↓ move · enter select · esc back",
        lines.len(),
    );
    // A list taller than the box scrolls with the selection; the last row
    // says how many are below rather than letting them fall off unseen.
    // The count takes the window's last row, so the window is asked to reach
    // one past the selection. A box of one row has no room to count.
    let height = inner.height as usize;
    let chosen = spans.get(selected).cloned().unwrap_or(0..1);
    let reach = if height > 1 {
        chosen.end.min(lines.len().saturating_sub(1))
    } else {
        chosen.start
    };
    // never so far down that the selected label leaves the top
    let reach = reach.min(chosen.start + height.saturating_sub(1));
    let window = list_window(lines.len(), height, reach);
    let count = window.end < lines.len() && height > 1;
    let shown = window.end - usize::from(count);
    let mut visible = lines[window.start..shown].to_vec();
    if count {
        let below = spans.iter().filter(|span| span.end > shown).count();
        visible.push(Line::from(Span::styled(
            format!("     … {below} more"),
            dim(),
        )));
    }
    frame.render_widget(Paragraph::new(Text::from(visible)), inner);
}

fn draw_multi_select(
    frame: &mut ratatui::Frame,
    title: &str,
    subtitle: &str,
    options: &[Opt],
    checked: &[bool],
    selected: usize,
) {
    let mark = |index: usize| {
        if checked.get(index).copied().unwrap_or(false) {
            "[x] "
        } else {
            "[ ] "
        }
    };
    let (lines, spans) = option_list(options, selected, mark, inner_width(frame));
    let inner = frame_body(
        frame,
        title,
        subtitle,
        "↑↓ move · space toggle · enter confirm · esc skip",
        lines.len(),
    );
    let height = inner.height as usize;
    let chosen = spans.get(selected).cloned().unwrap_or(0..1);
    let reach = chosen
        .end
        .saturating_sub(1)
        .min(chosen.start + height.saturating_sub(1));
    let window = list_window(lines.len(), height, reach);
    frame.render_widget(Paragraph::new(Text::from(lines[window].to_vec())), inner);
}

fn draw_input(
    frame: &mut ratatui::Frame,
    title: &str,
    subtitle: &str,
    buffer: &str,
    default: &str,
    secret: bool,
) {
    draw_input_with_footer(
        frame,
        title,
        subtitle,
        buffer,
        default,
        secret,
        "enter accept · esc back",
    );
}

/// The input screen held up while a pasted key is checked: the same frame,
/// the key still masked, the subtitle saying which host is being asked,
/// and a spinner where the keys were (none work until the answer is in).
pub(super) fn draw_checking(
    frame: &mut ratatui::Frame,
    title: &str,
    what: &str,
    shown: &str,
    tick: u64,
) {
    draw_input_with_footer(
        frame,
        title,
        what,
        shown,
        "",
        false,
        &crate::tui::ui::spinner_frame(tick).to_string(),
    );
}

fn draw_input_with_footer(
    frame: &mut ratatui::Frame,
    title: &str,
    subtitle: &str,
    buffer: &str,
    default: &str,
    secret: bool,
    footer: &str,
) {
    let inner = frame_body(frame, title, subtitle, footer, 2);
    let shown = if buffer.is_empty() {
        Span::styled(
            if default.is_empty() {
                "  (type a value)".to_string()
            } else {
                format!("  {default}")
            },
            dim(),
        )
    } else if secret {
        Span::styled(format!("  {}", masked(buffer)), accent())
    } else {
        Span::styled(format!("  {buffer}"), accent())
    };
    let mut lines = vec![Line::from(vec![
        Span::styled(" ▸ ", accent()),
        shown,
        Span::styled("▏", accent()),
    ])];
    if !default.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("   default: {default}"),
            dim(),
        )));
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}

/// The first four characters, then a dot per character typed.
pub(super) fn masked(secret: &str) -> String {
    let mut out = String::new();
    for (index, c) in secret.chars().enumerate() {
        out.push(if index < 4 { c } else { '•' });
    }
    out
}

fn draw_notice(frame: &mut ratatui::Frame, message: &str, footer: &str) {
    let area = frame.area();
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme::border_type())
        .border_style(theme::style(Token::Warning))
        .title(Span::styled(
            " notice ",
            theme::style(Token::Warning).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(Span::styled(format!("  {message}"), text_dim())),
            Line::from(""),
            Line::from(Span::styled(format!("  {footer}"), dim())),
        ])
        .alignment(Alignment::Left)
        .wrap(Wrap { trim: false }),
        inner,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Adversarial: first-run setup is where a user who exports `NO_COLOR=1`
    /// meets Wizard, so the wizard must honour it like the TUI it hands off to
    /// does. With white/gray/darkgray constants of its own, neither
    /// `NO_COLOR`, `WIZARD_COLOR` nor `WIZARD_THEME` would reach it.
    #[test]
    fn the_wizard_paints_with_the_active_theme_not_a_palette_of_its_own() {
        use ratatui::style::Color;
        use std::sync::Arc;

        use crate::tui::theme::ColorDepth;

        // A terminal that wants no color at all: every one of the wizard's
        // three styles has to come back uncolored.
        {
            let _pin = theme::pin(Arc::new(theme::minimal().with_depth(ColorDepth::Mono)));
            for (name, style) in [
                ("accent", accent()),
                ("dim", dim()),
                ("text_dim", text_dim()),
            ] {
                assert_eq!(style.fg, Some(Color::Reset), "{name} kept a color");
            }
            assert_eq!(theme::style(Token::Warning).fg, Some(Color::Reset));
        }

        // Under the default theme the accent follows the terminal, so a light
        // background is not painted white-on-white. Dim stays a grey.
        let _pin = theme::pin(theme::minimal());
        assert_eq!(accent().fg, Some(Color::Reset));
        assert_eq!(dim().fg, Some(Color::DarkGray));
        assert_eq!(text_dim().fg, Some(Color::Gray));
    }

    /// Esc backs out of the step; Ctrl-C ends the wizard, from any step.
    #[test]
    fn esc_backs_out_and_ctrl_c_interrupts() {
        assert!(cancelled(&KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)).unwrap());
        let err = cancelled(&KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
            .expect_err("ctrl-c is the door");
        assert!(err.is::<Interrupted>());
        assert!(!cancelled(&KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)).unwrap());
        assert!(!cancelled(&KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)).unwrap());
    }

    /// A list taller than the box slides with the selection, and the row
    /// that would fall off the bottom is counted instead of lost.
    #[test]
    fn a_long_list_scrolls_with_the_selection() {
        assert_eq!(list_window(15, 14, 0), 0..14);
        assert_eq!(list_window(15, 14, 13), 0..14);
        assert_eq!(list_window(15, 14, 14), 1..15);
        assert_eq!(list_window(3, 14, 2), 0..3);
        assert_eq!(list_window(15, 0, 2), 0..15);
    }

    #[test]
    fn the_selected_row_is_on_screen_at_every_height() {
        let _pin = theme::pin(theme::minimal());
        let options: Vec<Opt> = (0..6).map(|n| Opt::new(format!("row{n}"), "")).collect();
        for height in 1..14 {
            for selected in 0..options.len() {
                let backend = ratatui::backend::TestBackend::new(40, height);
                let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
                terminal
                    .draw(|frame| draw_select(frame, "t", "s", &options, selected))
                    .expect("draw");
                let screen: String = terminal
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect();
                assert!(
                    screen.contains(&format!("▸ row{selected}")),
                    "height {height}, row {selected}: {screen}"
                );
            }
        }
    }

    /// At 40 columns an option row ends in `…` rather than mid-word, and the
    /// detail column is gone rather than cut.
    #[test]
    fn option_rows_fit_a_narrow_box() {
        let _pin = theme::pin(theme::minimal());
        let option = Opt::new(
            "Paste an API key",
            "Anthropic, OpenAI, xAI, Gemini and 11 more",
        );
        let wide: String = option_lines(&option, true, "", 100)[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(
            wide,
            " ▸ Paste an API key   Anthropic, OpenAI, xAI, Gemini and 11 more"
        );
        let narrow: String = option_lines(&option, true, "", 36)[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(narrow, " ▸ Paste an API key", "no detail under 60 columns");
        let long = Opt::new(
            "Another OpenAI-compatible endpoint, with a very long label",
            "",
        );
        let cut: String = option_lines(&long, false, "", 30)[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(cut.ends_with('…'), "{cut:?}");
        assert!(cut.chars().count() <= 30, "{cut:?}");
    }

    /// The hints that say what to type and where a key goes are read whole
    /// at 80 columns.
    #[test]
    fn nothing_to_act_on_is_cut_at_80_columns() {
        let _pin = theme::pin(theme::minimal());
        let options = vec![
            Opt::new("First", "short"),
            Opt::new(
                "Claude subscription",
                "Pro or Max, through Claude Code; sign in with `wizard --login claude`",
            ),
            Opt::new("Last", ""),
        ];
        let subtitle = "Paste your API key here. Stored locally in ~/.wizard/credentials.toml \
                        (mode 0600), never in config.toml.";
        let screen = |height: u16, selected: usize| {
            let backend = ratatui::backend::TestBackend::new(80, height);
            let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
            terminal
                .draw(|frame| draw_select(frame, "t", subtitle, &options, selected))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            let text: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
            // words only, so a wrapped sentence reads as one
            text.replace('│', " ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        let whole = screen(24, 1);
        for said in [
            "~/.wizard/credentials.toml (mode 0600), never in config.toml.",
            "sign in with `wizard --login claude`",
            "Last",
        ] {
            assert!(whole.contains(said), "{said}: {whole}");
        }
        assert!(!whole.contains('…'), "{whole}");
        // a short screen still keeps the selected row on it, and counts the rest
        for height in 1..12 {
            for (selected, option) in options.iter().enumerate() {
                let shown = screen(height, selected);
                let label = &option.label;
                assert!(shown.contains(&format!("▸ {label}")), "{height}: {shown}");
            }
        }
    }
}
