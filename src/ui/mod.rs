use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, Clear};

use crate::app::{App, Mode};
use crate::todo::Task;

pub mod command_palette;
pub mod detail;
pub mod dialog;
pub mod empty;
pub mod filters;
pub mod header;
pub mod help;
pub mod hyperlinks;
pub mod list;
pub mod logo;
pub mod settings;
pub mod share;
pub mod status;
pub mod task_row;
pub mod theme_picker;
pub mod title;
pub mod welcome;

pub(crate) fn task_length_label(task: &Task) -> Option<String> {
    task.length
        .as_deref()
        .map(|_| duration_label(task.length_minutes()))
}

pub(crate) fn duration_label(minutes: u32) -> String {
    let hours = minutes / 60;
    let mins = minutes % 60;
    match (hours, mins) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h{m}m"),
    }
}

// Pane and overlay sizing. Promoted out of inline literals so the three
// `MIN_BODY_W` references below stay in sync, and so tweaking a sidebar
// width is a one-line change.
pub const LEFT_PANE_W: u16 = 26;
pub const RIGHT_PANE_W: u16 = 34;
pub const MIN_BODY_W: u16 = 40;

const DIALOG_H: u16 = 8;
const DIALOG_MIN_W: u16 = 40;
const DIALOG_MAX_W: u16 = 100;

const HELP_MAX_H: u16 = 29;
const HELP_MIN_W: u16 = 76;
const HELP_MAX_W: u16 = 120;

const PROMPT_H: u16 = 5;
const PROMPT_MAX_W: u16 = 50;

const PALETTE_MAX_H: u16 = 20;
const PALETTE_MIN_W: u16 = 50;
const PALETTE_MAX_W: u16 = 80;

#[derive(Debug, Clone, Copy)]
pub struct FrameAreas {
    pub body: Rect,
    pub bottom: Rect,
    pub left: Option<Rect>,
    pub center: Rect,
    pub right: Option<Rect>,
}

pub fn draw(frame: &mut Frame, app: &App) {
    let theme = app.theme();
    let area = frame.area();

    // Paint full background.
    frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);

    let areas = frame_areas(area, app);
    let body_area = areas.body;
    let bottom_area = areas.bottom;
    let left_area = areas.left;
    let center_area = areas.center;
    let right_area = areas.right;

    if let Some(la) = left_area {
        filters::render(frame, la, app);
    }
    list::render(frame, center_area, app);
    if let Some(ra) = right_area {
        detail::render(frame, ra, app);
    }

    if app.prefs.layout.status_bar {
        if app.mode == Mode::Search {
            status::render_command_line(frame, bottom_area, app);
        } else {
            status::render(frame, bottom_area, app);
        }
    }

    // Overlays
    match app.mode {
        Mode::Insert => {
            let dlg = insert_dialog_rect(area, center_area, app);
            frame.render_widget(Clear, dlg);
            dialog::render(frame, dlg, app);
            // At most one overlay shows at a time. The autocomplete popup is
            // suppressed while a metadata picker is open so we don't stack
            // two floating panels in the same spot.
            if !dialog::render_overlay(frame, dlg, area, app) {
                dialog::render_autocomplete(frame, dlg, area, app);
            }
        }
        Mode::Help => {
            let r = help_rect(area);
            frame.render_widget(Clear, r);
            help::render(frame, r, app);
        }
        Mode::Settings => {
            frame.render_widget(Clear, body_area);
            settings::render(frame, body_area, app);
        }
        Mode::PromptContext | Mode::PromptSaveFilter => {
            let r = prompt_rect(area);
            frame.render_widget(Clear, r);
            dialog::render_prompt(frame, r, app);
            if app.mode == Mode::PromptContext {
                dialog::render_autocomplete(frame, r, area, app);
            }
        }
        Mode::CommandPalette => {
            let r = palette_rect(area);
            frame.render_widget(Clear, r);
            command_palette::render(frame, r, app);
        }
        Mode::Share => {
            let r = share_rect(area, app);
            frame.render_widget(Clear, r);
            share::render(frame, r, app);
        }
        Mode::PickTheme => {
            let r = palette_rect(area);
            frame.render_widget(Clear, r);
            theme_picker::render(frame, r, app);
        }
        Mode::Welcome => {
            let r = welcome_rect(area);
            frame.render_widget(Clear, r);
            welcome::render(frame, r, app);
        }
        _ => {}
    }
    // OSC 8 hyperlinks are applied post-draw by the caller (see
    // `hyperlinks::collect` + `emit_overlay`). Doing it inside the buffer
    // breaks ratatui's diff width calculation — keep cell symbols pristine.
}

pub fn frame_areas(area: Rect, app: &App) -> FrameAreas {
    let bottom = if app.prefs.layout.status_bar { 1 } else { 0 };
    let [body_area, bottom_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(bottom)]).areas(area);

    // Determine pane widths. Sidebars apply to every view; navigation +
    // detail pane track the cursor regardless of which view is active.
    let show_left = app.prefs.layout.left;
    let show_right = app.prefs.layout.right;
    let left_w = if show_left { LEFT_PANE_W } else { 0 };
    let right_w = if show_right { RIGHT_PANE_W } else { 0 };
    // When both panes are explicitly open on a narrower terminal, preserve
    // their readable fixed widths and let the task list absorb the squeeze.
    // A fixed 40-column center would otherwise make ratatui truncate the
    // right pane first, hiding the detail values the user just requested.
    let center_min = body_area
        .width
        .saturating_sub(left_w.saturating_add(right_w))
        .clamp(1, MIN_BODY_W);

    let constraints = match (show_left, show_right) {
        (true, true) => vec![
            Constraint::Length(left_w),
            Constraint::Min(center_min),
            Constraint::Length(right_w),
        ],
        (true, false) => vec![Constraint::Length(left_w), Constraint::Min(center_min)],
        (false, true) => vec![Constraint::Min(center_min), Constraint::Length(right_w)],
        (false, false) => vec![Constraint::Min(1)],
    };
    let chunks = Layout::horizontal(constraints).split(body_area);

    let (left_area, center_area, right_area) = match (show_left, show_right) {
        (true, true) => (Some(chunks[0]), chunks[1], Some(chunks[2])),
        (true, false) => (Some(chunks[0]), chunks[1], None),
        (false, true) => (None, chunks[0], Some(chunks[1])),
        (false, false) => (None, chunks[0], None),
    };

    FrameAreas {
        body: body_area,
        bottom: bottom_area,
        left: left_area,
        center: center_area,
        right: right_area,
    }
}

pub fn insert_dialog_rect(area: Rect, center_area: Rect, app: &App) -> Rect {
    let dlg_w: u16 = (u32::from(center_area.width) * 4 / 5)
        .clamp(u32::from(DIALOG_MIN_W), u32::from(DIALOG_MAX_W)) as u16;
    let actual_w = dlg_w.min(area.width);
    let content_w = actual_w
        .saturating_sub(2)
        .saturating_sub(dialog::INPUT_PREFIX_W);
    let desired_h = dialog::edit_dialog_height(app, content_w);
    // Leave a small glimpse of the underlying task list on ordinary screens;
    // extremely small terminals still get the full available height.
    let max_h = area.height.saturating_sub(2).max(DIALOG_H.min(area.height));
    centered_in(area, dlg_w, desired_h.min(max_h))
}

pub fn help_rect(area: Rect) -> Rect {
    let h: u16 = area.height.saturating_sub(3).min(HELP_MAX_H);
    let w: u16 =
        (u32::from(area.width) * 9 / 10).clamp(u32::from(HELP_MIN_W), u32::from(HELP_MAX_W)) as u16;
    centered_in(area, w, h)
}

pub fn prompt_rect(area: Rect) -> Rect {
    let w: u16 = PROMPT_MAX_W.min(area.width.saturating_sub(4));
    centered_in(area, w, PROMPT_H)
}

pub fn palette_rect(area: Rect) -> Rect {
    let h: u16 = area.height.saturating_sub(4).min(PALETTE_MAX_H);
    let w: u16 = (u32::from(area.width) * 3 / 5)
        .clamp(u32::from(PALETTE_MIN_W), u32::from(PALETTE_MAX_W)) as u16;
    centered_in(area, w, h)
}

pub fn welcome_rect(area: Rect) -> Rect {
    centered_in(area, welcome::WIDTH, welcome::HEIGHT)
}

pub fn share_rect(area: Rect, app: &App) -> Rect {
    let (w, h) = share::size_for(app);
    centered_in(area, w, h)
}

pub fn contains(area: Rect, x: u16, y: u16) -> bool {
    x >= area.x
        && x < area.x.saturating_add(area.width)
        && y >= area.y
        && y < area.y.saturating_add(area.height)
}

pub(crate) fn centered_in(parent: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(parent.width);
    let h = h.min(parent.height);
    let x = parent.x + (parent.width - w) / 2;
    let y = parent.y + (parent.height - h) / 2;
    Rect {
        x,
        y,
        width: w,
        height: h,
    }
}

pub(crate) fn fill_bg(frame: &mut Frame, area: Rect, style: Style) {
    frame.render_widget(Block::default().style(style), area);
}

pub(crate) fn density_blank_lines(d: crate::app::Density) -> usize {
    match d {
        crate::app::Density::Compact => 0,
        crate::app::Density::Comfortable => 1,
        crate::app::Density::Cozy => 2,
    }
}

/// Compute the new vertical scroll offset for a paragraph-backed list so the
/// cursor row stays inside the viewport. `prev` is the previous frame's offset,
/// `cursor_line` is the line index of the cursor (or `None` if there's no
/// cursor row in the current build, e.g. when the list is empty). `height` is
/// the viewport height in rows; `total` is the total line count.
pub(crate) fn keep_cursor_visible(
    prev: u16,
    cursor_line: Option<usize>,
    height: u16,
    total: usize,
) -> u16 {
    let h = usize::from(height);
    if h == 0 || total == 0 {
        return 0;
    }
    let max_offset = total.saturating_sub(h);
    let prev = usize::from(prev).min(max_offset);
    let new = match cursor_line {
        Some(cl) if cl < prev => cl,
        Some(cl) if cl >= prev + h => cl + 1 - h,
        _ => prev,
    };
    new.min(max_offset).min(usize::from(u16::MAX)) as u16
}

#[cfg(test)]
mod tests {
    use super::{frame_areas, keep_cursor_visible};
    use crate::app::test_support::build_app;
    use ratatui::layout::Rect;

    #[test]
    fn narrow_layout_keeps_explicit_detail_pane_readable() {
        let mut app = build_app("Task\n");
        app.prefs.layout.left = true;
        app.prefs.layout.right = true;
        let areas = frame_areas(Rect::new(0, 0, 80, 24), &app);

        assert_eq!(areas.left.expect("left pane should be open").width, 26);
        assert_eq!(areas.center.width, 20);
        assert_eq!(areas.right.expect("right pane should be open").width, 34);
    }

    #[test]
    fn no_scroll_when_content_fits() {
        assert_eq!(keep_cursor_visible(0, Some(5), 10, 8), 0);
        assert_eq!(keep_cursor_visible(0, Some(7), 10, 8), 0);
    }

    #[test]
    fn scrolls_down_when_cursor_below_viewport() {
        // viewport rows 0..5, cursor at line 7 -> offset = 7 - 5 + 1 = 3
        assert_eq!(keep_cursor_visible(0, Some(7), 5, 20), 3);
    }

    #[test]
    fn scrolls_up_when_cursor_above_viewport() {
        // prev offset 10, cursor at line 3 -> offset = 3
        assert_eq!(keep_cursor_visible(10, Some(3), 5, 20), 3);
    }

    #[test]
    fn keeps_previous_offset_when_cursor_in_viewport() {
        // prev 5, cursor at line 7, height 5 -> 7 in [5, 10), stays 5
        assert_eq!(keep_cursor_visible(5, Some(7), 5, 20), 5);
    }

    #[test]
    fn clamps_to_max_offset_when_previous_exceeds_it() {
        // total shrank since last frame; previous offset 50 is now too large.
        assert_eq!(keep_cursor_visible(50, None, 5, 8), 3);
    }

    #[test]
    fn handles_degenerate_inputs() {
        assert_eq!(keep_cursor_visible(0, None, 0, 100), 0);
        assert_eq!(keep_cursor_visible(0, Some(0), 5, 0), 0);
    }
}
