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
    /// Add a child below the current task's descendant block.
    BeginSubtask,
    /// Edit the current task with direct text input.
    BeginEdit,
    /// Choose a parent for the current task and its descendants.
    IndentTask,
    /// Move the current task and its descendants one level shallower.
    OutdentTask,
    ToggleComplete,
    Delete,
    Reschedule,
    CyclePriority,
    /// Toggle the current task's dedicated Pending `(P)` status.
    TogglePending,
    /// Toggle the current task's dedicated Waiting `(W)` status.
    ToggleWaiting,
    BeginSearch,
    OpenHelp,
    OpenSettings,
    OpenCommandPalette,
    Undo,
    ToggleVisual,
    ToggleSelected,
    PickContext,
    /// Open the saved-search cycle picker.
    PickSavedFilter,
    /// Name the active `/`-search and persist it.
    SaveCurrentFilter,
    CycleSort,
    BeginPromptContext,
    ToggleLeftPane,
    ToggleRightPane,
    CycleTheme,
    CycleDensity,
    ToggleLineNum,
    ToggleShowDone,
    ToggleShowFuture,
    CopyLine,
    /// Copy only the human-readable description of the current task.
    CopyBody,
    EscapeStack,
    /// Open the browser-workspace overlay (QR + URL). First invocation lazily
    /// binds the HTTP server; subsequent invocations just re-show the
    /// overlay.
    OpenShare,
    /// Open the theme picker dialog (j/k to preview, Enter to accept).
    OpenThemePicker,
    /// Run an explicit Google Calendar sync for eligible tasks.
    SyncCalendar,
    /// Regenerate and publish the static tasks website.
    SyncTasksSite,
    /// Cycle Sunday/Monday as the calendar and due-bucket week start.
    CycleWeekStart,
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
            "begin_subtask" | "add_subtask" | "subtask" => Some(Self::BeginSubtask),
            "begin_edit" | "edit" => Some(Self::BeginEdit),
            "indent_task" | "indent" => Some(Self::IndentTask),
            "outdent_task" | "outdent" => Some(Self::OutdentTask),
            "toggle_complete" => Some(Self::ToggleComplete),
            "delete" => Some(Self::Delete),
            "reschedule" => Some(Self::Reschedule),
            "cycle_priority" => Some(Self::CyclePriority),
            "toggle_pending" | "pending" => Some(Self::TogglePending),
            "toggle_waiting" | "waiting" => Some(Self::ToggleWaiting),
            "begin_search" | "search" => Some(Self::BeginSearch),
            "open_help" | "help" => Some(Self::OpenHelp),
            "open_settings" | "settings" => Some(Self::OpenSettings),
            "open_command_palette" | "command_palette" => Some(Self::OpenCommandPalette),
            "undo" => Some(Self::Undo),
            "toggle_visual" => Some(Self::ToggleVisual),
            "toggle_selected" => Some(Self::ToggleSelected),
            "pick_context" => Some(Self::PickContext),
            "pick_saved_filter" => Some(Self::PickSavedFilter),
            "save_current_filter" => Some(Self::SaveCurrentFilter),
            "cycle_sort" => Some(Self::CycleSort),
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
            "escape_stack" | "escape" => Some(Self::EscapeStack),
            "open_share" | "share" => Some(Self::OpenShare),
            "open_theme_picker" | "theme_picker" => Some(Self::OpenThemePicker),
            "sync_calendar" | "calendar_sync" | "gcal_sync" => Some(Self::SyncCalendar),
            "sync_tasks_site" | "tasks_site_sync" | "site_sync" => Some(Self::SyncTasksSite),
            "cycle_week_start" | "week_start" => Some(Self::CycleWeekStart),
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
    fn hierarchy_actions_are_rebindable() {
        assert_eq!(
            Action::from_keybind_name("subtask"),
            Some(Action::BeginSubtask)
        );
        assert_eq!(
            Action::from_keybind_name("indent"),
            Some(Action::IndentTask)
        );
        assert_eq!(
            Action::from_keybind_name("outdent"),
            Some(Action::OutdentTask)
        );
    }

    #[test]
    fn pending_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("toggle_pending"),
            Some(Action::TogglePending)
        );
        assert_eq!(
            Action::from_keybind_name("pending"),
            Some(Action::TogglePending)
        );
    }

    #[test]
    fn waiting_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("toggle_waiting"),
            Some(Action::ToggleWaiting)
        );
        assert_eq!(
            Action::from_keybind_name("waiting"),
            Some(Action::ToggleWaiting)
        );
    }

    #[test]
    fn removed_note_attachment_actions_are_not_rebindable() {
        assert_eq!(Action::from_keybind_name("note"), None);
        assert_eq!(Action::from_keybind_name("open_note"), None);
        assert_eq!(Action::from_keybind_name("create_note"), None);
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
}
