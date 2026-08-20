use chrono::{Local, NaiveDateTime, Timelike};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, GcalTodayStatus};
use crate::gcal::SyncedTaskEvent;
use crate::theme::Theme;
use crate::todo::{self, Task};
use crate::ui::task_row::{due_label, due_token_style, is_url_token, url_token_style};

const CALENDAR_BLOCK_MINUTES: usize = 15;

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    super::fill_bg(frame, area, Style::default().bg(theme.panel));

    let [detail_area, calendar_area] =
        Layout::vertical([Constraint::Ratio(1, 2), Constraint::Ratio(1, 2)]).areas(area);
    render_task_detail(frame, detail_area, app);
    render_gcal_calendar(frame, calendar_area, app);
}

fn render_task_detail(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let task = app.cur_task();
    // Wrap to the actual pane width minus 1-char left padding and 1-char
    // safety margin on the right. Floor at 16 so a tiny pane still wraps.
    let wrap_w = (area.width as usize).saturating_sub(2).max(16);
    let lines = build_detail_lines(theme, task, app.today(), wrap_w);
    let para = Paragraph::new(lines).style(Style::default().bg(theme.panel).fg(theme.fg));
    frame.render_widget(para, area);
}

fn render_gcal_calendar(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let width = area.width as usize;
    let now = Local::now().naive_local();
    let lines = build_gcal_lines(
        theme,
        app.gcal_today_status(),
        app.gcal_today_events(),
        now,
        width,
    );
    let para = Paragraph::new(lines).style(Style::default().bg(theme.panel).fg(theme.fg));
    frame.render_widget(para, area);
}

fn build_detail_lines<'a>(
    theme: &Theme,
    task: Option<&'a Task>,
    today: &'a str,
    wrap_w: usize,
) -> Vec<Line<'a>> {
    let mut rows: Vec<Line> = Vec::new();
    rows.push(line_panel(
        theme,
        vec![Span::styled(
            " DETAIL",
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        )],
    ));
    rows.push(line_panel(theme, vec![Span::raw(" ")]));
    let Some(t) = task else {
        rows.push(line_panel(
            theme,
            vec![Span::styled(" (no task)", Style::default().fg(theme.dim))],
        ));
        return rows;
    };

    let priority_value = if let Some(p) = t.priority {
        Span::styled(
            format!("({p})"),
            Style::default()
                .fg(theme.priority_color(p))
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::raw("")
    };
    rows.push(line_panel(
        theme,
        vec![
            Span::styled(" priority  ", Style::default().fg(theme.dim)),
            priority_value,
        ],
    ));
    if let Some(notes) = t.notes.as_deref() {
        let label = " notes     ";
        let continuation = "           ";
        let note_width = wrap_w.saturating_sub(label.len()).max(1);
        for (index, line) in wrap_plain_text(notes, note_width).into_iter().enumerate() {
            rows.push(line_panel(
                theme,
                vec![
                    Span::styled(
                        if index == 0 { label } else { continuation },
                        Style::default().fg(theme.dim),
                    ),
                    Span::styled(line, Style::default().fg(theme.fg)),
                ],
            ));
        }
    }
    rows.push(line_panel(
        theme,
        vec![
            Span::styled(" created   ", Style::default().fg(theme.dim)),
            Span::styled(
                t.created_date.as_deref().unwrap_or("—"),
                Style::default().fg(theme.fg),
            ),
        ],
    ));
    rows.push(line_panel(
        theme,
        vec![
            Span::styled(" last modified  ", Style::default().fg(theme.dim)),
            Span::styled(
                t.inferred_modified_date().unwrap_or("—"),
                Style::default().fg(theme.fg),
            ),
        ],
    ));
    if let Some(due) = &t.due {
        rows.push(line_panel(
            theme,
            vec![
                Span::styled(" due       ", Style::default().fg(theme.dim)),
                Span::styled(due.as_str(), Style::default().fg(theme.fg)),
                Span::raw("  "),
                Span::styled(due_label(due, today), Style::default().fg(theme.overdue)),
            ],
        ));
    }
    if let Some(length) = crate::ui::task_length_label(t) {
        rows.push(line_panel(
            theme,
            vec![
                Span::styled(" length    ", Style::default().fg(theme.dim)),
                Span::styled(length, Style::default().fg(theme.accent)),
            ],
        ));
    }
    if t.depth > 0 {
        rows.push(line_panel(
            theme,
            vec![
                Span::styled(" nesting   ", Style::default().fg(theme.dim)),
                Span::styled(
                    format!("level {}", t.depth),
                    Style::default().fg(theme.subtask),
                ),
            ],
        ));
    }
    rows.push(line_panel(
        theme,
        vec![
            Span::styled(" contexts  ", Style::default().fg(theme.dim)),
            Span::styled(
                t.contexts
                    .iter()
                    .map(|c| format!("@{c}"))
                    .collect::<Vec<_>>()
                    .join(" "),
                Style::default().fg(theme.context),
            ),
        ],
    ));
    if t.done {
        rows.push(line_panel(
            theme,
            vec![
                Span::styled(" done      ", Style::default().fg(theme.dim)),
                Span::styled(
                    t.done_date.as_deref().unwrap_or(""),
                    Style::default().fg(theme.done),
                ),
            ],
        ));
    }
    rows.push(line_panel(theme, vec![Span::raw(" ")]));
    rows.push(line_panel(
        theme,
        vec![Span::styled(
            " RAW",
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        )],
    ));
    rows.push(line_panel(theme, vec![Span::raw(" ")]));
    let mut state = RawWalk::default();
    for chunk in wrap_words(&t.raw, wrap_w) {
        let mut spans: Vec<Span> = vec![Span::raw(" ")];
        let mut words = chunk.into_iter();
        if let Some(first) = words.next() {
            spans.push(style_raw_token(first, t, today, theme, &mut state));
        }
        for w in words {
            spans.push(Span::raw(" "));
            spans.push(style_raw_token(w, t, today, theme, &mut state));
        }
        rows.push(line_panel(theme, spans));
    }
    rows
}

#[derive(Default)]
struct RawWalk {
    done_marker_consumed: bool,
    priority_consumed: bool,
}

fn style_raw_token<'a>(
    token: &'a str,
    task: &Task,
    today: &str,
    theme: &Theme,
    state: &mut RawWalk,
) -> Span<'a> {
    if task.done && !state.done_marker_consumed {
        state.done_marker_consumed = true;
        if token == "x" {
            return Span::styled(token, Style::default().fg(theme.done));
        }
    }
    if !state.priority_consumed
        && let Some(p) = task.priority
        && token.len() == 3
        && token.as_bytes()[0] == b'('
        && token.as_bytes()[1] == p as u8
        && token.as_bytes()[2] == b')'
    {
        state.priority_consumed = true;
        return Span::styled(
            token,
            Style::default()
                .fg(theme.priority_color(p))
                .add_modifier(Modifier::BOLD),
        );
    }
    if let Some(rest) = token.strip_prefix("due:") {
        return Span::styled(token, due_token_style(task.done, rest, today, theme));
    }
    if token.strip_prefix("l:").is_some_and(|v| !v.is_empty()) {
        return Span::styled(
            token,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        );
    }
    if is_url_token(token) {
        return Span::styled(token, url_token_style(task.done, theme));
    }
    if token.len() > 1 && token.starts_with('@') {
        return Span::styled(token, Style::default().fg(theme.context));
    }
    Span::styled(token, Style::default().fg(theme.fg))
}

fn line_panel<'a>(theme: &Theme, spans: Vec<Span<'a>>) -> Line<'a> {
    Line::from(spans).style(Style::default().bg(theme.panel))
}

/// Wrap `s` to roughly `width` graphemes, returning each output line as a
/// vector of borrowed words. Borrowing avoids the per-frame `String` alloc
/// that the previous `Vec<String>` form forced on every render.
fn wrap_words(s: &str, width: usize) -> Vec<Vec<&str>> {
    let mut out: Vec<Vec<&str>> = Vec::new();
    let mut acc: Vec<&str> = Vec::new();
    let mut acc_len = 0;
    for word in todo::tokens(s)
        .into_iter()
        .filter(|token| !todo::is_internal_metadata_token(token))
        .map(|token| token.raw)
    {
        let wlen = word.chars().count();
        let extra = if acc.is_empty() { 0 } else { 1 };
        if acc_len + wlen + extra > width && !acc.is_empty() {
            out.push(std::mem::take(&mut acc));
            acc_len = 0;
        }
        if !acc.is_empty() {
            acc_len += 1;
        }
        acc.push(word);
        acc_len += wlen;
    }
    if !acc.is_empty() {
        out.push(acc);
    }
    out
}

fn wrap_plain_text(s: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    for word in s.split_whitespace() {
        let word_width = UnicodeWidthStr::width(word);
        if !current.is_empty() && current_width.saturating_add(1 + word_width) <= width {
            current.push(' ');
            current.push_str(word);
            current_width += 1 + word_width;
            continue;
        }
        if !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            current_width = 0;
        }
        if word_width <= width {
            current.push_str(word);
            current_width = word_width;
            continue;
        }
        for grapheme in word.graphemes(true) {
            let grapheme_width = UnicodeWidthStr::width(grapheme);
            if current_width > 0 && current_width.saturating_add(grapheme_width) > width {
                lines.push(std::mem::take(&mut current));
                current_width = 0;
            }
            current.push_str(grapheme);
            current_width = current_width.saturating_add(grapheme_width);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn build_gcal_lines(
    theme: &Theme,
    status: GcalTodayStatus<'_>,
    events: &[SyncedTaskEvent],
    now: NaiveDateTime,
    width: usize,
) -> Vec<Line<'static>> {
    let mut rows: Vec<Line<'static>> = Vec::new();
    rows.push(padded_panel_line(
        " CALENDAR",
        width,
        Style::default()
            .fg(theme.dim)
            .bg(theme.panel)
            .add_modifier(Modifier::BOLD),
    ));
    rows.push(padded_panel_line(
        " ",
        width,
        Style::default().fg(theme.fg).bg(theme.panel),
    ));

    match status {
        GcalTodayStatus::Unloaded => {
            rows.push(padded_panel_line(
                " gcal not loaded",
                width,
                Style::default().fg(theme.dim).bg(theme.panel),
            ));
            return rows;
        }
        GcalTodayStatus::Loading if events.is_empty() => {
            rows.push(padded_panel_line(
                " loading synced tasks...",
                width,
                Style::default().fg(theme.dim).bg(theme.panel),
            ));
            return rows;
        }
        GcalTodayStatus::Loading => rows.push(padded_panel_line(
            " refreshing synced tasks...",
            width,
            Style::default().fg(theme.dim).bg(theme.panel),
        )),
        GcalTodayStatus::Error(e) if events.is_empty() => {
            rows.push(padded_panel_line(
                &format!(
                    " gcal unavailable: {}",
                    truncate_chars(e, width.saturating_sub(19))
                ),
                width,
                Style::default().fg(theme.overdue).bg(theme.panel),
            ));
            return rows;
        }
        GcalTodayStatus::Error(e) => rows.push(padded_panel_line(
            &format!(
                " gcal stale: {}",
                truncate_chars(e, width.saturating_sub(13))
            ),
            width,
            Style::default().fg(theme.overdue).bg(theme.panel),
        )),
        GcalTodayStatus::Ready => {}
    }

    if events.is_empty() {
        rows.push(padded_panel_line(
            " no synced tasks today",
            width,
            Style::default().fg(theme.dim).bg(theme.panel),
        ));
        return rows;
    }

    for event in events {
        rows.extend(event_block_lines(theme, width, now, event));
    }
    rows
}

fn event_block_lines(
    theme: &Theme,
    width: usize,
    now: NaiveDateTime,
    event: &SyncedTaskEvent,
) -> Vec<Line<'static>> {
    let duration = event_duration_minutes(event);
    let rows = duration.div_ceil(CALENDAR_BLOCK_MINUTES).max(1);
    let past = event.end <= now;
    let active = event.start <= now && now < event.end;
    let style = if past {
        Style::default()
            .fg(theme.dim)
            .bg(theme.panel)
            .add_modifier(Modifier::DIM)
    } else if active {
        Style::default()
            .fg(theme.fg)
            .bg(theme.selected)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.fg).bg(theme.cursor)
    };

    let time = format!("{}-{}: ", format_time(event.start), format_time(event.end));
    let title_width = width.saturating_sub(3).saturating_sub(time.chars().count());
    let title = truncate_chars(&event.title, title_width);
    let first = format!(" | {time}{title}");
    let mut out = vec![padded_panel_line(&first, width, style)];
    for _ in 1..rows {
        out.push(padded_panel_line(" |", width, style));
    }
    out
}

fn event_duration_minutes(event: &SyncedTaskEvent) -> usize {
    (event.end - event.start).num_minutes().max(1) as usize
}

fn format_time(dt: NaiveDateTime) -> String {
    format!("{}:{:02}", dt.hour(), dt.minute())
}

fn padded_panel_line(text: &str, width: usize, style: Style) -> Line<'static> {
    let mut s = truncate_chars(text, width);
    let len = s.chars().count();
    if len < width {
        s.push_str(&" ".repeat(width - len));
    }
    Line::from(Span::styled(s, style))
}

fn truncate_chars(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    if max <= 3 {
        return s.chars().take(max).collect();
    }
    let mut out: String = s.chars().take(max - 3).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    fn line_text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn detail_separates_created_and_modified_without_leaking_raw_metadata() {
        let task = todo::parse_line("2026-05-01 Draft report @Paul modified:2026-07-20").unwrap();
        let lines = build_detail_lines(&crate::theme::MUTED, Some(&task), "2026-07-20", 80);
        let text = lines.iter().map(line_text).collect::<Vec<_>>();

        assert!(
            text.iter()
                .any(|line| line.contains("created") && line.contains("2026-05-01"))
        );
        assert!(
            text.iter()
                .any(|line| line.contains("last modified") && line.contains("2026-07-20"))
        );
        assert!(!text.iter().any(|line| line.contains("modified:")));

        let legacy = todo::parse_line("2026-05-01 Legacy task").unwrap();
        let legacy_text = build_detail_lines(&crate::theme::MUTED, Some(&legacy), "2026-07-20", 80)
            .iter()
            .map(line_text)
            .collect::<Vec<_>>();
        assert!(
            legacy_text
                .iter()
                .any(|line| line.contains("last modified") && line.contains("2026-05-01"))
        );

        let undated = todo::parse_line("Undated legacy task").unwrap();
        let undated_text =
            build_detail_lines(&crate::theme::MUTED, Some(&undated), "2026-07-20", 80)
                .iter()
                .map(line_text)
                .collect::<Vec<_>>();
        assert!(
            undated_text
                .iter()
                .any(|line| line.contains("last modified") && line.contains('—'))
        );
    }

    #[test]
    fn detail_wraps_all_inline_notes_and_hides_the_storage_token_from_raw() {
        let task = todo::parse_line(
            r#"2026-05-01 Draft @Paul notes:"Confirm the exact owner with Cleveland Clinic before sending the final message""#,
        )
        .unwrap();
        let lines = build_detail_lines(&crate::theme::MUTED, Some(&task), "2026-07-20", 24);
        let text = lines.iter().map(line_text).collect::<Vec<_>>();
        assert!(text.iter().any(|line| line.contains(" notes     Confirm")));
        assert!(text.iter().any(|line| line.contains("Cleveland")));
        assert!(text.iter().any(|line| line.contains("final message")));
        assert!(text.iter().all(|line| !line.contains("notes:")));
    }

    #[test]
    fn gcal_calendar_scales_blocks_in_fifteen_minute_rows() {
        let events = vec![
            SyncedTaskEvent {
                key: "line:1:abc".to_string(),
                title: "email back Alif for journal club / Journal".to_string(),
                start: dt("2026-06-28 08:20"),
                end: dt("2026-06-28 08:50"),
            },
            SyncedTaskEvent {
                key: "line:2:def".to_string(),
                title: "lunch-yui-style roasted tomato sourdough".to_string(),
                start: dt("2026-06-28 09:00"),
                end: dt("2026-06-28 10:15"),
            },
        ];

        let lines = build_gcal_lines(
            &crate::theme::MUTED,
            GcalTodayStatus::Ready,
            &events,
            dt("2026-06-28 08:55"),
            40,
        );
        let text: Vec<String> = lines.iter().map(line_text).collect();

        assert!(
            text.iter()
                .any(|line| line.contains("8:20-8:50: email back Alif"))
        );
        assert!(!text.iter().any(|line| line.contains("now ")));

        let half_hour_idx = text
            .iter()
            .position(|line| line.contains("8:20-8:50: email back Alif"))
            .unwrap();
        assert_eq!(text[half_hour_idx + 1].trim(), "|");

        let seventy_five_min_idx = text
            .iter()
            .position(|line| line.contains("9:00-10:15: lunch-yui-style"))
            .unwrap();
        for offset in 1..=4 {
            assert_eq!(text[seventy_five_min_idx + offset].trim(), "|");
        }
    }
}
