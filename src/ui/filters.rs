use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::{App, ContextGroup, ordered_unique};
use crate::core::filter::context_group_matches;
use crate::search::task_match_ci;
use crate::theme::Theme;
use crate::todo;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterHit {
    Project(String),
    Context(String),
    ContextGroup(ContextGroup),
    Saved { name: String, query: String },
}

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    super::fill_bg(frame, area, Style::default().bg(theme.panel));

    let projects = app.project_filter_rows();
    let contexts = ordered_unique(app.tasks(), |t| &t.contexts);

    let mut lines: Vec<Line> = Vec::new();
    lines.push(line_pad(
        theme,
        vec![Span::styled(
            " FILTERS",
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        )],
    ));
    lines.push(line_pad(theme, vec![Span::raw(" ")]));
    lines.push(line_pad(
        theme,
        vec![Span::styled(
            " PROJECTS",
            Style::default()
                .fg(theme.project)
                .add_modifier(Modifier::BOLD),
        )],
    ));
    if projects.is_empty() {
        lines.push(hint_row(theme, "+project", theme.project));
    } else {
        for project in &projects {
            let active = app.filter.project.as_deref() == Some(project.name.as_str());
            let sigil = if project.suggested { "◇+" } else { "+" };
            lines.push(filter_row(
                theme,
                sigil,
                &project.name,
                project.count,
                active,
                theme.project,
            ));
        }
    }
    lines.push(line_pad(theme, vec![Span::raw(" ")]));
    lines.push(line_pad(
        theme,
        vec![Span::styled(
            " COMBOS",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )],
    ));
    for group in ContextGroup::all() {
        let active = app.filter.context_group == Some(*group);
        lines.push(filter_row(
            theme,
            "",
            group.label(),
            context_group_count(app, *group),
            active,
            theme.accent,
        ));
    }
    lines.push(line_pad(theme, vec![Span::raw(" ")]));
    lines.push(line_pad(
        theme,
        vec![Span::styled(
            " CONTEXTS",
            Style::default()
                .fg(theme.context)
                .add_modifier(Modifier::BOLD),
        )],
    ));
    if contexts.is_empty() {
        lines.push(hint_row(theme, "@context", theme.context));
    } else {
        for (name, count) in &contexts {
            let active = app.filter.context.as_deref() == Some(name.as_str());
            lines.push(filter_row(theme, "@", name, *count, active, theme.context));
        }
    }

    let saved = app.saved_filters();
    if !saved.is_empty() {
        lines.push(line_pad(theme, vec![Span::raw(" ")]));
        lines.push(line_pad(
            theme,
            vec![Span::styled(
                " SAVED",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            )],
        ));
        for f in saved {
            let active = app.filter().search == f.query;
            let count = app
                .tasks()
                .iter()
                .filter(|t| {
                    !t.done && task_match_ci(todo::body_after_priority(&t.raw), &f.query).is_some()
                })
                .count();
            lines.push(filter_row(theme, "", &f.name, count, active, theme.accent));
        }
    }

    let para = Paragraph::new(lines).style(Style::default().bg(theme.panel).fg(theme.fg));
    frame.render_widget(para, area);
}

pub fn hit_test(area: Rect, app: &App, x: u16, y: u16) -> Option<FilterHit> {
    if !super::contains(area, x, y) {
        return None;
    }
    let row = usize::from(y.saturating_sub(area.y));
    row_hits(app).get(row).cloned().flatten()
}

fn row_hits(app: &App) -> Vec<Option<FilterHit>> {
    let projects = app.project_filter_rows();
    let contexts = ordered_unique(app.tasks(), |t| &t.contexts);

    let mut hits: Vec<Option<FilterHit>> = Vec::new();
    hits.push(None); // FILTERS
    hits.push(None); // blank
    hits.push(None); // PROJECTS
    if projects.is_empty() {
        hits.push(None);
    } else {
        for project in projects {
            hits.push(Some(FilterHit::Project(project.name)));
        }
    }
    hits.push(None); // blank
    hits.push(None); // COMBOS
    for group in ContextGroup::all() {
        hits.push(Some(FilterHit::ContextGroup(*group)));
    }
    hits.push(None); // blank
    hits.push(None); // CONTEXTS
    if contexts.is_empty() {
        hits.push(None);
    } else {
        for (name, _) in contexts {
            hits.push(Some(FilterHit::Context(name)));
        }
    }

    let saved = app.saved_filters();
    if !saved.is_empty() {
        hits.push(None); // blank
        hits.push(None); // SAVED
        for f in saved {
            hits.push(Some(FilterHit::Saved {
                name: f.name.clone(),
                query: f.query.clone(),
            }));
        }
    }
    hits
}

fn context_group_count(app: &App, group: ContextGroup) -> usize {
    app.tasks()
        .iter()
        .filter(|t| !t.done && context_group_matches(t, group))
        .count()
}

fn filter_row<'a>(
    theme: &Theme,
    sigil: &str,
    name: &'a str,
    count: usize,
    active: bool,
    sigil_color: ratatui::style::Color,
) -> Line<'a> {
    let bg = if active { theme.selected } else { theme.panel };
    let prefix = if active { "▸ " } else { "  " };
    let mut padded = format!("{}{}", sigil, name);
    if padded.chars().count() < 16 {
        let pad = 16 - padded.chars().count();
        padded.push_str(&" ".repeat(pad));
    }
    Line::from(vec![
        Span::raw(" "),
        Span::styled(prefix.to_string(), Style::default().fg(theme.accent)),
        Span::styled(padded, Style::default().fg(sigil_color)),
        Span::styled(format!("{:>3}", count), Style::default().fg(theme.dim)),
    ])
    .style(Style::default().bg(bg))
}

fn hint_row<'a>(theme: &Theme, token: &'a str, token_color: ratatui::style::Color) -> Line<'a> {
    Line::from(vec![
        Span::raw("   "),
        Span::styled("tag with ", Style::default().fg(theme.dim)),
        Span::styled(token, Style::default().fg(token_color)),
    ])
    .style(Style::default().bg(theme.panel))
}

fn line_pad<'a>(theme: &Theme, spans: Vec<Span<'a>>) -> Line<'a> {
    Line::from(spans).style(Style::default().bg(theme.panel))
}
