//! Small, transparent in-process frame. The transcript, panels and modal
//! tools are the same widgets used by the rest of Wizard.
use super::*;

pub(super) fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    if app.show_dashboard {
        draw_dashboard(frame, app);
    } else if let Some(pane) = app.attached_pane() {
        draw_pane(frame, app, pane, area);
    } else {
        let mut main = area;
        if app.diff.is_some() && area.width >= 48 {
            main.width = area.width / 2;
            draw_diff_sidebar(
                frame,
                app,
                Rect::new(main.right(), main.y, area.width - main.width, area.height),
            );
        }
        let body = composer(frame, app, main);
        if !body.is_empty() {
            if app.welcome_visible() {
                welcome(frame, app, body);
            } else {
                transcript(frame, app, body);
            }
        }
    }
    draw_panels(frame, app, area);
    modal(frame, app, area);
    if let Some(prompt) = app.permission_prompts.first() {
        permission_prompt::draw(frame, prompt);
    }
}

fn welcome(frame: &mut Frame, app: &App, area: Rect) {
    let mut lines = vec![
        Line::styled("Wizard", accent().bold()),
        Line::styled(
            format_cwd(&app.project_root, usize::from(area.width)),
            muted(),
        ),
        Line::raw("Ask a question or type / for commands."),
    ];
    if let Some(notice) = &app.first_run_notice {
        lines.push(Line::styled(notice.clone(), muted()));
    }
    if let Some(issue) = app.provider_health_line() {
        lines.push(Line::styled(issue, warning()));
    }
    for (i, prompt) in app.starter_prompts.iter().enumerate() {
        lines.push(choice(prompt.clone(), app.starter_index == Some(i)));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn transcript(frame: &mut Frame, app: &App, area: Rect) {
    let view = &app.transcript;
    let mut images = app.images.borrow_mut();
    let width = usize::from(area.width);
    let height = usize::from(area.height);
    let mut stack = items_stack(view, app, &mut images, image_box(area), width);
    let (thinking, answer) = view.shown_streaming();
    if !thinking.is_empty() {
        stack.push_plain(
            usize::from(!stack.is_empty()),
            wrap_lines(thinking_text(thinking), width),
        );
    }
    if !answer.is_empty() {
        stack.push_plain(
            usize::from(!stack.is_empty()),
            wrap_lines(render_markdown_streaming(answer, width), width),
        );
    }
    let total = stack.rows();
    let limit = total.saturating_sub(height);
    view.measured(limit, height);
    let found = app
        .find
        .as_ref()
        .and_then(|_| find_in(app, &stack.window(0, total).lines, height));
    let start = found.map(|(_, start)| start).unwrap_or_else(|| {
        if view.follow {
            limit
        } else {
            limit.min(view.scroll as usize)
        }
    });
    let visible = stack.window(start, total.min(start + height));
    for (i, tag) in visible.tags.iter().enumerate() {
        let y = area.y + i as u16;
        app.text_origins
            .borrow_mut()
            .push((y, area.x + visible.indents[i], area.right()));
        match *tag {
            RowTag::Card(index) => app.card_hits.borrow_mut().push((y, index)),
            RowTag::Group(index) => app.group_hits.borrow_mut().push((y, index)),
            _ => {}
        }
    }
    frame.render_widget(Paragraph::new(visible.lines), area);
    if let Some((row, _)) = found {
        paint_found(
            frame.buffer_mut(),
            Rect::new(area.x, area.y + (row - start) as u16, area.width, 1),
            app,
        );
    }
    if !overlay_open(app) {
        paint_images(frame, area, &visible.tags, &visible.images, &mut images);
    }
}

fn choice(label: String, selected: bool) -> Line<'static> {
    if selected {
        Line::styled(format!("* {label}"), accent().bold())
    } else {
        Line::raw(format!("  {label}"))
    }
}

fn status(app: &App) -> Line<'static> {
    let mut spans = vec![];
    let status = &app.status;
    if status.busy {
        spans.push(Span::styled(
            format!(
                "{} {}  step {}  ",
                spinner_frame(app.tick),
                app.spinner_verb,
                status.step
            ),
            accent(),
        ));
    }
    if app.omakase {
        spans.push(Span::styled("omakase  ", warning()));
    } else if app.plan_mode {
        spans.push(Span::styled("plan  ", warning()));
    }
    if let Some(ultra) = &app.ultra {
        spans.push(Span::styled(
            format!("ULTRA ×{}  ", ultra.lenses.len()),
            accent(),
        ));
    }
    if app.fusion_active {
        spans.push(Span::styled("fusion  ", accent()));
    }
    spans.extend([
        mode_span(status.mode),
        Span::raw("  "),
        model_span(app),
        Span::styled(
            format!("  {} context", fmt_tokens(status.context_tokens)),
            dim(),
        ),
    ]);
    Line::from(spans)
}

/// Reserve the editable rows first, then fit optional context in the space
/// above them. Keep the cursor in view even in a one-line terminal.
fn composer(frame: &mut Frame, app: &App, mut area: Rect) -> Rect {
    if area.height >= 3 {
        area.height -= 1;
        frame.render_widget(status(app), Rect::new(area.x, area.bottom(), area.width, 1));
    }
    let masked = app.prompt_is_masked();
    let chars = composer_chars(app);
    let indent = if area.width > 4 { 2 } else { 0 };
    let rows = wrap_rows(&chars, usize::from(area.width - indent).saturating_sub(1));
    let (row, col) = cursor_visual(&rows, app.cursor.min(chars.len()));
    let count = rows
        .len()
        .min(usize::from(MAX_INPUT_ROWS))
        .min(usize::from(area.height));
    let start = (row + 1).saturating_sub(count);
    area.height -= count as u16;
    let input = Rect::new(area.x, area.bottom(), area.width, count as u16);
    let mut lines = Vec::new();
    for (i, &(a, b)) in rows.iter().skip(start).take(count).enumerate() {
        let prefix = if indent == 0 {
            ""
        } else if i == 0 {
            ": "
        } else {
            "  "
        };
        let text: String = chars[a..b].iter().collect();
        lines.push(Line::from(vec![
            Span::styled(prefix, accent()),
            Span::raw(text),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), input);
    if !overlay_open(app) && app.rail_focus.is_none() && count > 0 {
        let a = rows[row].0;
        let before: String = chars[a..a + col].iter().collect();
        let x = (usize::from(indent) + before.width()).min(usize::from(area.width - 1));
        frame.set_cursor_position(Position::new(
            input.x + x as u16,
            input.y + (row - start) as u16,
        ));
    }
    let mut context = Vec::new();
    if let Some(goal) = goal_indicator(app) {
        context.push(Line::styled(goal, accent()));
    }
    if app.compacting {
        let mut progress = Line::styled("Compacting  ", muted());
        let tick = if reduced_motion() { 0 } else { app.tick };
        progress.spans.extend(indeterminate_bar(12, tick).spans);
        context.push(progress);
    }
    if app.show_todos {
        for todo in app.todos.iter().take(4) {
            context.push(Line::styled(
                format!("{} {}", todo.status.glyph(), todo.content),
                muted(),
            ));
        }
    }
    let focus = app
        .rail_focus
        .unwrap_or_else(|| app.panes.len().saturating_sub(1));
    for (i, pane) in app
        .panes
        .iter()
        .enumerate()
        .skip(focus.saturating_sub(2))
        .take(3)
    {
        context.push(choice(
            format!("{} {:?}  {}", pane.name, pane.status, pane.task),
            app.rail_focus == Some(i),
        ));
    }
    for image in &app.pending_images {
        context.push(Line::styled(format!("Image: {}", image.display()), muted()));
    }
    if let Some(console) = &app.console {
        context.push(Line::styled(
            format!("stdin: {}", console.command),
            warning(),
        ));
    }
    if masked {
        context.push(Line::styled("API key (hidden)", warning()));
    } else {
        for (i, suggestion) in app
            .suggestions
            .iter()
            .enumerate()
            .skip(app.suggestion_index.saturating_sub(3))
            .take(5)
        {
            context.push(choice(
                format!(
                    "{} {}  {}",
                    suggestion.name, suggestion.args, suggestion.description
                ),
                i == app.suggestion_index,
            ));
        }
    }
    let n = context.len().min(usize::from(area.height / 2));
    if n > 0 {
        area.height -= n as u16;
        let shown = context.split_off(context.len() - n);
        frame.render_widget(
            Paragraph::new(shown),
            Rect::new(area.x, area.bottom(), area.width, n as u16),
        );
    }
    area
}

fn modal(frame: &mut Frame, app: &App, area: Rect) {
    let (title, lines, hint) = if let Some(picker) = &app.picker {
        let first = picker
            .selected
            .saturating_sub(usize::from(area.height.saturating_sub(3)) / 2);
        let lines = picker
            .visible_items()
            .enumerate()
            .skip(first)
            .map(|(i, (_, item))| {
                let mark = if item.current { "[x] " } else { "" };
                choice(
                    format!("{mark}{}  {}", item.value, item.detail),
                    i == picker.selected,
                )
            })
            .collect::<Vec<_>>();
        (
            format!("{}  {}", picker.title, picker.filter),
            lines,
            picker.footer_hint().to_owned(),
        )
    } else if let Some(review) = &app.plan_review {
        let width = usize::from(area.width.saturating_sub(2).max(1));
        let mut lines = wrap_lines(render_markdown_at(&review.plan, width), width);
        let start = (review.scroll as usize).min(
            lines
                .len()
                .saturating_sub(usize::from(area.height.saturating_sub(2))),
        );
        let hint = match &review.feedback {
            Some(input) => format!("Feedback: {input}"),
            None => "Enter approve · n request changes".to_string(),
        };
        ("Review plan".to_string(), lines.split_off(start), hint)
    } else if let Some(interview) = &app.interview
        && let Some(q) = interview.current_question()
    {
        let mut lines = vec![Line::raw(q.question.clone())];
        for (i, option) in q.options.iter().enumerate() {
            lines.push(Line::raw(format!("{}. {}", i + 1, option)));
        }
        (
            "Interview".to_string(),
            wrap_all(lines, usize::from(area.width.saturating_sub(2).max(1))),
            format!("Answer: {}", interview.input),
        )
    } else {
        return;
    };
    frame.render_widget(Clear, area);
    let block = Block::bordered()
        .title(title)
        .title_bottom(hint)
        .border_style(theme::style(Token::Border));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}
