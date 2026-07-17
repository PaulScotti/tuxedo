use std::cell::Cell;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::theme::Theme;
use crate::ui::keep_cursor_visible;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayStatus {
    Planned,
    Active,
    Done,
    Blocked,
    Suggested,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayNode {
    pub id: String,
    pub title: String,
    pub start: Option<String>,
    pub end: Option<String>,
    pub milestone: bool,
    pub dependency_count: usize,
    pub status: DisplayStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDisplay {
    pub name: String,
    pub goal: String,
    pub suggested: bool,
    pub start: Option<String>,
    pub target: Option<String>,
    pub source_count: usize,
    pub revision: u64,
    pub nodes: Vec<DisplayNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectHit {
    Open,
    EditGoal,
    EditStart,
    EditTarget,
    AddNode,
    SelectNode(usize),
    EditNodeTitle(usize),
    EditNodeStart(usize),
    EditNodeEnd(usize),
    AcceptProject,
    DismissProject,
    AcceptNode,
    DismissNode,
}

pub fn render_compact(frame: &mut Frame, area: Rect, theme: &Theme, project: &ProjectDisplay) {
    super::fill_bg(frame, area, Style::default().bg(theme.panel));
    let width = usize::from(area.width.saturating_sub(2)).max(8);
    let mut lines = vec![Line::from(vec![
        Span::styled(
            " PROJECT ",
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "{}+{}",
                if project.suggested { "◇" } else { "" },
                project.name
            ),
            Style::default()
                .fg(theme.project)
                .add_modifier(Modifier::BOLD),
        ),
    ])];
    lines.push(Line::from(vec![
        Span::styled(" Big Picture ", Style::default().fg(theme.accent)),
        Span::styled("[open]", Style::default().fg(theme.dim)),
    ]));
    for line in wrap_text(&project.goal, width.saturating_sub(1))
        .into_iter()
        .take(5)
    {
        lines.push(Line::from(Span::styled(
            format!(" {line}"),
            Style::default().fg(theme.fg),
        )));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(" target  ", Style::default().fg(theme.dim)),
        Span::styled(
            project.target.as_deref().unwrap_or("open"),
            Style::default().fg(theme.due),
        ),
    ]));
    lines.push(Line::from(Span::styled(
        " TIMELINE",
        Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
    )));
    let rows = timeline_rows(project, None, width.saturating_sub(1), theme);
    for row in rows
        .into_iter()
        .take(area.height.saturating_sub(lines.len() as u16) as usize)
    {
        lines.push(row.line);
    }
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.panel).fg(theme.fg)),
        area,
    );
}

/// The compact card intentionally treats its whole surface as an open target.
/// The sidebar already owns project selection; a second click in the brief is
/// therefore unambiguous and works even on narrow terminals where `[open]`
/// may be clipped.
pub fn hit_compact(area: Rect, x: u16, y: u16) -> Option<ProjectHit> {
    super::contains(area, x, y).then_some(ProjectHit::Open)
}

pub fn render_dashboard(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    project: &ProjectDisplay,
    cursor: usize,
    scroll: &Cell<u16>,
) {
    super::fill_bg(frame, area, Style::default().bg(theme.bg));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border).bg(theme.panel))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                format!(
                    "{}+{}",
                    if project.suggested { "◇" } else { "" },
                    project.name
                ),
                Style::default()
                    .fg(theme.project)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if project.suggested {
                    " · AI suggestion "
                } else {
                    " · Project "
                },
                Style::default().fg(theme.dim),
            ),
        ]))
        .style(Style::default().bg(theme.panel));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let wide = inner.width >= 72;
    let [summary, timeline] = if wide {
        Layout::horizontal([Constraint::Percentage(36), Constraint::Percentage(64)]).areas(inner)
    } else {
        Layout::vertical([Constraint::Percentage(38), Constraint::Percentage(62)]).areas(inner)
    };
    render_summary(frame, summary, theme, project, wide);
    render_timeline(frame, timeline, theme, project, cursor, scroll);
}

pub fn hit_dashboard(
    area: Rect,
    project: &ProjectDisplay,
    cursor: usize,
    scroll: u16,
    x: u16,
    y: u16,
) -> Option<ProjectHit> {
    let block = Block::default().borders(Borders::ALL);
    let inner = block.inner(area);
    if !super::contains(inner, x, y) {
        return None;
    }
    let [summary, timeline] = if inner.width >= 72 {
        Layout::horizontal([Constraint::Percentage(36), Constraint::Percentage(64)]).areas(inner)
    } else {
        Layout::vertical([Constraint::Percentage(38), Constraint::Percentage(62)]).areas(inner)
    };

    if super::contains(summary, x, y) {
        let rel = y.saturating_sub(summary.y);
        return match rel {
            2..=6 => Some(ProjectHit::EditGoal),
            7 => Some(ProjectHit::EditStart),
            8 => Some(ProjectHit::EditTarget),
            9 if project.suggested => {
                let column = x.saturating_sub(summary.x);
                match column {
                    1..=8 => Some(ProjectHit::AcceptProject),
                    10..=18 => Some(ProjectHit::DismissProject),
                    _ => None,
                }
            }
            _ => None,
        };
    }
    if !super::contains(timeline, x, y) {
        return None;
    }
    let inner_timeline = Block::default().borders(Borders::ALL).inner(timeline);
    if !super::contains(inner_timeline, x, y) {
        return None;
    }
    let rel = usize::from(y.saturating_sub(inner_timeline.y));
    if rel == 0 {
        let column = x.saturating_sub(inner_timeline.x);
        let selected_suggestion = project
            .nodes
            .get(cursor)
            .is_some_and(|node| node.status == DisplayStatus::Suggested);
        return match column {
            0..=11 => Some(ProjectHit::AddNode),
            14..=21 if selected_suggestion => Some(ProjectHit::AcceptNode),
            23..=31 if selected_suggestion => Some(ProjectHit::DismissNode),
            _ => None,
        };
    }
    let content_line = rel.saturating_sub(2).saturating_add(usize::from(scroll));
    let node = timeline_row_map(project)
        .get(content_line)
        .copied()
        .flatten()?;
    let column = x.saturating_sub(inner_timeline.x);
    Some(match column {
        0..=6 => ProjectHit::EditNodeStart(node),
        7..=12 => ProjectHit::EditNodeEnd(node),
        13..=17 => ProjectHit::SelectNode(node),
        _ => ProjectHit::EditNodeTitle(node),
    })
}

pub fn render_editor(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    label: &str,
    text: &str,
    cursor: usize,
) {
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
    let mut spans = vec![Span::raw(" ")];
    spans.extend(crate::ui::dialog::draft_cursor_spans(
        text,
        cursor,
        theme.fg,
        theme.panel,
    ));
    let cursor_column = text
        .get(..cursor.min(text.len()))
        .map_or(0, |before| before.chars().count())
        .saturating_add(1);
    let visible_columns = usize::from(inner.width.saturating_sub(1)).max(1);
    let horizontal_scroll = cursor_column.saturating_sub(visible_columns);
    frame.render_widget(
        Paragraph::new(Line::from(spans))
            .style(Style::default().bg(theme.panel).fg(theme.fg))
            .scroll((0, u16::try_from(horizontal_scroll).unwrap_or(u16::MAX))),
        inner,
    );
}

fn render_summary(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    project: &ProjectDisplay,
    wide: bool,
) {
    let block = Block::default()
        .borders(if wide {
            Borders::RIGHT
        } else {
            Borders::BOTTOM
        })
        .border_style(Style::default().fg(theme.border).bg(theme.panel))
        .style(Style::default().bg(theme.panel));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let width = usize::from(inner.width.saturating_sub(2)).max(8);
    let mut lines = vec![
        Line::from(Span::styled(
            " BIG PICTURE",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )),
        Line::raw(""),
    ];
    for line in wrap_text(&project.goal, width.saturating_sub(1))
        .into_iter()
        .take(5)
    {
        lines.push(Line::from(Span::styled(
            format!(" {line}"),
            Style::default().fg(theme.fg),
        )));
    }
    while lines.len() < 7 {
        lines.push(Line::raw(""));
    }
    lines.push(Line::from(vec![
        Span::styled(" start   ", Style::default().fg(theme.dim)),
        Span::styled(
            project.start.as_deref().unwrap_or("—"),
            Style::default().fg(theme.fg),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled(" target  ", Style::default().fg(theme.dim)),
        Span::styled(
            project.target.as_deref().unwrap_or("open"),
            Style::default().fg(theme.due),
        ),
    ]));
    if project.suggested {
        lines.push(Line::from(vec![
            Span::raw(" "),
            Span::styled("[accept]", Style::default().fg(theme.done)),
            Span::raw(" "),
            Span::styled("[dismiss]", Style::default().fg(theme.overdue)),
        ]));
    } else {
        lines.push(Line::raw(""));
    }
    lines.push(Line::from(vec![
        Span::styled(" sources ", Style::default().fg(theme.dim)),
        Span::styled(
            project.source_count.to_string(),
            Style::default().fg(theme.accent),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled(" revision ", Style::default().fg(theme.dim)),
        Span::styled(project.revision.to_string(), Style::default().fg(theme.fg)),
    ]));
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        if project.suggested {
            " A/X also review project"
        } else {
            " click goal/dates to edit"
        },
        Style::default().fg(theme.dim),
    )));
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.panel).fg(theme.fg)),
        inner,
    );
}

fn render_timeline(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    project: &ProjectDisplay,
    cursor: usize,
    scroll: &Cell<u16>,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border).bg(theme.bg))
        .title(Span::styled(
            " TIMELINE ",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ))
        .style(Style::default().bg(theme.bg));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [toolbar, spacer, body] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .areas(inner);
    let mut toolbar_spans = vec![Span::styled(
        " [+ subtask]",
        Style::default().fg(theme.project),
    )];
    if project
        .nodes
        .get(cursor)
        .is_some_and(|node| node.status == DisplayStatus::Suggested)
    {
        toolbar_spans.extend([
            Span::raw("  "),
            Span::styled("[accept]", Style::default().fg(theme.done)),
            Span::raw(" "),
            Span::styled("[dismiss]", Style::default().fg(theme.overdue)),
        ]);
    } else {
        toolbar_spans.push(Span::styled(
            "  click dates/title · </> parallel/after",
            Style::default().fg(theme.dim),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(toolbar_spans)).style(Style::default().bg(theme.bg)),
        toolbar,
    );
    frame.render_widget(
        Paragraph::new("").style(Style::default().bg(theme.bg)),
        spacer,
    );

    let width = usize::from(body.width).max(8);
    let rows = timeline_rows(project, Some(cursor), width, theme);
    let cursor_line = rows.iter().position(|row| row.node == Some(cursor));
    let next = keep_cursor_visible(scroll.get(), cursor_line, body.height, rows.len());
    scroll.set(next);
    let lines = rows.into_iter().map(|row| row.line).collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(theme.bg).fg(theme.fg))
            .scroll((next, 0)),
        body,
    );
}

struct TimelineRow {
    line: Line<'static>,
    node: Option<usize>,
}

fn timeline_rows(
    project: &ProjectDisplay,
    selected: Option<usize>,
    width: usize,
    theme: &Theme,
) -> Vec<TimelineRow> {
    if project.nodes.is_empty() {
        return vec![TimelineRow {
            line: Line::from(Span::raw("  No timeline yet — add a subtask.")),
            node: None,
        }];
    }
    let mut rows = Vec::new();
    for (idx, node) in project.nodes.iter().enumerate() {
        if idx > 0 {
            rows.push(TimelineRow {
                line: Line::from(Span::raw("       ┊")),
                node: None,
            });
        }
        let branch = if idx > 0 && node.dependency_count == 0 {
            "├··"
        } else if node.dependency_count > 0 {
            "└··"
        } else {
            "┊  "
        };
        let date = compact_range(node.start.as_deref(), node.end.as_deref());
        let glyph = match (node.milestone, node.status) {
            (true, DisplayStatus::Done) => "◆",
            (true, DisplayStatus::Active) => "◈",
            (true, _) => "◇",
            (false, DisplayStatus::Done) => "●",
            (false, DisplayStatus::Active) => "◉",
            (false, DisplayStatus::Blocked) => "×",
            (false, DisplayStatus::Suggested) => "◇",
            (false, DisplayStatus::Skipped) => "·",
            (false, DisplayStatus::Planned) => "○",
        };
        let prefix = format!(" {date:>11} {branch}{glyph} ");
        let available = width.saturating_sub(prefix.chars().count());
        let title = truncate(&node.title, available);
        let style = if selected == Some(idx) {
            Style::default().bg(theme.cursor)
        } else {
            Style::default()
        };
        rows.push(TimelineRow {
            line: Line::from(format!("{prefix}{title}")).style(style),
            node: Some(idx),
        });
    }
    rows
}

fn timeline_row_map(project: &ProjectDisplay) -> Vec<Option<usize>> {
    if project.nodes.is_empty() {
        return vec![None];
    }
    let mut out = Vec::with_capacity(project.nodes.len().saturating_mul(2));
    for idx in 0..project.nodes.len() {
        if idx > 0 {
            out.push(None);
        }
        out.push(Some(idx));
    }
    out
}

fn compact_range(start: Option<&str>, end: Option<&str>) -> String {
    let start = start.and_then(|value| value.get(5..10)).unwrap_or("  —  ");
    let end = end.and_then(|value| value.get(5..10)).unwrap_or("  —  ");
    format!("{start}→{end}")
}

fn truncate(value: &str, width: usize) -> String {
    let count = value.chars().count();
    if count <= width {
        return value.to_string();
    }
    if width <= 1 {
        return "…".chars().take(width).collect();
    }
    let mut out = value.chars().take(width - 1).collect::<String>();
    out.push('…');
    out
}

fn wrap_text(value: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    let mut line = String::new();
    for word in value.split_whitespace() {
        let extra = usize::from(!line.is_empty());
        if line.chars().count() + extra + word.chars().count() > width && !line.is_empty() {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        out.push(line);
    }
    if out.is_empty() {
        out.push("No Big Picture yet.".to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> ProjectDisplay {
        ProjectDisplay {
            name: "Example".into(),
            goal: "Ship a grounded project experience across terminal and web.".into(),
            suggested: false,
            start: Some("2026-07-17".into()),
            target: Some("2026-08-15".into()),
            source_count: 3,
            revision: 1,
            nodes: vec![
                DisplayNode {
                    id: "one".into(),
                    title: "Build shared model".into(),
                    start: Some("2026-07-17".into()),
                    end: Some("2026-07-20".into()),
                    milestone: false,
                    dependency_count: 0,
                    status: DisplayStatus::Active,
                },
                DisplayNode {
                    id: "two".into(),
                    title: "Render both surfaces".into(),
                    start: Some("2026-07-21".into()),
                    end: Some("2026-07-30".into()),
                    milestone: false,
                    dependency_count: 1,
                    status: DisplayStatus::Planned,
                },
            ],
        }
    }

    #[test]
    fn dotted_timeline_maps_only_node_rows() {
        let p = project();
        assert_eq!(timeline_row_map(&p), vec![Some(0), None, Some(1)]);
        let text = timeline_rows(&p, None, 60, &crate::theme::MUTED)
            .into_iter()
            .map(|row| {
                row.line
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("┊"));
        assert!(text.contains("└··○"));
    }

    #[test]
    fn compact_card_is_one_large_mouse_target() {
        let area = Rect::new(10, 4, 34, 20);
        assert_eq!(hit_compact(area, 10, 4), Some(ProjectHit::Open));
        assert_eq!(hit_compact(area, 43, 23), Some(ProjectHit::Open));
        assert_eq!(hit_compact(area, 44, 23), None);
    }

    #[test]
    fn dashboard_mouse_targets_project_and_node_fields() {
        let p = project();
        let area = Rect::new(0, 0, 100, 32);
        // Wide layout: the summary occupies 36% of the bordered interior.
        assert_eq!(
            hit_dashboard(area, &p, 0, 0, 4, 3),
            Some(ProjectHit::EditGoal)
        );
        assert_eq!(
            hit_dashboard(area, &p, 0, 0, 4, 8),
            Some(ProjectHit::EditStart)
        );
        assert_eq!(
            hit_dashboard(area, &p, 0, 0, 4, 9),
            Some(ProjectHit::EditTarget)
        );

        // Timeline body begins after its border, toolbar, and spacer. Dates
        // and titles are separate edit targets; the connector selects only.
        assert_eq!(
            hit_dashboard(area, &p, 0, 0, 39, 4),
            Some(ProjectHit::EditNodeStart(0))
        );
        assert_eq!(
            hit_dashboard(area, &p, 0, 0, 46, 4),
            Some(ProjectHit::EditNodeEnd(0))
        );
        assert_eq!(
            hit_dashboard(area, &p, 0, 0, 53, 4),
            Some(ProjectHit::SelectNode(0))
        );
        assert_eq!(
            hit_dashboard(area, &p, 0, 0, 59, 4),
            Some(ProjectHit::EditNodeTitle(0))
        );
    }

    #[test]
    fn suggested_project_and_node_have_mouse_review_controls() {
        let mut p = project();
        p.suggested = true;
        p.nodes[0].status = DisplayStatus::Suggested;
        let area = Rect::new(0, 0, 100, 32);

        assert_eq!(
            hit_dashboard(area, &p, 0, 0, 2, 10),
            Some(ProjectHit::AcceptProject)
        );
        assert_eq!(
            hit_dashboard(area, &p, 0, 0, 11, 10),
            Some(ProjectHit::DismissProject)
        );
        assert_eq!(
            hit_dashboard(area, &p, 0, 0, 51, 2),
            Some(ProjectHit::AcceptNode)
        );
        assert_eq!(
            hit_dashboard(area, &p, 0, 0, 60, 2),
            Some(ProjectHit::DismissNode)
        );
    }
}
