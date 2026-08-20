use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::app::{
    App, BuilderField, CalendarTarget, DraftOverlay, EditField, Mode, REC_UNIT_ORDER, TokenKind,
    WeekStart,
};
use crate::recurrence::RecUnit;
use crate::theme::Theme;

/// Classifier output: byte range + what kind of token lives there. Segments
/// cover the input contiguously and don't overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SegmentKind {
    Plain,
    Priority(char),
    Date,
    Context,
    Due,
    KeyValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogHit {
    DraftCursor(usize),
    EditTaskCursor(usize),
    EditNotesCursor(usize),
    AddAlreadyDone,
    Autocomplete(usize),
    Slash(usize),
    CalendarDay(chrono::NaiveDate),
    CalendarPrevMonth,
    CalendarNextMonth,
    CalendarToday,
    CalendarTomorrow,
    CalendarWeek,
    CalendarMonth,
    CalendarClear,
    RecurrenceField(BuilderField),
    RecurrenceUnit(RecUnit),
    RecurrenceStrict(bool),
    RecurrenceAccept,
    RecurrenceCancel,
    Priority(u8),
}

pub(crate) const INPUT_PREFIX_W: u16 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
struct WrappedDraftLine {
    range: std::ops::Range<usize>,
    width: u16,
    cursor_at_end: bool,
}

#[derive(Debug, Clone, Copy)]
struct DraftGlyph {
    start: usize,
    end: usize,
    width: u16,
    whitespace: bool,
}

/// Walk a draft and tag each byte range with what it represents in the
/// todo.txt format. Used by the dialog to syntax-highlight what the user is
/// typing. Mirrors `todo::parse_line`'s grammar at the token level but
/// doesn't share code — the highlighter must keep up character-by-character
/// even on partially-typed input that the parser would reject.
pub(crate) fn classify_draft(s: &str) -> Vec<(std::ops::Range<usize>, SegmentKind)> {
    let mut out: Vec<(std::ops::Range<usize>, SegmentKind)> = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;

    // Optional leading "x " marker (done) followed by an optional done-date.
    if bytes.len() >= 2 && bytes[0] == b'x' && bytes[1].is_ascii_whitespace() {
        out.push((0..1, SegmentKind::Plain));
        out.push((1..2, SegmentKind::Plain));
        i = 2;
        if let Some(end) = match_date(bytes, i) {
            out.push((i..end, SegmentKind::Date));
            i = end;
            if i < bytes.len() && bytes[i].is_ascii_whitespace() {
                out.push((i..i + 1, SegmentKind::Plain));
                i += 1;
            }
        }
    }

    // Leading priority, e.g. "(A)" or "(1)".
    if let Some(end) = match_priority(bytes, i) {
        let pri_char = bytes[i + 1] as char;
        out.push((i..end, SegmentKind::Priority(pri_char)));
        i = end;
        if i < bytes.len() && bytes[i].is_ascii_whitespace() {
            out.push((i..i + 1, SegmentKind::Plain));
            i += 1;
        }
    }

    // Optional creation date.
    if let Some(end) = match_date(bytes, i) {
        out.push((i..end, SegmentKind::Date));
        i = end;
        if i < bytes.len() && bytes[i].is_ascii_whitespace() {
            out.push((i..i + 1, SegmentKind::Plain));
            i += 1;
        }
    }

    // Walk the rest as alternating whitespace runs and word tokens.
    while i < bytes.len() {
        if s[i..].chars().next().is_some_and(char::is_whitespace) {
            let start = i;
            while i < s.len() {
                let ch = s[i..].chars().next().expect("i is in bounds");
                if !ch.is_whitespace() {
                    break;
                }
                i += ch.len_utf8();
            }
            out.push((start..i, SegmentKind::Plain));
            continue;
        }
        let start = i;
        i = crate::todo::tokens(&s[start..]).first().map_or_else(
            || start + s[start..].chars().next().map_or(1, char::len_utf8),
            |token| start + token.range.end,
        );
        let word = &s[start..i];
        out.push((start..i, classify_word(word)));
    }

    out
}

fn match_priority(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.len() >= i + 3
        && bytes[i] == b'('
        && crate::todo::is_priority_char(bytes[i + 1] as char)
        && bytes[i + 2] == b')'
    {
        Some(i + 3)
    } else {
        None
    }
}

fn match_date(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.len() < i + 10 {
        return None;
    }
    let d = |k: usize| bytes[i + k].is_ascii_digit();
    if d(0)
        && d(1)
        && d(2)
        && d(3)
        && bytes[i + 4] == b'-'
        && d(5)
        && d(6)
        && bytes[i + 7] == b'-'
        && d(8)
        && d(9)
    {
        Some(i + 10)
    } else {
        None
    }
}

fn classify_word(w: &str) -> SegmentKind {
    if w.starts_with('@') && w.len() > 1 {
        return SegmentKind::Context;
    }
    if let Some((k, v)) = w.split_once(':')
        && !v.is_empty()
        && is_kv_key(k)
    {
        if k == "due" {
            return SegmentKind::Due;
        }
        return SegmentKind::KeyValue;
    }
    SegmentKind::Plain
}

fn is_kv_key(k: &str) -> bool {
    let mut chars = k.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn highlighted_draft_range_spans<'a>(
    draft: &'a str,
    cursor: usize,
    visible: std::ops::Range<usize>,
    cursor_at_end: bool,
    theme: &Theme,
) -> Vec<Span<'a>> {
    let segments = classify_draft(draft);
    let cursor = cursor.min(draft.len());
    let mut out: Vec<Span<'a>> = Vec::new();

    for (range, kind) in segments {
        let start = range.start.max(visible.start);
        let end = range.end.min(visible.end);
        if start >= end {
            continue;
        }
        let style = segment_style(kind, theme);
        if cursor >= start && cursor < end {
            let before = &draft[start..cursor];
            let next = next_boundary(draft, cursor).min(end);
            let cursor_char = &draft[cursor..next];
            let after = &draft[next..end];
            if !before.is_empty() {
                out.push(Span::styled(before, style));
            }
            // Invert: glyph fg = panel bg, glyph bg = segment colour.
            let fg = style.fg.unwrap_or(theme.fg);
            let inv = Style::default().fg(theme.panel).bg(fg);
            out.push(Span::styled(cursor_char, inv));
            if !after.is_empty() {
                out.push(Span::styled(after, style));
            }
        } else {
            out.push(Span::styled(&draft[start..end], style));
        }
    }

    if cursor_at_end {
        out.push(Span::styled("█", Style::default().fg(theme.fg)));
    }
    out
}

fn segment_style(kind: SegmentKind, theme: &Theme) -> Style {
    let (color, bold) = match kind {
        SegmentKind::Plain => (theme.fg, false),
        SegmentKind::Priority(p) => (theme.priority_color(p), true),
        SegmentKind::Date => (theme.dim, false),
        SegmentKind::Context => (theme.context, false),
        SegmentKind::Due => (theme.due, false),
        SegmentKind::KeyValue => (theme.dim, false),
    };
    let s = Style::default().fg(color);
    if bold {
        s.add_modifier(Modifier::BOLD)
    } else {
        s
    }
}

fn next_boundary(s: &str, i: usize) -> usize {
    let len = s.len();
    let mut j = (i + 1).min(len);
    while j < len && !s.is_char_boundary(j) {
        j += 1;
    }
    j
}

/// Wrap a single-line task draft without losing any source characters.
/// Whitespace stays at the end of the preceding row, words move together
/// whenever they fit, and a word wider than the field falls back to a hard
/// grapheme-boundary wrap. Keeping byte ranges contiguous makes mouse clicks
/// on any visual row map exactly back into the editable string.
fn wrapped_draft_lines(draft: &str, cursor: usize, width: u16) -> Vec<WrappedDraftLine> {
    let width = width.max(1);
    let glyphs: Vec<DraftGlyph> = draft
        .grapheme_indices(true)
        .map(|(start, symbol)| DraftGlyph {
            start,
            end: start + symbol.len(),
            width: UnicodeWidthStr::width(symbol).min(usize::from(u16::MAX)) as u16,
            whitespace: symbol == "\u{200b}"
                || (symbol != "\u{00a0}" && symbol.chars().all(char::is_whitespace)),
        })
        .collect();

    let mut lines = Vec::new();
    let mut line_start = 0usize;
    while line_start < glyphs.len() {
        let mut line_width = 0u16;
        let mut last_whitespace_end = None;
        let mut i = line_start;
        let mut emitted = false;

        while i < glyphs.len() {
            let glyph = glyphs[i];
            if line_width.saturating_add(glyph.width) <= width
                || (line_width == 0 && glyph.width == 0)
            {
                line_width = line_width.saturating_add(glyph.width);
                if glyph.whitespace {
                    last_whitespace_end = Some(i + 1);
                }
                i += 1;
                continue;
            }

            let line_end = last_whitespace_end
                .filter(|end| *end > line_start)
                .unwrap_or_else(|| i.max(line_start + 1));
            lines.push(wrapped_line_from_glyphs(&glyphs, line_start, line_end));
            line_start = line_end;
            emitted = true;
            break;
        }

        if !emitted {
            lines.push(wrapped_line_from_glyphs(&glyphs, line_start, glyphs.len()));
            break;
        }
    }

    if lines.is_empty() {
        lines.push(WrappedDraftLine {
            range: 0..0,
            width: 0,
            cursor_at_end: false,
        });
    }

    if cursor.min(draft.len()) == draft.len() {
        let last = lines.last_mut().expect("at least one draft line");
        if last.width.saturating_add(1) <= width {
            last.width = last.width.saturating_add(1);
            last.cursor_at_end = true;
        } else {
            lines.push(WrappedDraftLine {
                range: draft.len()..draft.len(),
                width: 1,
                cursor_at_end: true,
            });
        }
    }

    lines
}

fn wrapped_line_from_glyphs(glyphs: &[DraftGlyph], start: usize, end: usize) -> WrappedDraftLine {
    let range_start = glyphs[start].start;
    let range_end = glyphs[end - 1].end;
    let width = glyphs[start..end]
        .iter()
        .fold(0u16, |sum, glyph| sum.saturating_add(glyph.width));
    WrappedDraftLine {
        range: range_start..range_end,
        width,
        cursor_at_end: false,
    }
}

pub(crate) fn edit_input_line_count(draft: &str, cursor: usize, width: u16) -> u16 {
    wrapped_draft_lines(draft, cursor, width)
        .len()
        .min(usize::from(u16::MAX)) as u16
}

/// Full outer height needed for an uncropped Add/Edit Task form.
pub(crate) fn edit_dialog_height(app: &App, width: u16) -> u16 {
    let task_rows = edit_input_line_count(app.draft.text(), app.draft.cursor(), width);
    let notes_rows =
        edit_input_line_count(app.edit_notes().text(), app.edit_notes().cursor(), width);
    let fixed_rows = if app.selection.editing().is_some() {
        7
    } else {
        10
    };
    task_rows
        .saturating_add(notes_rows)
        .saturating_add(fixed_rows)
}

#[derive(Debug, Clone, Copy)]
struct EditAreas {
    task_label: Rect,
    task_input: Rect,
    preview: Option<Rect>,
    notes_label: Rect,
    notes_input: Rect,
    already_done: Option<Rect>,
    hint: Rect,
}

fn edit_areas(inner: Rect, app: &App) -> EditAreas {
    let content_width = inner.width.saturating_sub(INPUT_PREFIX_W);
    let task_desired = edit_input_line_count(app.draft.text(), app.draft.cursor(), content_width);
    let notes_desired = edit_input_line_count(
        app.edit_notes().text(),
        app.edit_notes().cursor(),
        content_width,
    );
    let editing = app.selection.editing().is_some();
    // The edit form has two labels, two spacers, and a hint. The add form
    // also includes a parse preview, Already done checkbox, and one spacer.
    let fixed_rows = if editing { 5 } else { 8 };
    let available = inner.height.saturating_sub(fixed_rows).max(2);
    let (task_rows, notes_rows) =
        allocate_edit_rows(task_desired, notes_desired, available, app.edit_field());
    if editing {
        let [
            task_label,
            task_input,
            _gap1,
            notes_label,
            notes_input,
            _gap2,
            hint,
        ] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(task_rows),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(notes_rows),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        EditAreas {
            task_label,
            task_input,
            preview: None,
            notes_label,
            notes_input,
            already_done: None,
            hint,
        }
    } else {
        let [
            task_label,
            task_input,
            preview,
            _gap1,
            notes_label,
            notes_input,
            _gap2,
            already_done,
            _gap3,
            hint,
        ] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(task_rows),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(notes_rows),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        EditAreas {
            task_label,
            task_input,
            preview: Some(preview),
            notes_label,
            notes_input,
            already_done: Some(already_done),
            hint,
        }
    }
}

fn allocate_edit_rows(
    task_desired: u16,
    notes_desired: u16,
    available: u16,
    active: EditField,
) -> (u16, u16) {
    let mut task = 1;
    let mut notes = 1;
    let mut remaining = available.saturating_sub(2);
    while remaining > 0 {
        let task_needs = task < task_desired;
        let notes_needs = notes < notes_desired;
        if !task_needs && !notes_needs {
            break;
        }
        let grow_task = match active {
            EditField::Task => task_needs || !notes_needs,
            EditField::Notes => !notes_needs && task_needs,
            EditField::AlreadyDone => task_needs || !notes_needs,
        };
        if grow_task {
            task = task.saturating_add(1);
        } else {
            notes = notes.saturating_add(1);
        }
        remaining -= 1;
    }
    (task, notes)
}

fn wrapped_cursor_row(lines: &[WrappedDraftLine], draft: &str, cursor: usize) -> usize {
    let cursor = cursor.min(draft.len());
    if cursor == draft.len() {
        return lines
            .iter()
            .position(|line| line.cursor_at_end)
            .unwrap_or_else(|| lines.len().saturating_sub(1));
    }
    lines
        .iter()
        .position(|line| cursor >= line.range.start && cursor < line.range.end)
        .unwrap_or_default()
}

fn byte_for_wrapped_position(draft: &str, line: &WrappedDraftLine, display_col: usize) -> usize {
    let mut used = 0usize;
    for (offset, symbol) in draft[line.range.clone()].grapheme_indices(true) {
        let glyph_width = UnicodeWidthStr::width(symbol);
        if glyph_width > 0 && display_col < used.saturating_add(glyph_width) {
            return line.range.start + offset;
        }
        used = used.saturating_add(glyph_width);
    }
    line.range.end
}

fn highlighted_wrapped_draft_lines<'a>(
    draft: &'a str,
    cursor: usize,
    width: u16,
    theme: &Theme,
) -> (Vec<Line<'a>>, Vec<WrappedDraftLine>) {
    let layout = wrapped_draft_lines(draft, cursor, width);
    let rendered = layout
        .iter()
        .map(|line| {
            Line::from(highlighted_draft_range_spans(
                draft,
                cursor,
                line.range.clone(),
                line.cursor_at_end,
                theme,
            ))
            .style(Style::default().bg(theme.panel))
        })
        .collect();
    (rendered, layout)
}

/// Render `draft` with the insertion point highlighted at byte offset `cursor`.
/// When the cursor sits past the last char, append a block glyph; otherwise the
/// character under the cursor is drawn with swapped fg/bg so it stays readable.
pub fn draft_cursor_spans<'a>(
    draft: &'a str,
    cursor: usize,
    fg: Color,
    bg: Color,
) -> Vec<Span<'a>> {
    let cursor = cursor.min(draft.len());
    let before = &draft[..cursor];
    let after = &draft[cursor..];
    let mut iter = after.char_indices();
    if let Some((_, _)) = iter.next() {
        let next = iter.next().map(|(i, _)| i).unwrap_or(after.len());
        let cursor_char = &after[..next];
        let rest = &after[next..];
        vec![
            Span::styled(before, Style::default().fg(fg)),
            Span::styled(cursor_char, Style::default().fg(bg).bg(fg)),
            Span::styled(rest, Style::default().fg(fg)),
        ]
    } else {
        vec![
            Span::styled(before, Style::default().fg(fg)),
            Span::styled("█", Style::default().fg(fg)),
        ]
    }
}

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let title = if app.selection.editing().is_some() {
        " EDIT TASK "
    } else if app.draft_parent().is_some() {
        " ADD SUB-TASK "
    } else {
        " ADD TASK "
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border).bg(theme.panel))
        .title(Line::from(vec![Span::styled(
            title,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )]))
        .style(Style::default().bg(theme.panel));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    render_edit_fields(frame, inner, app);
}

fn render_edit_fields(frame: &mut Frame, inner: Rect, app: &App) {
    let theme = app.theme();
    let areas = edit_areas(inner, app);
    render_edit_label(
        frame,
        areas.task_label,
        "TASK",
        app.edit_field() == EditField::Task,
        theme,
    );
    render_edit_field(
        frame,
        areas.task_input,
        app.draft.text(),
        app.draft.cursor(),
        app.edit_field() == EditField::Task,
        true,
        theme,
    );
    if let Some(preview_area) = areas.preview {
        frame.render_widget(
            Paragraph::new(preview_line(app)).style(Style::default().bg(theme.panel)),
            preview_area,
        );
    }
    render_edit_label(
        frame,
        areas.notes_label,
        "NOTES",
        app.edit_field() == EditField::Notes,
        theme,
    );
    render_edit_field(
        frame,
        areas.notes_input,
        app.edit_notes().text(),
        app.edit_notes().cursor(),
        app.edit_field() == EditField::Notes,
        false,
        theme,
    );
    if let Some(done_area) = areas.already_done {
        render_already_done(frame, done_area, app, theme);
    }
    let action = if app.edit_field() == EditField::AlreadyDone {
        " toggle · "
    } else {
        " save · "
    };
    let hint = Line::from(vec![
        Span::raw("  "),
        Span::styled("Tab", Style::default().fg(theme.accent)),
        Span::styled(" field · ", Style::default().fg(theme.dim)),
        Span::styled("Enter", Style::default().fg(theme.accent)),
        Span::styled(action, Style::default().fg(theme.dim)),
        Span::styled("Esc", Style::default().fg(theme.accent)),
        Span::styled(" cancel", Style::default().fg(theme.dim)),
    ])
    .style(Style::default().bg(theme.panel));
    frame.render_widget(Paragraph::new(hint), areas.hint);
}

fn render_already_done(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let active = app.edit_field() == EditField::AlreadyDone;
    let checked = app.add_already_done();
    let marker_style = Style::default()
        .fg(if active { theme.accent } else { theme.dim })
        .bg(theme.panel);
    let control_style = Style::default()
        .fg(if checked { theme.fg } else { theme.dim })
        .bg(theme.panel)
        .add_modifier(if checked {
            Modifier::BOLD
        } else {
            Modifier::empty()
        });
    let marker = if active { "  › " } else { "    " };
    let checkbox = if checked { "[x] " } else { "[ ] " };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(marker, marker_style),
            Span::styled(checkbox, control_style),
            Span::styled("Already done?", control_style),
        ]))
        .style(Style::default().bg(theme.panel)),
        area,
    );
}

fn render_edit_label(frame: &mut Frame, area: Rect, label: &str, active: bool, theme: &Theme) {
    let marker = if active { "  ● " } else { "    " };
    let style = if active {
        Style::default()
            .fg(theme.accent)
            .bg(theme.panel)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.dim).bg(theme.panel)
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(marker, style),
            Span::styled(label.to_string(), style),
        ])),
        area,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_edit_field(
    frame: &mut Frame,
    area: Rect,
    draft: &str,
    cursor: usize,
    active: bool,
    syntax: bool,
    theme: &Theme,
) {
    let [prefix_area, content_area] =
        Layout::horizontal([Constraint::Length(INPUT_PREFIX_W), Constraint::Min(0)]).areas(area);
    let arrow_style = Style::default()
        .fg(if active { theme.accent } else { theme.dim })
        .bg(theme.panel)
        .add_modifier(if active {
            Modifier::BOLD
        } else {
            Modifier::empty()
        });
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw("  "),
            Span::styled("› ", arrow_style),
        ]))
        .style(Style::default().bg(theme.panel)),
        prefix_area,
    );

    let layout = wrapped_draft_lines(draft, cursor, content_area.width);
    let lines = if active && syntax {
        highlighted_wrapped_draft_lines(draft, cursor, content_area.width, theme).0
    } else {
        plain_wrapped_draft_lines(draft, cursor, active, &layout, theme)
    };
    let cursor_row = wrapped_cursor_row(&layout, draft, cursor);
    let scroll_y = if active {
        cursor_row.saturating_sub(usize::from(content_area.height.saturating_sub(1)))
    } else {
        0
    };
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(theme.panel))
            .scroll((scroll_y.min(usize::from(u16::MAX)) as u16, 0)),
        content_area,
    );
}

fn plain_wrapped_draft_lines<'a>(
    draft: &'a str,
    cursor: usize,
    active: bool,
    layout: &[WrappedDraftLine],
    theme: &Theme,
) -> Vec<Line<'a>> {
    layout
        .iter()
        .map(|line| {
            let slice = &draft[line.range.clone()];
            let spans = if active
                && cursor >= line.range.start
                && (cursor < line.range.end || line.cursor_at_end)
            {
                draft_cursor_spans(
                    slice,
                    cursor.saturating_sub(line.range.start),
                    theme.fg,
                    theme.panel,
                )
            } else {
                vec![Span::styled(slice, Style::default().fg(theme.fg))]
            };
            Line::from(spans).style(Style::default().bg(theme.panel))
        })
        .collect()
}

fn preview_line<'a>(app: &App) -> Line<'a> {
    let theme = app.theme();
    let parsed = match app.preview_parse() {
        Some(r) => r,
        None => return Line::raw("").style(Style::default().bg(theme.panel)),
    };
    let mut spans: Vec<Span<'a>> = vec![Span::raw("  ")];
    match parsed {
        Ok(t) => {
            spans.push(Span::styled("ok ", Style::default().fg(theme.dim)));
            if let Some(p) = t.priority {
                spans.push(Span::styled("· ", Style::default().fg(theme.dim)));
                spans.push(Span::styled(
                    format!("pri {p} "),
                    Style::default()
                        .fg(theme.priority_color(p))
                        .add_modifier(Modifier::BOLD),
                ));
            }
            if let Some(d) = t.due.as_deref() {
                spans.push(Span::styled("· ", Style::default().fg(theme.dim)));
                spans.push(Span::styled(
                    format!("due {d} "),
                    Style::default().fg(theme.due),
                ));
            }
            if let Some(length) = crate::ui::task_length_label(&t) {
                spans.push(Span::styled("· ", Style::default().fg(theme.dim)));
                spans.push(Span::styled(
                    format!("length {length} "),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            let nc = t.contexts.len();
            if nc > 0 {
                spans.push(Span::styled("· ", Style::default().fg(theme.dim)));
            }
            if nc > 0 {
                spans.push(Span::styled(
                    format!("{nc} @"),
                    Style::default().fg(theme.dim),
                ));
                spans.push(Span::styled(
                    if nc == 1 { "context" } else { "contexts" },
                    Style::default().fg(theme.context),
                ));
            }
        }
        Err(e) => {
            spans.push(Span::styled(
                "err ",
                Style::default()
                    .fg(theme.overdue)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(format!("{e}"), Style::default().fg(theme.dim)));
        }
    }
    Line::from(spans).style(Style::default().bg(theme.panel))
}

pub fn render_prompt(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let (sigil, label) = match app.mode {
        Mode::PromptContext => ("@", " TOGGLE CONTEXT "),
        Mode::PromptSaveFilter => ("✦", " SAVE FILTER AS "),
        _ => return,
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border).bg(theme.panel))
        .title(Line::from(Span::styled(
            label,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(theme.panel));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [_p, input_area, _p2] = Layout::vertical([
        Constraint::Length(0),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .areas(inner);

    let mut spans = vec![
        Span::raw("  "),
        Span::styled(
            sigil,
            Style::default()
                .fg(if sigil == "@" {
                    theme.context
                } else {
                    theme.accent
                })
                .add_modifier(Modifier::BOLD),
        ),
    ];
    spans.extend(draft_cursor_spans(
        app.draft.text(),
        app.draft.cursor(),
        theme.fg,
        theme.panel,
    ));
    let line = Line::from(spans).style(Style::default().bg(theme.panel));
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(theme.panel)),
        input_area,
    );
}

/// Colored example tokens illustrating the todo.txt format.
/// Used by both the empty state and the add/edit dialog so they stay in sync.
pub fn format_hint_spans<'a>(theme: &Theme) -> Vec<Span<'a>> {
    use ratatui::style::Modifier;
    vec![
        Span::styled(
            "(A) ",
            Style::default()
                .fg(theme.pri_a)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("Buy milk ", Style::default().fg(theme.fg)),
        Span::styled("@home ", Style::default().fg(theme.context)),
        Span::styled("due:2026-05-12", Style::default().fg(theme.due)),
    ]
}

/// Floating suggestion popup anchored just below the add/edit dialog.
/// `dlg` is the dialog rect we're attached to; `screen` is the full frame
/// area, used to keep the popup on-screen when the dialog is near the bottom
/// or right edge. No-op when the popup is hidden.
pub fn render_autocomplete(frame: &mut Frame, dlg: Rect, screen: Rect, app: &App) {
    if !app.autocomplete_visible() {
        return;
    }
    let matches = app.autocomplete_matches();
    if matches.is_empty() {
        return;
    }
    let theme = app.theme();
    let kind = match app.autocomplete_target() {
        Some(t) => t.kind,
        None => return,
    };
    let (sigil, sigil_color) = match kind {
        TokenKind::Context => ('@', theme.context),
    };

    let longest = matches.iter().map(|s| s.chars().count()).max().unwrap_or(0);
    // +3 = leading space, sigil, trailing space.
    let popup_w: u16 = (((longest as u16).saturating_add(3)).max(16)).min(dlg.width.max(16));
    let popup_h: u16 = matches.len() as u16;

    // Anchor below the dialog, aligned to the input prefix ("  › " = 4 cols).
    let mut popup_x = dlg.x + 4;
    let mut popup_y = dlg.y + dlg.height;
    // Keep on-screen when the dialog hugs the bottom/right edge.
    let max_x = screen.x + screen.width.saturating_sub(popup_w);
    let max_y = screen.y + screen.height.saturating_sub(popup_h);
    if popup_x > max_x {
        popup_x = max_x;
    }
    if popup_y > max_y {
        popup_y = max_y;
    }

    let area = Rect {
        x: popup_x,
        y: popup_y,
        width: popup_w,
        height: popup_h,
    };
    frame.render_widget(Clear, area);

    let selected = app.draft.autocomplete_index().min(matches.len() - 1);
    let lines: Vec<Line> = matches
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let is_sel = i == selected;
            let bg = if is_sel { theme.accent } else { theme.panel };
            let fg = if is_sel { theme.bg } else { theme.fg };
            Line::from(vec![
                Span::styled(
                    format!(" {}", sigil),
                    Style::default()
                        .fg(sigil_color)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("{} ", s), Style::default().fg(fg).bg(bg)),
            ])
            .style(Style::default().bg(bg))
        })
        .collect();

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.panel)),
        area,
    );
}

pub fn hit_insert(dlg: Rect, screen: Rect, app: &App, x: u16, y: u16) -> Option<DialogHit> {
    let overlay_hit = match app.draft.overlay() {
        Some(DraftOverlay::SlashMenu(_)) => hit_slash_menu(dlg, screen, app, x, y),
        Some(DraftOverlay::Calendar(_)) => hit_calendar(dlg, screen, app, x, y),
        Some(DraftOverlay::RecurrenceBuilder(_)) => hit_recurrence_builder(dlg, screen, app, x, y),
        Some(DraftOverlay::PriorityChooser(_)) => hit_priority_chooser(dlg, screen, x, y),
        None => hit_autocomplete(dlg, screen, app, x, y),
    };
    overlay_hit.or_else(|| hit_insert_input(dlg, app, x, y))
}

pub fn hit_prompt(dlg: Rect, screen: Rect, app: &App, x: u16, y: u16) -> Option<DialogHit> {
    hit_autocomplete(dlg, screen, app, x, y).or_else(|| hit_prompt_input(dlg, app, x, y))
}

/// Start byte of the rendered `due:<value>` token under a click in the
/// existing-task editor. Returning the token identity rather than the exact
/// character lets two clicks anywhere on the same token form a double-click,
/// including when a narrow dialog hard-wraps the token across rows.
pub fn hit_edit_due_token(dlg: Rect, app: &App, x: u16, y: u16) -> Option<usize> {
    if app.selection.editing().is_none() || app.draft.overlay().is_some() {
        return None;
    }
    let areas = edit_areas(inner_rect(dlg), app);
    let byte =
        hit_wrapped_edit_field(areas.task_input, app.draft.text(), app.draft.cursor(), x, y)?;
    classify_draft(app.draft.text())
        .into_iter()
        .find_map(|(range, kind)| {
            (kind == SegmentKind::Due && range.contains(&byte)).then_some(range.start)
        })
}

fn hit_autocomplete(dlg: Rect, screen: Rect, app: &App, x: u16, y: u16) -> Option<DialogHit> {
    if !app.autocomplete_visible() {
        return None;
    }
    let matches = app.autocomplete_matches();
    if matches.is_empty() {
        return None;
    }
    let longest = matches.iter().map(|s| s.chars().count()).max().unwrap_or(0);
    let popup_w: u16 = (((longest as u16).saturating_add(3)).max(16)).min(dlg.width.max(16));
    let popup_h: u16 = matches.len() as u16;
    let area = anchor_below_dialog(dlg, screen, popup_w, popup_h);
    if !crate::ui::contains(area, x, y) {
        return None;
    }
    let idx = usize::from(y.saturating_sub(area.y));
    (idx < matches.len()).then_some(DialogHit::Autocomplete(idx))
}

fn hit_insert_input(dlg: Rect, app: &App, x: u16, y: u16) -> Option<DialogHit> {
    let inner = inner_rect(dlg);
    let areas = edit_areas(inner, app);
    if let Some(byte) =
        hit_wrapped_edit_field(areas.task_input, app.draft.text(), app.draft.cursor(), x, y)
    {
        return Some(DialogHit::EditTaskCursor(byte));
    }
    if let Some(byte) = hit_wrapped_edit_field(
        areas.notes_input,
        app.edit_notes().text(),
        app.edit_notes().cursor(),
        x,
        y,
    ) {
        return Some(DialogHit::EditNotesCursor(byte));
    }
    if areas
        .already_done
        .is_some_and(|area| crate::ui::contains(area, x, y))
    {
        return Some(DialogHit::AddAlreadyDone);
    }
    None
}

fn hit_wrapped_edit_field(area: Rect, draft: &str, cursor: usize, x: u16, y: u16) -> Option<usize> {
    let [_prefix_area, content_area] =
        Layout::horizontal([Constraint::Length(INPUT_PREFIX_W), Constraint::Min(0)]).areas(area);
    if !crate::ui::contains(content_area, x, y) {
        return None;
    }
    let layout = wrapped_draft_lines(draft, cursor, content_area.width);
    let cursor_row = wrapped_cursor_row(&layout, draft, cursor);
    let scroll_y = cursor_row.saturating_sub(usize::from(content_area.height.saturating_sub(1)));
    let visual_row = usize::from(y.saturating_sub(content_area.y)).saturating_add(scroll_y);
    let line = layout.get(visual_row)?;
    let col = usize::from(x.saturating_sub(content_area.x));
    Some(byte_for_wrapped_position(draft, line, col))
}

fn hit_prompt_input(dlg: Rect, app: &App, x: u16, y: u16) -> Option<DialogHit> {
    let inner = inner_rect(dlg);
    let [_p, input_area, _p2] = Layout::vertical([
        Constraint::Length(0),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .areas(inner);
    if !crate::ui::contains(input_area, x, y) {
        return None;
    }
    let draft_x = input_area.x.saturating_add(3);
    if x < draft_x {
        return Some(DialogHit::DraftCursor(0));
    }
    let col = usize::from(x.saturating_sub(draft_x));
    Some(DialogHit::DraftCursor(byte_for_char_col(
        app.draft.text(),
        col,
    )))
}

fn hit_slash_menu(dlg: Rect, screen: Rect, app: &App, x: u16, y: u16) -> Option<DialogHit> {
    let matches = app.slash_matches();
    if matches.is_empty() {
        return None;
    }
    let label_w = matches
        .iter()
        .map(|e| e.label.chars().count())
        .max()
        .unwrap_or(0);
    let desc_w = matches
        .iter()
        .map(|e| e.description.chars().count())
        .max()
        .unwrap_or(0);
    let cmd_w = matches
        .iter()
        .map(|e| e.cmd.chars().count())
        .max()
        .unwrap_or(0);
    let content_w = label_w + 4 + desc_w + 4 + cmd_w + 4;
    let popup_w: u16 = (content_w as u16).max(60).min(screen.width.max(40));
    let popup_h: u16 = matches.len() as u16 + 5;
    let area = anchor_below_dialog(dlg, screen, popup_w, popup_h);
    let inner = inner_rect(area);
    if !crate::ui::contains(inner, x, y) {
        return None;
    }
    let row = usize::from(y.saturating_sub(inner.y));
    let idx = row.checked_sub(1)?;
    (idx < matches.len()).then_some(DialogHit::Slash(idx))
}

/// Anchor a popup `popup_w` × `popup_h` cells just below `dlg`, clamping into
/// `screen` so it stays visible at the bottom/right edges. Mirrors the
/// `render_autocomplete` placement code so every overlay floats in the same
/// place.
fn anchor_below_dialog(dlg: Rect, screen: Rect, popup_w: u16, popup_h: u16) -> Rect {
    let mut popup_x = dlg.x + 4;
    let mut popup_y = dlg.y + dlg.height;
    let max_x = screen.x + screen.width.saturating_sub(popup_w);
    let max_y = screen.y + screen.height.saturating_sub(popup_h);
    if popup_x > max_x {
        popup_x = max_x;
    }
    if popup_y > max_y {
        popup_y = max_y;
    }
    Rect {
        x: popup_x,
        y: popup_y,
        width: popup_w,
        height: popup_h,
    }
}

fn inner_rect(area: Rect) -> Rect {
    Rect {
        x: area.x.saturating_add(1),
        y: area.y.saturating_add(1),
        width: area.width.saturating_sub(2),
        height: area.height.saturating_sub(2),
    }
}

fn byte_for_char_col(s: &str, col: usize) -> usize {
    s.char_indices()
        .nth(col)
        .map(|(idx, _)| idx)
        .unwrap_or(s.len())
}

fn hit_calendar(dlg: Rect, screen: Rect, app: &App, x: u16, y: u16) -> Option<DialogHit> {
    use chrono::{Datelike, NaiveDate};

    let state = app.calendar_state()?;
    let popup_w: u16 = 50u16.min(screen.width.max(40));
    let popup_h: u16 = 13;
    let area = anchor_below_dialog(dlg, screen, popup_w, popup_h);
    let inner = inner_rect(area);
    if !crate::ui::contains(inner, x, y) {
        return None;
    }

    let rel_y = y.saturating_sub(inner.y);
    let rel_x = x.saturating_sub(inner.x);
    let focused = state.focused;

    if rel_y == 0 {
        let month_label = format!("{} {}", month_name(focused.month()), focused.year());
        let next_start = 2 + 3 + month_label.chars().count() as u16;
        if (2..5).contains(&rel_x) {
            return Some(DialogHit::CalendarPrevMonth);
        }
        if (next_start..next_start.saturating_add(3)).contains(&rel_x) {
            return Some(DialogHit::CalendarNextMonth);
        }
        return None;
    }

    let first_of_month =
        NaiveDate::from_ymd_opt(focused.year(), focused.month(), 1).unwrap_or(focused);
    let grid = calendar_cells(first_of_month, app.prefs.week_start);
    let week_rows = grid.len() as u16;

    if (2..2 + week_rows).contains(&rel_y) && rel_x >= 2 {
        let col = (rel_x - 2) / 4;
        if col < 7 {
            let week = usize::from(rel_y - 2);
            if let Some(n) = grid
                .get(week)
                .and_then(|row| row.get(usize::from(col)))
                .copied()
                .flatten()
                && let Some(date) = NaiveDate::from_ymd_opt(focused.year(), focused.month(), n)
            {
                return Some(DialogHit::CalendarDay(date));
            }
        }
    }

    if rel_y == week_rows + 4 {
        return calendar_footer_hit(rel_x);
    }
    None
}

fn calendar_footer_hit(rel_x: u16) -> Option<DialogHit> {
    let mut cursor = 2u16;
    for (key, label, hit) in [
        ("t", "today", DialogHit::CalendarToday),
        ("T", "tmw", DialogHit::CalendarTomorrow),
        ("w", "+1w", DialogHit::CalendarWeek),
        ("m", "+1mo", DialogHit::CalendarMonth),
        ("x", "clear", DialogHit::CalendarClear),
    ] {
        let width = key.chars().count() as u16 + label.chars().count() as u16 + 2;
        if rel_x >= cursor && rel_x < cursor.saturating_add(width) {
            return Some(hit);
        }
        cursor = cursor.saturating_add(width).saturating_add(2);
    }
    None
}

fn hit_recurrence_builder(dlg: Rect, screen: Rect, app: &App, x: u16, y: u16) -> Option<DialogHit> {
    let state = app.recurrence_state()?;
    let popup_w: u16 = 60;
    let popup_h: u16 = 9;
    let area = anchor_below_dialog(dlg, screen, popup_w, popup_h);
    let inner = inner_rect(area);
    if !crate::ui::contains(inner, x, y) {
        return None;
    }
    let rel_y = y.saturating_sub(inner.y);
    let rel_x = x.saturating_sub(inner.x);

    if rel_y == 1 {
        let mut cursor = 2u16 + 6; // "  " + "every "
        let interval_w = state.interval.to_string().chars().count() as u16 + 2;
        if rel_x >= cursor && rel_x < cursor.saturating_add(interval_w) {
            return Some(DialogHit::RecurrenceField(BuilderField::Interval));
        }
        cursor = cursor.saturating_add(interval_w).saturating_add(2);
        for unit in REC_UNIT_ORDER.iter().copied() {
            let label = match unit {
                RecUnit::Day => "day",
                RecUnit::Week => "week",
                RecUnit::Month => "month",
                RecUnit::Year => "year",
                RecUnit::BusinessDay => "weekday",
            };
            let width = label.chars().count() as u16 + 2;
            if rel_x >= cursor && rel_x < cursor.saturating_add(width) {
                return Some(DialogHit::RecurrenceUnit(unit));
            }
            cursor = cursor.saturating_add(width);
        }
    }

    if rel_y == 3 {
        let strict_start = 2u16 + 6; // "  " + "mode  "
        let strict_w = " strict ".chars().count() as u16;
        let after_start = strict_start.saturating_add(strict_w).saturating_add(1);
        let after_w = " after-complete ".chars().count() as u16;
        if rel_x >= strict_start && rel_x < strict_start.saturating_add(strict_w) {
            return Some(DialogHit::RecurrenceStrict(true));
        }
        if rel_x >= after_start && rel_x < after_start.saturating_add(after_w) {
            return Some(DialogHit::RecurrenceStrict(false));
        }
        return Some(DialogHit::RecurrenceField(BuilderField::Mode));
    }

    if rel_y == 7 {
        if (20..32).contains(&rel_x) {
            return Some(DialogHit::RecurrenceAccept);
        }
        if rel_x >= 36 {
            return Some(DialogHit::RecurrenceCancel);
        }
    }
    None
}

fn hit_priority_chooser(dlg: Rect, screen: Rect, x: u16, y: u16) -> Option<DialogHit> {
    let popup_w: u16 = 24;
    let popup_h: u16 = 8;
    let area = anchor_below_dialog(dlg, screen, popup_w, popup_h);
    let inner = inner_rect(area);
    if !crate::ui::contains(inner, x, y) {
        return None;
    }
    let row = y.saturating_sub(inner.y);
    (row < 4).then_some(DialogHit::Priority(row as u8))
}

/// Dispatch to the right per-overlay render function. Returns true when an
/// overlay rendered, so the caller can skip the regular autocomplete popup.
pub fn render_overlay(frame: &mut Frame, dlg: Rect, screen: Rect, app: &App) -> bool {
    match app.draft.overlay() {
        Some(DraftOverlay::SlashMenu(_)) => {
            render_slash_menu(frame, dlg, screen, app);
            true
        }
        Some(DraftOverlay::Calendar(_)) => {
            render_calendar(frame, dlg, screen, app);
            true
        }
        Some(DraftOverlay::RecurrenceBuilder(_)) => {
            render_recurrence_builder(frame, dlg, screen, app);
            true
        }
        Some(DraftOverlay::PriorityChooser(_)) => {
            render_priority_chooser(frame, dlg, screen, app);
            true
        }
        None => false,
    }
}

fn render_slash_menu(frame: &mut Frame, dlg: Rect, screen: Rect, app: &App) {
    let theme = app.theme();
    let matches = app.slash_matches();
    if matches.is_empty() {
        return;
    }
    let selected = app.slash_selected();

    // Width: longest label + spacer + longest description + spacer + cmd.
    let label_w = matches
        .iter()
        .map(|e| e.label.chars().count())
        .max()
        .unwrap_or(0);
    let desc_w = matches
        .iter()
        .map(|e| e.description.chars().count())
        .max()
        .unwrap_or(0);
    let cmd_w = matches
        .iter()
        .map(|e| e.cmd.chars().count())
        .max()
        .unwrap_or(0);
    let content_w = label_w + 4 + desc_w + 4 + cmd_w + 4; // padding/spacers
    // Wider than the dialog on purpose so the footer hint fits — anchor
    // placement clamps to the screen edge below.
    let popup_w: u16 = (content_w as u16).max(60).min(screen.width.max(40));
    // Title row + entries + spacer + footer + 2 borders.
    let popup_h: u16 = matches.len() as u16 + 5;

    let area = anchor_below_dialog(dlg, screen, popup_w, popup_h);
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border).bg(theme.panel))
        .style(Style::default().bg(theme.panel));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();
    lines.push(
        Line::from(vec![
            Span::raw(" "),
            Span::styled(
                "ATTACH METADATA",
                Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
            ),
        ])
        .style(Style::default().bg(theme.panel)),
    );
    for (i, entry) in matches.iter().enumerate() {
        let is_sel = i == selected;
        let bg = if is_sel { theme.cursor } else { theme.panel };
        let label_style = if is_sel {
            Style::default()
                .fg(theme.fg)
                .bg(bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.fg).bg(bg)
        };
        let desc_style = Style::default().fg(theme.dim).bg(bg);
        let cmd_style = Style::default().fg(theme.dim).bg(bg);

        // Right-align the /cmd by padding between description and cmd.
        let label_w_pad = label_w + 2;
        let desc_w_pad = desc_w + 2;
        let total = inner.width as usize;
        let used = 2 + label_w_pad + desc_w_pad + entry.cmd.chars().count() + 1;
        let pad = total.saturating_sub(used);

        let label_padded = pad_to(entry.label, label_w_pad);
        let desc_padded = pad_to(entry.description, desc_w_pad);
        lines.push(
            Line::from(vec![
                Span::styled("  ", Style::default().bg(bg)),
                Span::styled(label_padded, label_style),
                Span::styled(desc_padded, desc_style),
                Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                Span::styled(entry.cmd.to_string(), cmd_style),
                Span::styled(" ", Style::default().bg(bg)),
            ])
            .style(Style::default().bg(bg)),
        );
    }
    lines.push(Line::raw("").style(Style::default().bg(theme.panel)));
    lines.push(slash_footer(theme));

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.panel)),
        inner,
    );
}

fn pad_to(s: &str, width: usize) -> String {
    let n = s.chars().count();
    if n >= width {
        s.to_string()
    } else {
        let mut out = String::with_capacity(s.len() + (width - n));
        out.push_str(s);
        for _ in n..width {
            out.push(' ');
        }
        out
    }
}

fn slash_footer<'a>(theme: &Theme) -> Line<'a> {
    Line::from(vec![
        Span::raw("  "),
        Span::styled(
            "↑↓",
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" pick · ", Style::default().fg(theme.dim)),
        Span::styled(
            "Enter",
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" insert · ", Style::default().fg(theme.dim)),
        Span::styled(
            "Esc",
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" dismiss · type to filter", Style::default().fg(theme.dim)),
    ])
    .style(Style::default().bg(theme.panel))
}

fn render_calendar(frame: &mut Frame, dlg: Rect, screen: Rect, app: &App) {
    let theme = app.theme();
    let Some(state) = app.calendar_state() else {
        return;
    };
    let popup_w: u16 = 50u16.min(screen.width.max(40));
    let popup_h: u16 = 13;
    let area = anchor_below_dialog(dlg, screen, popup_w, popup_h);
    frame.render_widget(Clear, area);
    let label = match state.target {
        CalendarTarget::Due => "DUE",
        CalendarTarget::Threshold => "THRESHOLD",
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border).bg(theme.panel))
        .title(Line::from(Span::styled(
            format!(" {label} "),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(theme.panel));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    use chrono::{Datelike, NaiveDate};
    let focused = state.focused;
    let today = NaiveDate::parse_from_str(app.today(), "%Y-%m-%d").ok();
    let first_of_month =
        NaiveDate::from_ymd_opt(focused.year(), focused.month(), 1).unwrap_or(focused);
    let mut lines: Vec<Line> = Vec::new();
    // Header: « Month YYYY »
    let header = Line::from(vec![
        Span::raw("  "),
        Span::styled("‹  ", Style::default().fg(theme.dim)),
        Span::styled(
            format!("{} {}", month_name(focused.month()), focused.year()),
            Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ›", Style::default().fg(theme.dim)),
    ])
    .style(Style::default().bg(theme.panel));
    lines.push(header);
    // Each weekday label occupies the same four-cell column as a day number.
    let dow_header = match app.prefs.week_start {
        WeekStart::Sunday => "  S   M   T   W   T   F   S ",
        WeekStart::Monday => "  M   T   W   T   F   S   S ",
    };
    let dow = Line::from(vec![
        Span::raw("  "),
        Span::styled(dow_header, Style::default().fg(theme.dim)),
    ])
    .style(Style::default().bg(theme.panel));
    lines.push(dow);
    for row in calendar_cells(first_of_month, app.prefs.week_start) {
        let mut spans: Vec<Span> = vec![Span::raw("  ")];
        for cell in row {
            match cell {
                None => spans.push(Span::styled("    ", Style::default().bg(theme.panel))),
                Some(n) => {
                    let date = NaiveDate::from_ymd_opt(focused.year(), focused.month(), n);
                    let is_today = today == date;
                    let is_focus = focused.day() == n;
                    let mut style = Style::default().fg(theme.fg).bg(theme.panel);
                    if is_today {
                        style = style.fg(theme.today);
                    }
                    if is_focus {
                        style = style.bg(theme.cursor).add_modifier(Modifier::BOLD);
                    }
                    spans.push(Span::styled(format!(" {:>2} ", n), style));
                }
            }
        }
        lines.push(Line::from(spans).style(Style::default().bg(theme.panel)));
    }
    // Spacer + focused-date label.
    lines.push(Line::raw("").style(Style::default().bg(theme.panel)));
    lines.push(
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                format_focused(focused),
                Style::default().fg(theme.due).add_modifier(Modifier::BOLD),
            ),
        ])
        .style(Style::default().bg(theme.panel)),
    );
    lines.push(calendar_footer(theme));

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.panel)),
        inner,
    );
}

fn calendar_footer<'a>(theme: &Theme) -> Line<'a> {
    let chip = |k: &'static str, label: &'static str| -> Vec<Span<'a>> {
        vec![
            Span::styled(
                k,
                Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {label} "), Style::default().fg(theme.dim)),
        ]
    };
    let mut spans = vec![Span::raw("  ")];
    spans.extend(chip("t", "today"));
    spans.push(Span::styled("· ", Style::default().fg(theme.dim)));
    spans.extend(chip("T", "tmw"));
    spans.push(Span::styled("· ", Style::default().fg(theme.dim)));
    spans.extend(chip("w", "+1w"));
    spans.push(Span::styled("· ", Style::default().fg(theme.dim)));
    spans.extend(chip("m", "+1mo"));
    spans.push(Span::styled("· ", Style::default().fg(theme.dim)));
    spans.extend(chip("x", "clear"));
    Line::from(spans).style(Style::default().bg(theme.panel))
}

fn render_recurrence_builder(frame: &mut Frame, dlg: Rect, screen: Rect, app: &App) {
    let theme = app.theme();
    let Some(state) = app.recurrence_state() else {
        return;
    };
    let popup_w: u16 = 60;
    let popup_h: u16 = 9;
    let area = anchor_below_dialog(dlg, screen, popup_w, popup_h);
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border).bg(theme.panel))
        .title(Line::from(Span::styled(
            " ↻ REPEAT ",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(theme.panel));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let pill = |label: &str, focused: bool, theme: &Theme| -> Span<'static> {
        let bg = if focused { theme.cursor } else { theme.panel };
        let fg = theme.fg;
        let m = if focused {
            Modifier::BOLD
        } else {
            Modifier::empty()
        };
        Span::styled(
            format!(" {label} "),
            Style::default().fg(fg).bg(bg).add_modifier(m),
        )
    };

    let interval_focus = state.field == BuilderField::Interval;
    let unit_focus = state.field == BuilderField::Unit;
    let mode_focus = state.field == BuilderField::Mode;

    // every {N} day/weekday/week/month/year. A weekday means Mon-Fri; use a
    // familiar label here while retaining todo.txt's standard `b` unit. The
    // cycle and renderer share REC_UNIT_ORDER so they cannot drift apart.
    let mut every_spans: Vec<Span> = vec![
        Span::raw("  "),
        Span::styled("every ", Style::default().fg(theme.dim)),
        pill(&state.interval.to_string(), interval_focus, theme),
        Span::raw("  "),
    ];
    for unit in REC_UNIT_ORDER.iter().copied() {
        let sel = state.unit == unit;
        let label = match unit {
            crate::recurrence::RecUnit::Day => "day",
            crate::recurrence::RecUnit::Week => "week",
            crate::recurrence::RecUnit::Month => "month",
            crate::recurrence::RecUnit::Year => "year",
            crate::recurrence::RecUnit::BusinessDay => "weekday",
        };
        let focused = unit_focus && sel;
        let style = if sel {
            Style::default()
                .fg(theme.fg)
                .bg(if focused { theme.accent } else { theme.cursor })
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.dim).bg(theme.panel)
        };
        every_spans.push(Span::styled(format!(" {label} "), style));
    }
    let line1 = Line::from(every_spans).style(Style::default().bg(theme.panel));

    // mode  strict / after-complete    next: ...
    let strict_label = " strict ";
    let after_label = " after-complete ";
    let mode_bg_strict = if state.strict {
        theme.cursor
    } else {
        theme.panel
    };
    let mode_bg_after = if !state.strict {
        theme.cursor
    } else {
        theme.panel
    };
    let mode_emph_strict = if mode_focus && state.strict {
        theme.accent
    } else {
        mode_bg_strict
    };
    let mode_emph_after = if mode_focus && !state.strict {
        theme.accent
    } else {
        mode_bg_after
    };
    let mut line2_spans: Vec<Span> = vec![
        Span::raw("  "),
        Span::styled("mode  ", Style::default().fg(theme.dim)),
        Span::styled(
            strict_label,
            Style::default()
                .fg(theme.fg)
                .bg(mode_emph_strict)
                .add_modifier(if state.strict {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ),
        Span::raw(" "),
        Span::styled(
            after_label,
            Style::default()
                .fg(theme.fg)
                .bg(mode_emph_after)
                .add_modifier(if !state.strict {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ),
    ];
    let next = crate::app::recurrence_next_preview(state, app.today())
        .map(format_focused)
        .unwrap_or_else(|| "—".into());
    let next_label = format!("next: {next}");
    // Measure the already-built left side instead of hardcoding a width that
    // silently drifts when the mode-line copy changes. The `+ 2` keeps a
    // 2-cell margin from the right border when there's room.
    let left_width: usize = line2_spans.iter().map(|s| s.content.chars().count()).sum();
    let next_pad =
        (inner.width as usize).saturating_sub(left_width + next_label.chars().count() + 2);
    line2_spans.push(Span::styled(
        " ".repeat(next_pad),
        Style::default().bg(theme.panel),
    ));
    line2_spans.push(Span::styled(next_label, Style::default().fg(theme.dim)));
    let line2 = Line::from(line2_spans).style(Style::default().bg(theme.panel));

    let value = crate::app::format_rec_value(state);
    let line_preview = Line::from(vec![
        Span::raw("  "),
        Span::styled("→ writes ", Style::default().fg(theme.dim)),
        Span::styled(
            format!("rec:{value}"),
            Style::default().fg(theme.due).add_modifier(Modifier::BOLD),
        ),
    ])
    .style(Style::default().bg(theme.panel));

    let lines = vec![
        Line::raw("").style(Style::default().bg(theme.panel)),
        line1,
        Line::raw("").style(Style::default().bg(theme.panel)),
        line2,
        Line::raw("").style(Style::default().bg(theme.panel)),
        line_preview,
        Line::raw("").style(Style::default().bg(theme.panel)),
        rec_footer(theme),
    ];

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.panel)),
        inner,
    );
}

fn rec_footer<'a>(theme: &Theme) -> Line<'a> {
    Line::from(vec![
        Span::raw("  "),
        Span::styled(
            "hjkl",
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" move · ", Style::default().fg(theme.dim)),
        Span::styled(
            "+/-",
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" adjust · ", Style::default().fg(theme.dim)),
        Span::styled(
            "Enter",
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" save · ", Style::default().fg(theme.dim)),
        Span::styled(
            "Esc",
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" cancel", Style::default().fg(theme.dim)),
    ])
    .style(Style::default().bg(theme.panel))
}

fn render_priority_chooser(frame: &mut Frame, dlg: Rect, screen: Rect, app: &App) {
    let theme = app.theme();
    let Some(state) = app.priority_state() else {
        return;
    };
    let popup_w: u16 = 24;
    let popup_h: u16 = 8;
    let area = anchor_below_dialog(dlg, screen, popup_w, popup_h);
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border).bg(theme.panel))
        .title(Line::from(Span::styled(
            " PRIORITY ",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(theme.panel));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows: [(u8, &str, ratatui::style::Color); 4] = [
        (0, "(A)", theme.pri_a),
        (1, "(B)", theme.pri_b),
        (2, "(C)", theme.pri_c),
        (3, "clear", theme.dim),
    ];
    let mut lines: Vec<Line> = Vec::new();
    for (i, label, color) in rows {
        let is_sel = state.selected == i;
        let bg = if is_sel { theme.cursor } else { theme.panel };
        let m = if is_sel {
            Modifier::BOLD
        } else {
            Modifier::empty()
        };
        lines.push(
            Line::from(vec![
                Span::styled("  ", Style::default().bg(bg)),
                Span::styled(
                    label.to_string(),
                    Style::default().fg(color).bg(bg).add_modifier(m),
                ),
                Span::styled(
                    " ".repeat((inner.width as usize).saturating_sub(2 + label.chars().count())),
                    Style::default().bg(bg),
                ),
            ])
            .style(Style::default().bg(bg)),
        );
    }
    lines.push(Line::raw("").style(Style::default().bg(theme.panel)));
    lines.push(
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "jk",
                Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" move · ", Style::default().fg(theme.dim)),
            Span::styled(
                "Enter",
                Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" set", Style::default().fg(theme.dim)),
        ])
        .style(Style::default().bg(theme.panel)),
    );

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.panel)),
        inner,
    );
}

fn days_in_month(year: i32, month: u32) -> u32 {
    use chrono::NaiveDate;
    let (ny, nm) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first_next = NaiveDate::from_ymd_opt(ny, nm, 1);
    let first_this = NaiveDate::from_ymd_opt(year, month, 1);
    match (first_next, first_this) {
        (Some(n), Some(t)) => (n - t).num_days() as u32,
        _ => 30,
    }
}

/// Build a calendar grid with column zero aligned to the configured week
/// start. Explicit cells remove the coupled arithmetic that caused day 1 to
/// render one weekday early.
fn calendar_cells(
    first_of_month: chrono::NaiveDate,
    week_start: WeekStart,
) -> Vec<[Option<u32>; 7]> {
    use chrono::Datelike;

    let lead = match week_start {
        WeekStart::Sunday => first_of_month.weekday().num_days_from_sunday(),
        WeekStart::Monday => first_of_month.weekday().num_days_from_monday(),
    } as i64;
    let days = days_in_month(first_of_month.year(), first_of_month.month()) as i64;
    let mut weeks = Vec::new();
    let mut start = -lead;
    while start < days {
        let mut row = [None; 7];
        for (col, cell) in row.iter_mut().enumerate() {
            let idx = start + col as i64;
            if (0..days).contains(&idx) {
                *cell = Some((idx + 1) as u32);
            }
        }
        weeks.push(row);
        start += 7;
    }
    weeks
}

fn month_name(m: u32) -> &'static str {
    match m {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => "?",
    }
}

fn format_focused(d: chrono::NaiveDate) -> String {
    use chrono::Datelike;
    let dow = match d.weekday() {
        chrono::Weekday::Mon => "Mon",
        chrono::Weekday::Tue => "Tue",
        chrono::Weekday::Wed => "Wed",
        chrono::Weekday::Thu => "Thu",
        chrono::Weekday::Fri => "Fri",
        chrono::Weekday::Sat => "Sat",
        chrono::Weekday::Sun => "Sun",
    };
    let mon = match d.month() {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "?",
    };
    format!("{dow} {mon} {}", d.day())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    use crate::app::{App, Mode, WeekStart};
    use crate::config::Config;

    /// Pull just the rows immediately below the centered Insert dialog where
    /// the popup floats — avoids matching against sidebar context names.
    fn popup_region_text(buf: &Buffer) -> String {
        // Mirror the dialog placement in `ui::draw`: 8 rows tall, centered.
        // The popup begins at dlg.y + dlg.height and is up to 8 rows tall.
        let rows = buf.area.height;
        let cols = buf.area.width;
        let dlg_h: u16 = 8;
        let dlg_y = (rows.saturating_sub(dlg_h)) / 2;
        let popup_top = dlg_y + dlg_h;
        let popup_bottom = (popup_top + 8).min(rows);
        let mut out = String::new();
        for y in popup_top..popup_bottom {
            for x in 0..cols {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn build_insert_app(seed: &str, draft: &str) -> App {
        let path = std::env::temp_dir().join(format!(
            "tuxedo-dialog-test-{}-{}.txt",
            std::process::id(),
            seed.len(),
        ));
        std::fs::write(&path, seed).unwrap();
        let mut app = App::new(
            path,
            seed.to_string(),
            "2026-05-06".to_string(),
            Config::default(),
        );
        app.mode = Mode::Insert;
        app.draft_set_insert(draft.to_string());
        app
    }

    #[test]
    fn calendar_cells_place_every_day_under_the_correct_weekday() {
        let first = chrono::NaiveDate::from_ymd_opt(2026, 5, 1).unwrap();
        let sunday = super::calendar_cells(first, WeekStart::Sunday);
        assert_eq!(sunday[0], [None, None, None, None, None, Some(1), Some(2)]);
        let monday = super::calendar_cells(first, WeekStart::Monday);
        assert_eq!(
            monday[0],
            [None, None, None, None, Some(1), Some(2), Some(3)]
        );
        let days: Vec<u32> = sunday.iter().flatten().flatten().copied().collect();
        assert_eq!(days, (1..=31).collect::<Vec<_>>());
    }

    #[test]
    fn classify_plain_text_is_all_plain() {
        let r = super::classify_draft("Hello world");
        assert!(
            r.iter()
                .all(|(_, k)| matches!(k, super::SegmentKind::Plain))
        );
        let mut prev = 0;
        for (range, _) in &r {
            assert_eq!(range.start, prev);
            prev = range.end;
        }
        assert_eq!(prev, "Hello world".len());
    }

    #[test]
    fn classify_priority_at_start() {
        let r = super::classify_draft("(A) Hello");
        assert!(matches!(r[0].1, super::SegmentKind::Priority('A')));
        assert_eq!(r[0].0, 0..3);
    }

    #[test]
    fn classify_creation_date() {
        let r = super::classify_draft("2026-05-01 Hello");
        assert!(matches!(r[0].1, super::SegmentKind::Date));
        assert_eq!(r[0].0, 0..10);
    }

    #[test]
    fn classify_context_token() {
        let s = "Hello @home";
        let r = super::classify_draft(s);
        let ctx = r
            .iter()
            .find(|(_, k)| matches!(k, super::SegmentKind::Context))
            .unwrap();
        assert_eq!(&s[ctx.0.clone()], "@home");
    }

    #[test]
    fn classify_due_keyvalue() {
        let s = "Hello due:2026-05-15";
        let r = super::classify_draft(s);
        let due = r
            .iter()
            .find(|(_, k)| matches!(k, super::SegmentKind::Due))
            .unwrap();
        assert_eq!(&s[due.0.clone()], "due:2026-05-15");
    }

    #[test]
    fn classify_other_keyvalue() {
        let s = "Hello rec:1w";
        let r = super::classify_draft(s);
        let kv = r
            .iter()
            .find(|(_, k)| matches!(k, super::SegmentKind::KeyValue))
            .unwrap();
        assert_eq!(&s[kv.0.clone()], "rec:1w");
    }

    #[test]
    fn classify_full_line_covers_all_bytes() {
        let s = "(A) 2026-05-01 Buy milk +shop @home due:2026-05-12";
        let r = super::classify_draft(s);
        let mut prev = 0;
        for (range, _) in &r {
            assert_eq!(range.start, prev);
            prev = range.end;
        }
        assert_eq!(prev, s.len());
        assert!(matches!(r[0].1, super::SegmentKind::Priority('A')));
    }

    #[test]
    fn classify_done_marker_then_date() {
        let s = "x 2026-05-05 thing";
        let r = super::classify_draft(s);
        let date_seg = r
            .iter()
            .find(|(_, k)| matches!(k, super::SegmentKind::Date))
            .unwrap();
        assert_eq!(&s[date_seg.0.clone()], "2026-05-05");
    }

    #[test]
    fn classify_lone_sigil_stays_plain() {
        // A bare "+" or "@" with no following text shouldn't get a sigil
        // colour — it's just a character the user is mid-typing.
        let s = "Foo + bar";
        let r = super::classify_draft(s);
        let plus = r
            .iter()
            .find(|(range, _)| &s[range.clone()] == "+")
            .expect("lone + should appear as its own segment");
        assert!(matches!(plus.1, super::SegmentKind::Plain));
    }

    /// Pull the rendered screen text. Tests search for dialog-only labels and
    /// values, so calculating a second copy of the dialog's dynamic height is
    /// unnecessary and would make wrapping tests brittle.
    fn dialog_inner_text(buf: &Buffer) -> String {
        let rows = buf.area.height;
        let cols = buf.area.width;
        let mut out = String::new();
        for y in 0..rows {
            for x in 0..cols {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn add_task_wraps_to_keep_cursor_visible_for_long_draft() {
        // Add and Edit share the wrapped Task field, so a long capture remains
        // visible instead of being cut off at the right edge.
        let tail = "ZZSCROLLTAIL";
        let draft = format!("{}{}", "x".repeat(80), tail);
        let app = build_insert_app("plain\n", &draft);
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let text = dialog_inner_text(buf);
        assert!(
            text.contains(tail),
            "wrapped Task field should keep the cursor end ({tail}) visible:\n{text}"
        );
    }

    #[test]
    fn edit_task_wraps_words_into_contiguous_clickable_rows() {
        let draft = "alpha beta gamma";
        let lines = super::wrapped_draft_lines(draft, 0, 12);
        let visible: Vec<&str> = lines
            .iter()
            .map(|line| &draft[line.range.clone()])
            .collect();
        assert_eq!(visible, ["alpha beta ", "gamma"]);
        assert_eq!(
            super::byte_for_wrapped_position(draft, &lines[1], 2),
            draft.find("gamma").unwrap() + 2
        );
    }

    #[test]
    fn edit_task_dialog_grows_and_keeps_wrapped_tail_visible() {
        let draft = "Revise the launch checklist with exact owners, deadlines, handoff criteria, dependency notes, and the final WRAPPEDTAIL marker";
        let mut app = build_insert_app("plain\n", draft);
        app.selection.enter_edit(0);
        let screen = Rect::new(0, 0, 80, 30);
        let areas = crate::ui::frame_areas(screen, &app);
        let dlg = crate::ui::insert_dialog_rect(screen, areas.center, &app);
        assert!(dlg.height > 8, "long edits should make the dialog taller");

        let backend = TestBackend::new(screen.width, screen.height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let mut text = String::new();
        for y in dlg.y..dlg.y.saturating_add(dlg.height) {
            for x in dlg.x..dlg.x.saturating_add(dlg.width) {
                text.push_str(buf[(x, y)].symbol());
            }
            text.push('\n');
        }
        assert!(
            text.contains("WRAPPEDTAIL"),
            "the complete task tail should remain visible:\n{text}"
        );
    }

    #[test]
    fn input_click_places_caret_on_wrapped_edit_row() {
        let mut app = build_insert_app("plain\n", "alpha beta gamma");
        app.selection.enter_edit(0);
        let screen = Rect::new(0, 0, 40, 24);
        let dlg = Rect::new(10, 7, 20, 10);

        // A 20-column dialog leaves 14 columns after borders and the prompt.
        // "gamma" wraps to row two; its third character is byte 13.
        assert_eq!(
            super::hit_insert(dlg, screen, &app, dlg.x + 7, dlg.y + 3),
            Some(super::DialogHit::EditTaskCursor(13))
        );
    }

    #[test]
    fn due_token_hit_target_survives_hard_wrapping() {
        let draft = "x due:2026-08-17 y";
        let mut app = build_insert_app("plain\n", draft);
        app.selection.enter_edit(0);
        let dlg = Rect::new(10, 5, 16, 12);
        let due_start = draft.find("due:").unwrap();
        let hit_rows = (dlg.y..dlg.y.saturating_add(dlg.height))
            .filter(|&y| {
                (dlg.x..dlg.x.saturating_add(dlg.width))
                    .any(|x| super::hit_edit_due_token(dlg, &app, x, y) == Some(due_start))
            })
            .collect::<Vec<_>>();

        assert!(
            hit_rows.len() >= 2,
            "the narrow field should split the due token across clickable rows"
        );
    }

    #[test]
    fn notes_field_wraps_and_maps_clicks_to_its_own_caret() {
        let mut app = build_insert_app(
            concat!(
                r#"plain notes:"alpha beta gamma delta epsilon zeta eta theta""#,
                "\n"
            ),
            "plain",
        );
        assert!(app.begin_task_edit(0));
        app.edit_set_field(crate::app::EditField::Notes);
        let screen = Rect::new(0, 0, 60, 24);
        let areas = crate::ui::frame_areas(screen, &app);
        let dlg = crate::ui::insert_dialog_rect(screen, areas.center, &app);

        let backend = TestBackend::new(screen.width, screen.height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let mut text = String::new();
        for y in dlg.y..dlg.y.saturating_add(dlg.height) {
            for x in dlg.x..dlg.x.saturating_add(dlg.width) {
                text.push_str(buf[(x, y)].symbol());
            }
            text.push('\n');
        }
        assert!(text.contains("NOTES"), "{text}");
        assert!(!text.contains("optional"), "{text}");
        assert!(!text.contains("Optional details"), "{text}");
        assert!(
            text.contains("theta"),
            "wrapped notes tail missing:\n{text}"
        );

        let inner = super::inner_rect(dlg);
        let edit = super::edit_areas(inner, &app);
        let click_x = edit.notes_input.x + super::INPUT_PREFIX_W + 2;
        let click_y = edit.notes_input.y;
        assert!(matches!(
            super::hit_insert(dlg, screen, &app, click_x, click_y),
            Some(super::DialogHit::EditNotesCursor(_))
        ));
    }

    #[test]
    fn add_form_exposes_clickable_notes_and_already_done_controls() {
        let mut app = build_insert_app("plain\n", "Capture completed task @Paul");
        let screen = Rect::new(0, 0, 100, 30);
        let center = crate::ui::frame_areas(screen, &app).center;
        let dlg = crate::ui::insert_dialog_rect(screen, center, &app);
        let areas = super::edit_areas(super::inner_rect(dlg), &app);

        assert!(matches!(
            super::hit_insert(
                dlg,
                screen,
                &app,
                areas.notes_input.x + super::INPUT_PREFIX_W,
                areas.notes_input.y,
            ),
            Some(super::DialogHit::EditNotesCursor(0))
        ));
        let done = areas.already_done.expect("add form checkbox");
        assert_eq!(
            super::hit_insert(dlg, screen, &app, done.x + 4, done.y),
            Some(super::DialogHit::AddAlreadyDone)
        );

        let dim = app.theme().dim;
        let fg = app.theme().fg;
        let backend = TestBackend::new(screen.width, screen.height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
        let unchecked = terminal.backend().buffer();
        assert_eq!(unchecked[(done.x + 4, done.y)].fg, dim);
        let unchecked_text = (done.x..done.x.saturating_add(done.width))
            .map(|x| unchecked[(x, done.y)].symbol())
            .collect::<String>();
        assert!(unchecked_text.contains("[ ] Already done?"));

        app.toggle_add_already_done();
        terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
        let checked = terminal.backend().buffer();
        assert_eq!(checked[(done.x + 4, done.y)].fg, fg);
        let checked_text = (done.x..done.x.saturating_add(done.width))
            .map(|x| checked[(x, done.y)].symbol())
            .collect::<String>();
        assert!(checked_text.contains("[x] Already done?"));
    }

    #[test]
    fn input_click_places_caret_while_metadata_overlay_is_open() {
        let mut app = build_insert_app("plain\n", "move caret here");
        app.draft
            .set_overlay(Some(crate::app::DraftOverlay::PriorityChooser(
                crate::app::PriorityChooserState { selected: 0 },
            )));
        let screen = Rect::new(0, 0, 80, 30);
        let center = crate::ui::frame_areas(screen, &app).center;
        let dlg = crate::ui::insert_dialog_rect(screen, center, &app);
        let areas = super::edit_areas(super::inner_rect(dlg), &app);

        assert!(matches!(
            super::hit_insert(
                dlg,
                screen,
                &app,
                areas.task_input.x + super::INPUT_PREFIX_W + 2,
                areas.task_input.y,
            ),
            Some(super::DialogHit::EditTaskCursor(2))
        ));
    }

    #[test]
    fn preview_line_shows_priority_chip() {
        let app = build_insert_app("plain\n", "(A) Buy milk");
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let text = dialog_inner_text(terminal.backend().buffer());
        assert!(text.contains("ok"), "preview should say 'ok'\n{text}");
        assert!(
            text.contains("pri A"),
            "preview should show 'pri A'\n{text}"
        );
    }

    #[test]
    fn preview_line_shows_length_chip() {
        let app = build_insert_app("plain\n", "Write proposal l:1h");
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let text = dialog_inner_text(terminal.backend().buffer());
        assert!(
            text.contains("length 1h"),
            "preview should show 'length 1h'\n{text}"
        );
    }

    #[test]
    fn preview_line_blank_when_draft_empty() {
        let app = build_insert_app("plain\n", "");
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let text = dialog_inner_text(terminal.backend().buffer());
        // No "ok" or "err" badge when draft is empty.
        assert!(
            !text.contains("ok "),
            "empty draft should not render preview\n{text}"
        );
        assert!(
            !text.contains("err "),
            "empty draft should not render preview\n{text}"
        );
    }

    #[test]
    fn autocomplete_popup_hidden_when_no_token() {
        let app = build_insert_app("(A) 2026-05-01 a @uniquecontext\n", "plain text");
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let popup = popup_region_text(terminal.backend().buffer());
        assert!(
            !popup.contains("uniquecontext"),
            "popup region should not list corpus when no active token\n{popup}"
        );
    }

    #[test]
    fn autocomplete_popup_filters_by_context_kind() {
        let app = build_insert_app("(A) 2026-05-01 a +uniqueprojname @uniquecontext\n", "Foo @");
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let popup = popup_region_text(terminal.backend().buffer());
        assert!(
            popup.contains("uniquecontext"),
            "expected context value in popup\n{popup}"
        );
        assert!(
            !popup.contains("uniqueprojname"),
            "context popup must not list plus-prefixed legacy tags\n{popup}"
        );
    }

    fn build_prompt_app(seed: &str, draft: &str, mode: Mode) -> App {
        let path = std::env::temp_dir().join(format!(
            "tuxedo-prompt-dialog-test-{}-{}.txt",
            std::process::id(),
            seed.len(),
        ));
        std::fs::write(&path, seed).unwrap();
        let mut app = App::new(
            path,
            seed.to_string(),
            "2026-05-06".to_string(),
            Config::default(),
        );
        app.mode = mode;
        app.draft_set(draft.to_string());
        app
    }

    fn prompt_popup_region_text(buf: &Buffer) -> String {
        let rows = buf.area.height;
        let cols = buf.area.width;
        let dlg_h: u16 = 5; // PROMPT_H
        let dlg_y = (rows.saturating_sub(dlg_h)) / 2;
        let popup_top = dlg_y + dlg_h;
        let popup_bottom = (popup_top + 8).min(rows);
        let mut out = String::new();
        for y in popup_top..popup_bottom {
            for x in 0..cols {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn prompt_autocomplete_popup_renders_context_matches() {
        let app = build_prompt_app(
            "(A) 2026-05-01 a @work\n(A) 2026-05-01 b @health\n",
            "hea",
            Mode::PromptContext,
        );
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let popup = prompt_popup_region_text(terminal.backend().buffer());
        assert!(
            popup.contains("health"),
            "expected 'health' in popup\n{popup}"
        );
        assert!(
            !popup.contains("work"),
            "expected 'work' not to be in popup (doesn't match 'hea')\n{popup}"
        );
    }
}
