use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::{App, GroupKey, ListDueBucket, Mode};
use crate::theme::Theme;
use crate::ui::{header, keep_cursor_visible, task_row};

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    super::fill_bg(frame, area, Style::default().bg(theme.bg));

    let [header_area, _spacer, body_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .areas(area);

    let filter_label = header::filter_label(&app.filter);
    header::render(
        frame,
        header_area,
        theme,
        header::HeaderProps {
            title: Some(&display_path(&app.file_path)),
            // title: None,
            // file: &display_path(&app.file_path),
            count: app.visible_indices().len(),
            sort: app.sort_label(),
            filter: filter_label.as_deref(),
        },
    );

    if app.tasks().is_empty() {
        crate::ui::empty::render(frame, body_area, app);
        return;
    }

    let visible = app.visible_indices();
    let groups = app.visible_groups();
    let mut lines: Vec<Line> = Vec::new();
    let mut cursor_line: Option<usize> = None;
    let now = chrono::Local::now().naive_local();

    if visible.is_empty() {
        lines.push(Line::from(Span::styled(
            "   no tasks match".to_string(),
            Style::default().fg(theme.dim),
        )));
    } else {
        let blank = super::density_blank_lines(app.prefs.density);
        let counts = group_counts(groups);
        let last = visible.len().saturating_sub(1);
        let mut last_group: Option<&GroupKey> = None;

        for (i, (&abs, gk)) in visible.iter().zip(groups.iter()).enumerate() {
            // Emit a section header on group transitions. `GroupKey::None`
            // means the active sort is `Sort::File`; we never render a header
            // for it, so the layout is identical to the pre-grouping version.
            if !matches!(gk, GroupKey::None) && last_group != Some(gk) {
                if !lines.is_empty() {
                    push_blanks(&mut lines, blank);
                }
                lines.push(group_header(theme, gk, counts.lookup(gk)));
                last_group = Some(gk);
            }

            let task = &app.tasks()[abs];
            let opts = task_row::RowOpts {
                idx_label: i,
                cursor: i == app.cursor && app.mode != Mode::Help && app.mode != Mode::Settings,
                multi_mode: app.effective_mode() == Mode::Visual,
                multi_checked: app.selection.is_selected(abs),
                selected: app.selection.is_selected(abs) || app.pending_nest_source() == Some(abs),
                calendar_active: app.task_has_current_gcal_event_at(abs, now),
                show_line_num: app.prefs.layout.line_num,
                has_children: app
                    .tasks()
                    .get(abs + 1)
                    .is_some_and(|next| next.depth > task.depth),
                display_depth: None,
                match_term: if app.filter.search.is_empty() {
                    None
                } else {
                    Some(&app.filter.search)
                },
                today: app.today(),
                hidden_keys: &app.prefs.hidden_keys,
            };
            if i == app.cursor {
                cursor_line = Some(lines.len());
            }
            lines.push(task_row::build_line(task, opts, theme));
            if matches!(gk, GroupKey::None) && i != last {
                for _ in 0..blank {
                    lines.push(Line::raw(""));
                }
            }
        }
    }

    let scroll_cell = &app.view_scroll;
    let scroll = keep_cursor_visible(
        scroll_cell.get(),
        cursor_line,
        body_area.height,
        lines.len(),
    );
    scroll_cell.set(scroll);

    let para = Paragraph::new(lines)
        .style(Style::default().bg(theme.bg).fg(theme.fg))
        .scroll((scroll, 0));
    frame.render_widget(para, body_area);
}

pub fn hit_cursor(area: Rect, app: &App, x: u16, y: u16) -> Option<usize> {
    let body_area = body_area(area);
    if !super::contains(body_area, x, y) {
        return None;
    }
    let scroll = usize::from(app.view_scroll.get());
    let line = usize::from(y.saturating_sub(body_area.y)).saturating_add(scroll);
    task_line_map(app).get(line).copied().flatten()
}

pub fn body_area(area: Rect) -> Rect {
    let [_header_area, _spacer, body_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .areas(area);
    body_area
}

fn task_line_map(app: &App) -> Vec<Option<usize>> {
    if app.tasks().is_empty() {
        return Vec::new();
    }
    let visible = app.visible_indices();
    let groups = app.visible_groups();
    let mut out: Vec<Option<usize>> = Vec::new();

    if visible.is_empty() {
        out.push(None);
        return out;
    }

    let blank = super::density_blank_lines(app.prefs.density);
    let last = visible.len().saturating_sub(1);
    let mut last_group: Option<&GroupKey> = None;

    for (i, gk) in groups.iter().enumerate() {
        if !matches!(gk, GroupKey::None) && last_group != Some(gk) {
            if !out.is_empty() {
                out.extend(std::iter::repeat_n(None, blank));
            }
            out.push(None);
            last_group = Some(gk);
        }

        out.push(Some(i));
        if matches!(gk, GroupKey::None) && i != last {
            out.extend(std::iter::repeat_n(None, blank));
        }
    }
    out
}

fn display_path(p: &std::path::Path) -> String {
    if let Some(home) = std::env::var_os("HOME")
        && let Ok(rel) = p.strip_prefix(&home)
    {
        return format!("~/{}", rel.display());
    }
    p.display().to_string()
}

/// Tally rows per `GroupKey` so each header can show its count without an
/// extra rescan during the render loop. Keyed by a stable string form so
/// `GroupKey::ListPriority(None)` and `ListPriority(Some('A'))` don't collide.
struct GroupCounts {
    inner: std::collections::HashMap<String, usize>,
}

impl GroupCounts {
    fn lookup(&self, gk: &GroupKey) -> usize {
        self.inner.get(&group_count_key(gk)).copied().unwrap_or(0)
    }
}

fn group_counts(groups: &[GroupKey]) -> GroupCounts {
    let mut inner: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for g in groups {
        if matches!(g, GroupKey::None) {
            continue;
        }
        *inner.entry(group_count_key(g)).or_insert(0) += 1;
    }
    GroupCounts { inner }
}

fn group_count_key(gk: &GroupKey) -> String {
    match gk {
        GroupKey::ListPriority(Some(c)) => format!("p:{c}"),
        GroupKey::ListPriority(None) => "p:_".to_string(),
        GroupKey::ListDue(b) => format!("d:{}", b.label()),
        // Not produced for List view; encode defensively.
        GroupKey::None => String::new(),
    }
}

fn group_header<'a>(theme: &Theme, gk: &GroupKey, count: usize) -> Line<'a> {
    let (label, color) = match gk {
        GroupKey::ListPriority(Some(c)) => (format!("PRIORITY {c}"), theme.priority_color(*c)),
        GroupKey::ListPriority(None) => ("NO PRIORITY".to_string(), theme.dim),
        GroupKey::ListDue(b) => (b.label().to_string(), due_bucket_color(theme, *b)),
        // Defensive fallthrough — not produced under List view.
        GroupKey::None => (String::new(), theme.fg),
    };

    let char_count = count.to_string().len() + label.len();
    let divider_length = 80 - char_count;

    Line::from(vec![
        Span::raw(" "),
        Span::styled(format!("({})", count), Style::default().fg(theme.dim)),
        Span::raw("  "),
        Span::styled(
            label,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(
            "─".repeat(divider_length),
            Style::default().fg(theme.border),
        ),
    ])
}

fn due_bucket_color(theme: &Theme, b: ListDueBucket) -> Color {
    match b {
        ListDueBucket::Overdue => theme.overdue,
        ListDueBucket::Today => theme.today,
        ListDueBucket::Tomorrow => theme.due,
        ListDueBucket::ThisWeek => theme.accent,
        ListDueBucket::NextWeek => theme.accent,
        ListDueBucket::Later => theme.accent,
        ListDueBucket::NoDue => theme.dim,
        ListDueBucket::Pending => theme.dim,
        ListDueBucket::Waiting => theme.dim,
        ListDueBucket::Done => theme.done,
    }
}

fn push_blanks(lines: &mut Vec<Line>, n: usize) {
    for _ in 0..n {
        lines.push(Line::raw(" "));
    }
}
