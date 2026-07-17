//! Every discrete behavior the user can trigger, decoupled from the keystroke
//! that fires it. Lives at the crate root (not under `app`) so both the binary
//! (which dispatches actions in `apply_action`) and the command palette
//! (which lists them) can name them without a cyclic dependency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
    CursorDown,
    CursorUp,
    CursorTop,
    CursorBottom,
    HalfPageDown,
    HalfPageUp,
    BeginAdd,
    /// Edit the current task starting in Normal (vim) mode (`e`).
    BeginEdit,
    /// Edit the current task starting in Insert mode (`i`).
    BeginEditInsert,
    ToggleComplete,
    Delete,
    Reschedule,
    CyclePriority,
    BeginSearch,
    OpenHelp,
    OpenSettings,
    OpenCommandPalette,
    Undo,
    ToggleVisual,
    ToggleSelected,
    GoList,
    ToggleArchiveView,
    ArchiveCompleted,
    ArmF,
    PickProject,
    PickContext,
    /// `ff` — open the saved-search cycle picker.
    PickSavedFilter,
    /// `fs` — name the active `/`-search and persist it.
    SaveCurrentFilter,
    CycleSort,
    BeginPromptProject,
    BeginPromptContext,
    ToggleLeftPane,
    ToggleRightPane,
    CycleTheme,
    CycleDensity,
    ToggleLineNum,
    ToggleShowDone,
    ToggleShowFuture,
    CopyLine,
    CopyBody,
    /// Open the current task's existing `note:` attachment.
    OpenNote,
    /// Create a safe note attachment when missing, then open it.
    CreateOrOpenNote,
    EscapeStack,
    /// Open the phone-capture overlay (QR + URL). First invocation lazily
    /// binds the HTTP server; subsequent invocations just re-show the
    /// overlay.
    OpenShare,
    /// Open the theme picker dialog (j/k to preview, Enter to accept).
    OpenThemePicker,
    /// Run an explicit Google Calendar sync for eligible tasks.
    SyncCalendar,
    /// Regenerate and publish the static tasks website.
    SyncTasksSite,
    /// Toggle terminal mouse capture. When off, native drag-to-select works.
    ToggleMouseCapture,
    /// Cycle Sunday/Monday as the calendar and due-bucket week start.
    CycleWeekStart,
    /// Ask AI to coherently organize every live projectless task.
    AiOrganizeProjects,
    /// Ask Terra to review the whole private portfolio and stage missing
    /// project briefs or timeline nodes for explicit approval.
    AiRefreshPortfolio,
    /// Open the editable Big Picture + timeline dashboard for the active
    /// project filter.
    OpenProjectDashboard,
}

impl Action {
    pub fn from_keybind_name(s: &str) -> Option<Self> {
        let normalized = s.trim().replace('-', "_").to_ascii_lowercase();
        match normalized.as_str() {
            "quit" => Some(Self::Quit),
            "cursor_down" => Some(Self::CursorDown),
            "cursor_up" => Some(Self::CursorUp),
            "cursor_top" => Some(Self::CursorTop),
            "cursor_bottom" => Some(Self::CursorBottom),
            "half_page_down" => Some(Self::HalfPageDown),
            "half_page_up" => Some(Self::HalfPageUp),
            "begin_add" | "add" => Some(Self::BeginAdd),
            "begin_edit" | "edit" => Some(Self::BeginEdit),
            "begin_edit_insert" | "edit_insert" => Some(Self::BeginEditInsert),
            "toggle_complete" => Some(Self::ToggleComplete),
            "delete" => Some(Self::Delete),
            "reschedule" => Some(Self::Reschedule),
            "cycle_priority" => Some(Self::CyclePriority),
            "begin_search" | "search" => Some(Self::BeginSearch),
            "open_help" | "help" => Some(Self::OpenHelp),
            "open_settings" | "settings" => Some(Self::OpenSettings),
            "open_command_palette" | "command_palette" => Some(Self::OpenCommandPalette),
            "undo" => Some(Self::Undo),
            "toggle_visual" => Some(Self::ToggleVisual),
            "toggle_selected" => Some(Self::ToggleSelected),
            "go_list" | "list" => Some(Self::GoList),
            "toggle_archive_view" | "archive_view" => Some(Self::ToggleArchiveView),
            "archive_completed" => Some(Self::ArchiveCompleted),
            "arm_f" => Some(Self::ArmF),
            "pick_project" => Some(Self::PickProject),
            "pick_context" => Some(Self::PickContext),
            "pick_saved_filter" => Some(Self::PickSavedFilter),
            "save_current_filter" => Some(Self::SaveCurrentFilter),
            "cycle_sort" => Some(Self::CycleSort),
            "begin_prompt_project" | "prompt_project" => Some(Self::BeginPromptProject),
            "begin_prompt_context" | "prompt_context" => Some(Self::BeginPromptContext),
            "toggle_left_pane" => Some(Self::ToggleLeftPane),
            "toggle_right_pane" => Some(Self::ToggleRightPane),
            "cycle_theme" => Some(Self::CycleTheme),
            "cycle_density" => Some(Self::CycleDensity),
            "toggle_line_num" | "toggle_line_numbers" => Some(Self::ToggleLineNum),
            "toggle_show_done" => Some(Self::ToggleShowDone),
            "toggle_show_future" => Some(Self::ToggleShowFuture),
            "copy_line" => Some(Self::CopyLine),
            "copy_body" => Some(Self::CopyBody),
            "open_note" | "note" => Some(Self::OpenNote),
            "create_or_open_note" | "create_note" => Some(Self::CreateOrOpenNote),
            "escape_stack" | "escape" => Some(Self::EscapeStack),
            "open_share" | "share" => Some(Self::OpenShare),
            "open_theme_picker" | "theme_picker" => Some(Self::OpenThemePicker),
            "sync_calendar" | "calendar_sync" | "gcal_sync" => Some(Self::SyncCalendar),
            "sync_tasks_site" | "tasks_site_sync" | "site_sync" => Some(Self::SyncTasksSite),
            "toggle_mouse_capture" | "mouse_capture" => Some(Self::ToggleMouseCapture),
            "cycle_week_start" | "week_start" => Some(Self::CycleWeekStart),
            "ai_organize_projects" | "organize_projects" => Some(Self::AiOrganizeProjects),
            "ai_refresh_portfolio" | "refresh_portfolio" => Some(Self::AiRefreshPortfolio),
            "open_project_dashboard" | "project_dashboard" => Some(Self::OpenProjectDashboard),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reschedule_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("reschedule"),
            Some(Action::Reschedule)
        );
    }

    #[test]
    fn open_theme_picker_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("open_theme_picker"),
            Some(Action::OpenThemePicker)
        );
        assert_eq!(
            Action::from_keybind_name("theme_picker"),
            Some(Action::OpenThemePicker)
        );
    }

    #[test]
    fn sync_calendar_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("sync_calendar"),
            Some(Action::SyncCalendar)
        );
        assert_eq!(
            Action::from_keybind_name("gcal_sync"),
            Some(Action::SyncCalendar)
        );
    }

    #[test]
    fn toggle_mouse_capture_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("toggle_mouse_capture"),
            Some(Action::ToggleMouseCapture)
        );
        assert_eq!(
            Action::from_keybind_name("mouse_capture"),
            Some(Action::ToggleMouseCapture)
        );
    }

    #[test]
    fn note_actions_are_rebindable() {
        assert_eq!(Action::from_keybind_name("note"), Some(Action::OpenNote));
        assert_eq!(
            Action::from_keybind_name("create_note"),
            Some(Action::CreateOrOpenNote)
        );
    }

    #[test]
    fn sync_tasks_site_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("sync_tasks_site"),
            Some(Action::SyncTasksSite)
        );
        assert_eq!(
            Action::from_keybind_name("site_sync"),
            Some(Action::SyncTasksSite)
        );
    }

    #[test]
    fn cycle_week_start_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("cycle_week_start"),
            Some(Action::CycleWeekStart)
        );
    }

    #[test]
    fn ai_organize_projects_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("ai_organize_projects"),
            Some(Action::AiOrganizeProjects)
        );
    }

    #[test]
    fn ai_refresh_portfolio_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("ai_refresh_portfolio"),
            Some(Action::AiRefreshPortfolio)
        );
        assert_eq!(
            Action::from_keybind_name("refresh_portfolio"),
            Some(Action::AiRefreshPortfolio)
        );
    }

    #[test]
    fn project_dashboard_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("project_dashboard"),
            Some(Action::OpenProjectDashboard)
        );
    }
}
