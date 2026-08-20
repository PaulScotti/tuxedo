use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::{App, Mode};
use crate::ui::dialog::draft_cursor_spans;

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let mut mode_label: std::borrow::Cow<'static, str> = match app.mode {
        Mode::Normal => "NORMAL".into(),
        Mode::Insert if app.selection.editing().is_some() => "EDIT".into(),
        Mode::Insert if app.draft_parent().is_some() => "NEW SUB-TASK".into(),
        Mode::Insert => "NEW TASK".into(),
        Mode::Search => "SEARCH".into(),
        Mode::Visual => "SELECT".into(),
        Mode::Help => "HELP".into(),
        Mode::Settings => "SETTINGS".into(),
        Mode::PromptContext => "CONTEXT".into(),
        Mode::PickContext => "PICK @CONTEXT".into(),
        Mode::PickSavedFilter => "PICK FILTER".into(),
        Mode::PromptSaveFilter => "SAVE FILTER".into(),
        Mode::CommandPalette => "COMMAND".into(),
        Mode::Share => "SHARE".into(),
        Mode::PickTheme => "PICK THEME".into(),
        Mode::Welcome => "WELCOME".into(),
    };
    if app.pending_nest_source().is_some() {
        mode_label = "MOVE".into();
    }
    if let Some(f) = app.flash_active() {
        mode_label = format!("{mode_label} · {f}").into();
    }

    let hint = if app.pending_nest_source().is_some() {
        "click parent · ↑↓ choose · Enter confirm · Esc cancel"
    } else {
        match app.mode {
            Mode::Insert if app.selection.editing().is_some() => {
                "Tab task/notes · click/arrows caret · Enter save · Esc cancel"
            }
            Mode::Insert => {
                "Tab task/notes/done · click or arrows caret · Enter save/toggle · Esc cancel"
            }
            Mode::Visual => "click/Space select · x complete · dd delete · Esc cancel",
            Mode::Help => "? close help",
            Mode::Settings => "Esc back",
            Mode::PromptContext => "type @context name · Enter toggle · Esc cancel",
            Mode::PickContext => "j/k or ↑↓ cycle contexts · Enter keep · Esc clear",
            Mode::PickSavedFilter => "j/k or ↑↓ cycle filters · Enter keep · Esc revert",
            Mode::PromptSaveFilter => "type a filter name · Enter save · Esc cancel",
            Mode::CommandPalette => "type to filter · Enter run · Esc cancel",
            Mode::Share => "scan the QR · any key dismisses",
            Mode::Welcome => "c create ./todo.txt · s open sample · q quit",
            _ => {
                "↑↓ select · Enter edit · c copy · n new · N child · Tab move · x done · dd delete · / search"
            }
        }
    };

    let mut right_parts = Vec::new();
    right_parts.push(format!("{} open", app.visible_indices().len()));
    if !app.selection.is_empty() {
        right_parts.push(format!("{} selected", app.selection.len()));
    }
    right_parts.push(app.today().to_string());
    right_parts.push(concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION")).to_string());
    // Track where the update suffix would slot in so we can paint it in the
    // accent color (the rest of the right text is dim).
    let update_suffix = app
        .update_available()
        .map(|tag| format!(" · ↑ {tag} (tuxedo update)"));
    let gcal_suffix = app
        .gcal_sync_running()
        .then(|| " · gcal syncing".to_string());
    let site_suffix = app
        .site_sync_running()
        .then(|| " · tasks site syncing".to_string());
    let right_text = right_parts.join(" · ");

    // Append a chord indicator (e.g. " d…") so two-key sequences give
    // give visible feedback on the first press. Only shown while armed.
    let chord_suffix = app
        .chord
        .active()
        .map(|c| format!(" {c}…"))
        .unwrap_or_default();
    // Layout: mode chip on left, hint in middle, right text right-aligned.
    let chip_text = format!(" {mode_label}{chord_suffix} ");
    let chip_w = chip_text.chars().count() as u16;
    let update_w = update_suffix
        .as_deref()
        .map(|s| s.chars().count() as u16)
        .unwrap_or(0);
    let gcal_w = gcal_suffix
        .as_deref()
        .map(|s| s.chars().count() as u16)
        .unwrap_or(0);
    let site_w = site_suffix
        .as_deref()
        .map(|s| s.chars().count() as u16)
        .unwrap_or(0);
    let right_w = right_text.chars().count() as u16 + update_w + gcal_w + site_w + 1;
    let middle_w = area.width.saturating_sub(chip_w).saturating_sub(right_w);

    let [chip_area, mid_area, right_area] = Layout::horizontal([
        Constraint::Length(chip_w),
        Constraint::Length(middle_w),
        Constraint::Length(right_w),
    ])
    .areas(area);

    let chip = Paragraph::new(Span::styled(
        chip_text,
        Style::default()
            .bg(theme.mode_bg)
            .fg(theme.mode_fg)
            .add_modifier(Modifier::BOLD),
    ))
    .style(Style::default().bg(theme.statusbar));
    frame.render_widget(chip, chip_area);

    let mid_line = Line::from(vec![
        Span::raw("  "),
        Span::styled(hint, Style::default().fg(theme.status_fg)),
    ])
    .style(Style::default().bg(theme.statusbar));
    frame.render_widget(
        Paragraph::new(mid_line).style(Style::default().bg(theme.statusbar)),
        mid_area,
    );

    let mut right_spans = vec![Span::styled(right_text, Style::default().fg(theme.dim))];
    if let Some(suffix) = update_suffix {
        right_spans.push(Span::styled(
            suffix,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(suffix) = gcal_suffix {
        right_spans.push(Span::styled(
            suffix,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(suffix) = site_suffix {
        right_spans.push(Span::styled(
            suffix,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
    }
    right_spans.push(Span::styled(" ", Style::default().fg(theme.dim)));
    let right_line = Line::from(right_spans).style(Style::default().bg(theme.statusbar));
    frame.render_widget(
        Paragraph::new(right_line)
            .style(Style::default().bg(theme.statusbar))
            .right_aligned(),
        right_area,
    );
}

pub fn render_command_line(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let visible_count = app.visible_indices().len();
    let suggestion = format!("  {visible_count} matches · Enter accept · Esc cancel");
    let mut spans = vec![
        Span::raw(" "),
        Span::styled(
            "/",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
    ];
    spans.extend(draft_cursor_spans(
        app.draft.text(),
        app.draft.cursor(),
        theme.fg,
        theme.bg,
    ));
    spans.push(Span::styled(suggestion, Style::default().fg(theme.dim)));
    let line = Line::from(spans).style(Style::default().bg(theme.bg));
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(theme.bg)),
        area,
    );
}
