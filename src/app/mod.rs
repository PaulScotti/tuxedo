use std::cell::Cell;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;

use chrono::{Local, NaiveDateTime};

use crate::config::Config;
use crate::core::Store;
use crate::core::outcome::{DrainReport, Reconcile};
use crate::serve::{self, ShareInfo};
use crate::theme::{self, Theme};
use crate::todo::Task;

const DEFAULT_NEW_TASK_CONTEXT: &str = "@Paul";

mod autocomplete;
mod bulk;
mod chord;
mod draft;
mod draft_overlay;
mod flash;
mod mutations;
pub mod palette;
mod picker;
mod prefs;
mod saved;
mod selection;
mod types;
mod visibility;

#[cfg(test)]
pub(crate) mod test_support;

pub use crate::core::History;
pub use crate::core::filter::{ListDueBucket, ordered_unique};
pub use autocomplete::{ActiveToken, AutocompleteTarget, TokenKind, active_token};
pub use chord::Chord;
pub use draft::{DraftCursor, DraftState};
pub use draft_overlay::{
    BuilderField, CalendarState, CalendarTarget, DraftOverlay, OverlayKind, PriorityChooserState,
    REC_UNIT_ORDER, RecurrenceBuilderState, SLASH_ENTRIES, SlashEntry, SlashKind, SlashMenuState,
    format_rec_value, recurrence_next_preview,
};
pub use flash::Flash;
pub use palette::CommandPaletteState;
pub use prefs::{Layout, Prefs};
pub use selection::Selection;
pub use types::{
    AUTOCOMPLETE_CAP, AddOutcome, ContextGroup, Density, EditField, FLASH_TTL, Filter,
    LEADER_WINDOW, Mode, SavedFilter, Sort, UNDO_LIMIT, WeekStart,
};
pub use visibility::GroupKey;

pub struct App {
    /// The headless durable store: tasks, history, persistence, and `today`.
    pub(crate) store: Store,
    pub mode: Mode,
    pub prefs: Prefs,
    pub cursor: usize,
    /// Crate-private: same reason as `view` — `visible_cache` would drift.
    /// Read via `filter()`; mutate via the filter setter methods.
    pub(crate) filter: Filter,
    pub draft: DraftState,
    /// Optional task details for the Add/Edit Task form. Kept separate from
    /// `draft` so metadata completion and syntax helpers remain scoped to the
    /// actual task line.
    edit_notes: DraftState,
    edit_field: EditField,
    /// Add-form checkbox. Editing an existing task never changes completion
    /// state through this control; that remains the list-level `x` action.
    add_already_done: bool,
    /// Parent selected when a child editor was opened. `None` means the
    /// draft creates an ordinary root task.
    pub(crate) draft_parent: Option<usize>,
    /// Absolute index of the subtree waiting for a destination after the user
    /// presses Tab. While set, a task click (or Enter on the cursor) chooses
    /// the new parent; structural changes clear it before indices can drift.
    pending_nest: Option<usize>,
    pub selection: Selection,
    flash_state: Flash,
    pub chord: Chord,
    pub file_path: PathBuf,
    /// Resolved path of the on-disk config file. Set by the binary after
    /// construction so the settings overlay can render a stable, real path
    /// without the renderer having to reach into the environment itself.
    /// `None` in tests/examples that don't care about the value.
    pub config_path: Option<PathBuf>,
    pub should_quit: bool,
    visible_cache: Vec<usize>,
    /// Parallel to `visible_cache`: `visible_groups[i]` is the group key for
    /// the row at `visible_cache[i]`. `GroupKey::None` for List under
    /// `Sort::File`; priority/due bucket keys under other list sorts.
    visible_groups: Vec<crate::app::visibility::GroupKey>,
    /// Latest known release tag, populated asynchronously by the update
    /// checker. `None` while we haven't heard back (or the check is disabled,
    /// e.g. in tests). The UI compares this against `CARGO_PKG_VERSION` to
    /// decide whether to surface an "update available" hint.
    pub(crate) latest_version: Option<String>,
    /// Receiver for the background update check. Drained each tick; cleared
    /// once a result has been received or the sender hung up.
    update_check: Option<Receiver<Option<String>>>,
    /// Receiver for an explicit Google Calendar sync started from the TUI.
    /// Presence means a sync is in flight; drained each tick so the UI can
    /// show a progress indicator without blocking on network calls.
    gcal_sync: Option<Receiver<Result<crate::gcal::SyncReport, String>>>,
    /// Read-only snapshot of tuxedo-managed Google Calendar events for
    /// `today`, used by the detail sidebar calendar. Refreshed off-thread so
    /// showing the sidebar does not block the TUI.
    gcal_today_events: Vec<crate::gcal::SyncedTaskEvent>,
    gcal_today_error: Option<String>,
    gcal_today_loaded: bool,
    gcal_today_refresh: Option<Receiver<Result<Vec<crate::gcal::SyncedTaskEvent>, String>>>,
    /// Minute tick used to redraw calendar-active task styles while the TUI is
    /// otherwise idle.
    gcal_clock_tick: i64,
    /// Receiver for a static tasks website sync started from the TUI.
    /// This writes the generated pages, commits them, and pushes the website
    /// repo off-thread so the terminal stays responsive.
    site_sync: Option<Receiver<Result<crate::site::SiteSyncReport, String>>>,
    /// User-named saved searches, loaded from config at startup and managed
    /// through the command palette.
    pub saved_filters: Vec<SavedFilter>,
    /// The search string that was active when the saved-search picker opened, so
    /// cancelling (`Esc`) restores it instead of leaving the previewed
    /// filter applied. `None` outside `Mode::PickSavedFilter`.
    saved_pick_restore: Option<String>,
    /// Index into `saved_filters` of the row the saved-search picker currently
    /// previews. Tracked explicitly rather than re-derived from
    /// `filter.search` so duplicate queries don't strand j/k. Only
    /// meaningful while `Mode::PickSavedFilter`; re-seeded on each open.
    saved_pick_idx: usize,
    pub command_palette: CommandPaletteState,
    /// Vertical scroll offset (rows from the top of the line list). Updated at
    /// render time via `Cell` so the renderer can keep the cursor row visible
    /// without taking `&mut self`.
    pub(crate) view_scroll: Cell<u16>,
    /// Handle to the in-TUI browser workspace. `None` until the first time
    /// the user presses `s` (or invokes "open browser workspace" from the
    /// palette). Once bound, the entry stays for the rest of the
    /// session and the overlay just re-displays the saved QR.
    share: Option<ShareInfo>,
    /// Browser requests waiting to run on the App/Store owner thread.
    task_commands: Option<Receiver<serve::tasks::TaskCommand>>,
    /// Theme index captured when the theme picker opened, so cancel
    /// can restore it.
    theme_pick_orig: usize,
}

impl App {
    /// Construct a single-file App.
    pub fn new(file_path: PathBuf, body: String, today: String, cfg: Config) -> Self {
        let store = Store::new(file_path.clone(), body, today);
        Self::from_store(store, file_path, cfg)
    }

    /// Construct an App whose live tasks are merged from the ordinary todo
    /// file and a dedicated `@Personal` file while keeping one TUI list.
    pub fn new_with_personal(
        file_path: PathBuf,
        personal_path: PathBuf,
        body: String,
        personal_body: String,
        today: String,
        cfg: Config,
    ) -> Self {
        let store =
            Store::new_with_personal(file_path.clone(), personal_path, body, personal_body, today);
        Self::from_store(store, file_path, cfg)
    }

    fn from_store(store: Store, file_path: PathBuf, cfg: Config) -> Self {
        // Read saved filters before `cfg` is moved into `Prefs::from_config`.
        let saved_filters = cfg
            .filters
            .iter()
            .map(|(name, query)| SavedFilter {
                name: name.clone(),
                query: query.clone(),
            })
            .collect();
        let mut app = Self {
            store,
            mode: Mode::Normal,
            prefs: Prefs::from_config(cfg),
            cursor: 0,
            filter: Filter::default(),
            draft: DraftState::default(),
            edit_notes: DraftState::default(),
            edit_field: EditField::Task,
            add_already_done: false,
            draft_parent: None,
            pending_nest: None,
            selection: Selection::default(),
            flash_state: Flash::default(),
            chord: Chord::default(),
            file_path,
            config_path: None,
            should_quit: false,
            visible_cache: Vec::new(),
            visible_groups: Vec::new(),
            latest_version: None,
            update_check: None,
            gcal_sync: None,
            gcal_today_events: Vec::new(),
            gcal_today_error: None,
            gcal_today_loaded: false,
            gcal_today_refresh: None,
            gcal_clock_tick: calendar_clock_tick(),
            site_sync: None,
            saved_filters,
            saved_pick_restore: None,
            saved_pick_idx: 0,
            command_palette: CommandPaletteState::default(),
            view_scroll: Cell::new(0),
            share: None,
            task_commands: None,
            theme_pick_orig: 0,
        };
        app.recompute_visible();
        app
    }

    /// Rebind the App to a different on-disk file at runtime, replacing the
    /// store (tasks, history, external-change baseline) with a fresh one for
    /// `file_path` loaded from `body`. Prefs, saved
    /// filters, theme, and config live on `App` and are left intact. Used by
    /// the first-run welcome prompt to swap from the placeholder file to the
    /// chosen one. Resets the cursor and recomputes the visible cache.
    pub fn open_file(&mut self, file_path: PathBuf, body: String) {
        let today = self.store.today().to_string();
        self.store = Store::new(file_path.clone(), body, today);
        self.clear_visual_selection();
        self.finish_task_edit();
        self.draft_parent = None;
        self.pending_nest = None;
        self.file_path = file_path;
        self.cursor = 0;
        self.recompute_visible();
    }

    /// Move every `@Personal` task to the configured personal file and every
    /// other task to the primary file. No-op for ordinary single-file Apps.
    pub fn ensure_personal_partition(&mut self) -> Result<bool, crate::core::StoreError> {
        let changed = self.store.ensure_personal_partition()?;
        if changed {
            self.recompute_visible();
        }
        Ok(changed)
    }

    /// Idempotent: bind the browser workspace on first call, then store
    /// the [`ShareInfo`] so subsequent calls just re-show the overlay.
    ///
    /// First-call behavior: if the user has a persisted token + port in
    /// config, reuse them so phone bookmarks survive across sessions.
    /// Otherwise, generate a fresh token, let the OS pick a port, and
    /// write both back to the config. If the persisted port is taken
    /// (another tuxedo instance on the same machine, say), fall back to
    /// an OS-assigned port and rewrite the config so the next session
    /// starts fresh.
    pub fn ensure_share_started(&mut self) -> Result<&ShareInfo, String> {
        // Two-step to dodge stable's lack of Polonius: do the bind work
        // first (which needs `&mut self`), then the unconditional final
        // borrow returns the now-present `ShareInfo`.
        if self.share.is_none() {
            let info = self.bind_share()?;
            self.share = Some(info);
        }
        Ok(self
            .share
            .as_ref()
            .expect("share is Some after the bind branch"))
    }

    fn bind_share(&mut self) -> Result<ShareInfo, String> {
        let cfg = Config::load();
        let token = match cfg.share_token {
            Some(t) => t,
            None => serve::net::generate_token().map_err(|e| format!("token: {e}"))?,
        };
        let requested_port = cfg.share_port.unwrap_or(0);
        let (commands, receiver) = serve::tasks::command_channel();
        let info = match serve::start(token.clone(), requested_port, commands.clone()) {
            Ok(info) => info,
            Err(_) if requested_port != 0 => {
                // Configured port is taken — fall back to OS-assigned.
                serve::start(token.clone(), 0, commands).map_err(|e| format!("bind: {e}"))?
            }
            Err(e) => return Err(format!("bind: {e}")),
        };
        // Persist token + port back to config so phone bookmarks survive.
        // Load fresh first so we don't clobber any prefs the user has
        // toggled since this App was constructed.
        let mut to_save = Config::load();
        to_save.share_token = Some(info.token.clone());
        to_save.share_port = Some(info.port);
        if let Err(e) = to_save.save() {
            self.flash(format!("share config save failed: {e}"));
        }
        self.task_commands = Some(receiver);
        Ok(info)
    }

    pub fn share_info(&self) -> Option<&ShareInfo> {
        self.share.as_ref()
    }

    /// Run all browser requests currently queued by the workspace server. The
    /// HTTP thread only transports typed commands; this method is the sole
    /// owner of task mutation and therefore preserves reconciliation + undo.
    pub fn poll_task_commands(&mut self) -> bool {
        let mut pending = Vec::new();
        let mut disconnected = false;
        if let Some(receiver) = &self.task_commands {
            loop {
                match receiver.try_recv() {
                    Ok(command) => pending.push(command),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            self.task_commands = None;
        }

        let mut changed = false;
        for command in pending {
            let before = self.task_revision();
            let result = self.apply_task_command(command.expected_revision, command.operation);
            changed |= result
                .as_ref()
                .is_ok_and(|snapshot| snapshot.revision != before);
            let _ = command.reply.send(result);
        }
        changed
    }

    fn apply_task_command(
        &mut self,
        expected_revision: Option<String>,
        operation: serve::tasks::TaskOperation,
    ) -> serve::tasks::TaskCommandResult {
        use crate::core::{
            AddOutcome, CompleteOutcome, DeleteOutcome, EditOutcome, HierarchyOutcome,
        };
        use serve::tasks::{TaskCommandError, TaskOperation};

        match self.store.reconcile() {
            Reconcile::Unchanged => {}
            Reconcile::Reloaded => self.on_reload(),
            Reconcile::ReadError => {
                return Err(TaskCommandError::Internal(
                    "could not verify the task file".into(),
                ));
            }
        }
        if expected_revision
            .as_deref()
            .is_some_and(|expected| expected != self.task_revision())
        {
            return Err(TaskCommandError::Conflict);
        }

        let mut follow = None;
        let mut flash = None;
        match operation {
            TaskOperation::Snapshot => {}
            TaskOperation::Add { text, parent_index } => {
                let mut text = text;
                if crate::nl::looks_like_natural_language(&text)
                    && let Ok(today) =
                        chrono::NaiveDate::parse_from_str(self.store.today(), "%Y-%m-%d")
                    && let Some(parsed) = crate::nl::try_parse(&text, today)
                {
                    if parsed.body.trim().is_empty() {
                        return Err(TaskCommandError::Invalid(
                            "add a task description before its date or context".into(),
                        ));
                    }
                    text = crate::nl::format_as_todo_txt(&parsed);
                }
                if !has_context_token(&text) {
                    let inherited = parent_index
                        .and_then(|parent| self.store.tasks().get(parent))
                        .map(|parent| parent.contexts.as_slice())
                        .unwrap_or_default();
                    if inherited.is_empty() {
                        text.push(' ');
                        text.push_str(DEFAULT_NEW_TASK_CONTEXT);
                    } else {
                        for context in inherited {
                            text.push(' ');
                            text.push('@');
                            text.push_str(context);
                        }
                    }
                }
                let outcome = match parent_index {
                    Some(parent) => self.store.add_finalized_subtask(parent, &text),
                    None => self.store.add_finalized(&text),
                };
                match outcome {
                    AddOutcome::Added { abs } => {
                        follow = Some(abs);
                        flash = Some(if parent_index.is_some() {
                            "web: sub-task added"
                        } else {
                            "web: task added"
                        });
                    }
                    AddOutcome::Empty => {
                        return Err(TaskCommandError::Invalid("task text is empty".into()));
                    }
                    AddOutcome::Aborted(Reconcile::Reloaded) => {
                        return Err(TaskCommandError::Conflict);
                    }
                    AddOutcome::Aborted(_) => {
                        return Err(TaskCommandError::Internal("task file unavailable".into()));
                    }
                    AddOutcome::Error(error) => {
                        if parent_index.is_some_and(|parent| parent >= self.store.tasks().len()) {
                            return Err(TaskCommandError::NotFound);
                        }
                        return Err(TaskCommandError::Invalid(error.to_string()));
                    }
                }
            }
            TaskOperation::Edit { index, text } => {
                match self.store.edit_preserving_notes(index, &text) {
                    EditOutcome::Saved { abs } => {
                        follow = Some(abs);
                        flash = Some("web: task saved");
                    }
                    EditOutcome::Empty => {
                        return Err(TaskCommandError::Invalid("task text is empty".into()));
                    }
                    EditOutcome::OutOfRange => return Err(TaskCommandError::NotFound),
                    EditOutcome::Aborted(Reconcile::Reloaded) => {
                        return Err(TaskCommandError::Conflict);
                    }
                    EditOutcome::Aborted(_) => {
                        return Err(TaskCommandError::Internal("task file unavailable".into()));
                    }
                    EditOutcome::TermNotFound => unreachable!("whole-line edit cannot miss a term"),
                    EditOutcome::Error(error) => {
                        return Err(TaskCommandError::Invalid(error.to_string()));
                    }
                }
            }
            TaskOperation::SetCompleted { index, done } => {
                let Some(task) = self.store.tasks().get(index) else {
                    return Err(TaskCommandError::NotFound);
                };
                if task.done != done {
                    match self.store.toggle_complete(index) {
                        CompleteOutcome::Completed { abs }
                        | CompleteOutcome::Uncompleted { abs } => follow = Some(abs),
                        CompleteOutcome::CompletedSpawned { next, .. } => follow = Some(next),
                        CompleteOutcome::OutOfRange => return Err(TaskCommandError::NotFound),
                        CompleteOutcome::Aborted(Reconcile::Reloaded) => {
                            return Err(TaskCommandError::Conflict);
                        }
                        CompleteOutcome::Aborted(_) => {
                            return Err(TaskCommandError::Internal("task file unavailable".into()));
                        }
                        CompleteOutcome::Error(error) => {
                            return Err(TaskCommandError::Internal(error.to_string()));
                        }
                    }
                    flash = Some(if done {
                        "web: task completed"
                    } else {
                        "web: task reopened"
                    });
                }
            }
            TaskOperation::Delete { index } => match self.store.delete(index) {
                DeleteOutcome::Deleted { abs } => {
                    follow = Some(abs.min(self.store.tasks().len().saturating_sub(1)));
                    flash = Some("web: task deleted");
                }
                DeleteOutcome::OutOfRange => return Err(TaskCommandError::NotFound),
                DeleteOutcome::Aborted(Reconcile::Reloaded) => {
                    return Err(TaskCommandError::Conflict);
                }
                DeleteOutcome::Aborted(_) => {
                    return Err(TaskCommandError::Internal("task file unavailable".into()));
                }
                DeleteOutcome::Error(error) => {
                    return Err(TaskCommandError::Internal(error.to_string()));
                }
            },
            TaskOperation::Indent {
                index,
                parent_index,
            } => match self.store.indent_subtree_under(index, parent_index) {
                HierarchyOutcome::Changed { abs, .. } => {
                    follow = Some(abs);
                    flash = Some("web: task indented");
                }
                HierarchyOutcome::Unchanged => {
                    return Err(TaskCommandError::Invalid(
                        "task has no previous sibling".into(),
                    ));
                }
                HierarchyOutcome::OutOfRange => return Err(TaskCommandError::NotFound),
                HierarchyOutcome::Aborted(Reconcile::Reloaded) => {
                    return Err(TaskCommandError::Conflict);
                }
                HierarchyOutcome::Aborted(_) => {
                    return Err(TaskCommandError::Internal("task file unavailable".into()));
                }
                HierarchyOutcome::Error(error) => {
                    return Err(TaskCommandError::Internal(error.to_string()));
                }
            },
            TaskOperation::Outdent { index } => match self.store.outdent_subtree(index) {
                HierarchyOutcome::Changed { abs, .. } => {
                    follow = Some(abs);
                    flash = Some("web: task outdented");
                }
                HierarchyOutcome::Unchanged => {
                    return Err(TaskCommandError::Invalid(
                        "task is already at the root".into(),
                    ));
                }
                HierarchyOutcome::OutOfRange => return Err(TaskCommandError::NotFound),
                HierarchyOutcome::Aborted(Reconcile::Reloaded) => {
                    return Err(TaskCommandError::Conflict);
                }
                HierarchyOutcome::Aborted(_) => {
                    return Err(TaskCommandError::Internal("task file unavailable".into()));
                }
                HierarchyOutcome::Error(error) => {
                    return Err(TaskCommandError::Internal(error.to_string()));
                }
            },
        }

        if let Some(abs) = follow {
            // Browser writes can land while the terminal is holding a Visual
            // selection. Even when this particular operation only edits a
            // line, its absolute index came from another snapshot; discard
            // the terminal selection before either side can reuse stale
            // indices after a structural browser mutation.
            self.after_structural_mutation(Some(abs));
        }
        if let Some(message) = flash {
            self.flash(message);
        }
        Ok(self.task_snapshot())
    }

    fn task_revision(&self) -> String {
        // Deterministic FNV-1a over exactly what is serialized to todo.txt.
        let mut hash = 0xcbf29ce484222325u64;
        for byte in crate::todo::serialize(self.store.tasks()).bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!("{hash:016x}")
    }

    fn task_snapshot(&self) -> serve::tasks::TaskSnapshot {
        let tasks = self
            .store
            .tasks()
            .iter()
            .enumerate()
            .map(|(index, task)| serve::tasks::TaskView {
                index,
                raw: task.editable_raw(),
                depth: task.depth,
                done: task.done,
                contexts: task.contexts.clone(),
            })
            .collect();
        let inbox = std::fs::read_to_string(crate::inbox::path_for(self.store.file_path()))
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(str::to_string)
            .collect();
        let combos = ContextGroup::all()
            .iter()
            .map(|group| serve::tasks::ComboView {
                id: group.slug().to_string(),
                name: group.label().to_string(),
            })
            .collect();
        serve::tasks::TaskSnapshot {
            revision: self.task_revision(),
            tasks,
            inbox,
            combos,
        }
    }

    /// Install the receiver from [`update::spawn_check`](crate::update::spawn_check).
    /// `main` calls this; tests leave it unset so the App stays inert and
    /// doesn't spawn network work as a side effect of construction.
    pub fn set_update_check(&mut self, rx: Receiver<Option<String>>) {
        self.update_check = Some(rx);
    }

    /// Drain the update-check receiver. Returns `true` if a new latest
    /// version was just received — callers use this to trigger a redraw so
    /// the status bar can paint the indicator on the next frame.
    pub fn poll_update_check(&mut self) -> bool {
        let Some(rx) = &self.update_check else {
            return false;
        };
        match rx.try_recv() {
            Ok(maybe_tag) => {
                self.latest_version = maybe_tag;
                self.update_check = None;
                self.latest_version.is_some()
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.update_check = None;
                false
            }
        }
    }

    /// Drain an explicit Google Calendar sync started from the TUI. Returns
    /// true when the visible state changed and the frame should redraw.
    pub fn poll_gcal_sync(&mut self) -> bool {
        let result = match &self.gcal_sync {
            Some(rx) => rx.try_recv(),
            None => return false,
        };
        match result {
            Ok(Ok(report)) => {
                self.gcal_sync = None;
                self.flash(format!(
                    "gcal synced: {} planned, {} inserted, {} updated, {} deleted, {} unscheduled",
                    report.planned,
                    report.inserted,
                    report.updated,
                    report.deleted,
                    report.unscheduled
                ));
                self.start_gcal_today_refresh();
                true
            }
            Ok(Err(e)) => {
                self.gcal_sync = None;
                self.flash(format!("gcal sync failed: {e}"));
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.gcal_sync = None;
                self.flash("gcal sync failed: worker disconnected");
                true
            }
        }
    }

    pub fn gcal_sync_running(&self) -> bool {
        self.gcal_sync.is_some()
    }

    pub fn ensure_gcal_today_loaded(&mut self) {
        if self.gcal_today_loaded || self.gcal_today_refresh.is_some() {
            return;
        }
        self.start_gcal_today_refresh();
    }

    pub fn start_gcal_today_refresh(&mut self) {
        if self.gcal_today_refresh.is_some() {
            return;
        }
        let today = self.store.today().to_string();
        let (tx, rx) = channel();
        self.gcal_today_error = None;
        self.gcal_today_refresh = Some(rx);
        thread::spawn(move || {
            let result = crate::gcal::synced_today(&today).map_err(|e| e.to_string());
            let _ = tx.send(result);
        });
    }

    pub fn poll_gcal_today_refresh(&mut self) -> bool {
        let result = match &self.gcal_today_refresh {
            Some(rx) => rx.try_recv(),
            None => return false,
        };
        match result {
            Ok(Ok(events)) => {
                self.gcal_today_events = events;
                self.gcal_today_error = None;
                self.gcal_today_loaded = true;
                self.gcal_today_refresh = None;
                true
            }
            Ok(Err(e)) => {
                self.gcal_today_error = Some(e);
                self.gcal_today_loaded = true;
                self.gcal_today_refresh = None;
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.gcal_today_error =
                    Some("gcal calendar refresh failed: worker disconnected".to_string());
                self.gcal_today_loaded = true;
                self.gcal_today_refresh = None;
                true
            }
        }
    }

    pub fn poll_gcal_clock(&mut self) -> bool {
        if !self.prefs.layout.right && self.gcal_today_events.is_empty() {
            return false;
        }
        let tick = calendar_clock_tick();
        if tick == self.gcal_clock_tick {
            return false;
        }
        self.gcal_clock_tick = tick;
        true
    }

    pub fn gcal_today_events(&self) -> &[crate::gcal::SyncedTaskEvent] {
        &self.gcal_today_events
    }

    pub fn task_has_current_gcal_event_at(&self, abs: usize, now: NaiveDateTime) -> bool {
        let Some(task) = self.store.tasks().get(abs) else {
            return false;
        };
        let key = crate::gcal::task_key(abs, task);
        let title = crate::todo::body_only(&task.raw);
        self.gcal_today_events.iter().any(|event| {
            event.start <= now
                && now < event.end
                && (event.key == key || event.title.trim() == title)
        })
    }

    pub fn gcal_today_status(&self) -> GcalTodayStatus<'_> {
        if self.gcal_today_refresh.is_some() {
            GcalTodayStatus::Loading
        } else if let Some(e) = self.gcal_today_error.as_deref() {
            GcalTodayStatus::Error(e)
        } else if self.gcal_today_loaded {
            GcalTodayStatus::Ready
        } else {
            GcalTodayStatus::Unloaded
        }
    }

    /// Drain an explicit static tasks website sync started from the TUI.
    /// Returns true when a completion flash should redraw.
    pub fn poll_site_sync(&mut self) -> bool {
        let result = match &self.site_sync {
            Some(rx) => rx.try_recv(),
            None => return false,
        };
        match result {
            Ok(Ok(report)) => {
                self.site_sync = None;
                if report.committed {
                    self.flash(format!(
                        "tasks site synced: {} tasks, {} contexts, pushed {}",
                        report.tasks,
                        report.contexts,
                        report.commit.as_deref().unwrap_or("commit")
                    ));
                } else {
                    self.flash(format!(
                        "tasks site unchanged; no push ({} tasks, {} contexts)",
                        report.tasks, report.contexts
                    ));
                }
                true
            }
            Ok(Err(e)) => {
                self.site_sync = None;
                self.flash(format!("tasks site sync failed: {e}"));
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.site_sync = None;
                self.flash("tasks site sync failed: worker disconnected");
                true
            }
        }
    }

    pub fn site_sync_running(&self) -> bool {
        self.site_sync.is_some()
    }

    /// Returns the latest known release tag *if* it is strictly newer than
    /// the running binary. The status bar uses this to decide whether to
    /// draw an "update available" hint.
    pub fn update_available(&self) -> Option<&str> {
        let latest = self.latest_version.as_deref()?;
        if crate::update::is_newer(latest, env!("CARGO_PKG_VERSION")) {
            Some(latest)
        } else {
            None
        }
    }

    pub fn theme(&self) -> &'static Theme {
        self.prefs.theme()
    }

    /// Mode the rest of the UI should react to. While the command palette is
    /// open, the underlying list/sidebars should keep rendering as if the
    /// user were still in the mode they came from — otherwise opening the
    /// palette mid-Visual hides the multi-select checkboxes and similar
    /// mode-driven affordances.
    pub fn effective_mode(&self) -> Mode {
        match self.mode {
            Mode::CommandPalette => self.command_palette.prior().unwrap_or(self.mode),
            m => m,
        }
    }

    pub fn sort_label(&self) -> &'static str {
        self.prefs.sort_label()
    }

    /// Persist preferences. On failure, flashes a short error so the user
    /// sees the problem inside the TUI (writing to stderr would smash the
    /// alt-screen).
    pub fn save_prefs(&mut self) {
        if let Err(e) = self.prefs.save() {
            self.flash(format!("config save failed: {e}"));
        }
    }

    pub fn cycle_theme(&mut self) {
        let msg = self.prefs.cycle_theme();
        self.flash(msg);
        self.save_prefs();
    }

    /// Enter theme picker mode. Snapshot the current theme index so
    /// cancel can restore it. j/k live-previews; Enter accepts; Esc
    /// reverts.
    pub fn enter_pick_theme(&mut self) {
        self.theme_pick_orig = self.prefs.theme_idx();
        self.mode = Mode::PickTheme;
    }

    /// Step through themes in `forward` (true = next) direction with
    /// wrap-around. The theme is applied immediately for live preview.
    pub fn pick_theme_step(&mut self, forward: bool) {
        let all = theme::all();
        let len = all.len();
        if len <= 1 {
            return;
        }
        let cur = self.prefs.theme_idx();
        let next = if forward {
            (cur + 1) % len
        } else {
            (cur + len - 1) % len
        };
        self.prefs.set_theme_idx(next);
    }

    /// Accept the previewed theme and persist to config.
    pub fn pick_theme_accept(&mut self) {
        self.mode = Mode::Normal;
        self.save_prefs();
        self.flash(format!("theme: {}", self.theme().name));
    }

    /// Cancel the picker and restore the theme that was active when
    /// the picker opened.
    pub fn pick_theme_cancel(&mut self) {
        self.prefs.set_theme_idx(self.theme_pick_orig);
        self.mode = Mode::Normal;
    }

    pub fn cycle_density(&mut self) {
        let msg = self.prefs.cycle_density();
        self.flash(msg);
        self.save_prefs();
    }

    pub fn cycle_sort(&mut self) {
        let msg = self.prefs.cycle_sort();
        self.flash(msg);
        self.recompute_visible();
        self.save_prefs();
    }

    pub fn cycle_week_start(&mut self) {
        let msg = self.prefs.cycle_week_start();
        self.flash(msg);
        self.recompute_visible();
        self.save_prefs();
    }

    /// Apply a freshly loaded config without disturbing task state, active
    /// filters, or local integrations that are already running.
    pub fn reload_config(&mut self, new_cfg: Config) {
        self.prefs = Prefs::from_config(new_cfg.clone());
        self.saved_filters = new_cfg
            .filters
            .iter()
            .map(|(name, query)| SavedFilter {
                name: name.clone(),
                query: query.clone(),
            })
            .collect();
        self.recompute_visible();
        self.clamp_cursor();
    }

    pub fn sync_gcal_now(&mut self) {
        if self.gcal_sync.is_some() {
            self.flash("gcal sync already running");
            return;
        }
        let tasks = self.store.tasks().to_vec();
        let today = self.store.today().to_string();
        let source_path = self.store.file_path().to_path_buf();
        let (tx, rx) = channel();
        self.gcal_sync = Some(rx);
        self.flash("gcal syncing...");
        thread::spawn(move || {
            let result =
                crate::gcal::sync(&tasks, &today, &source_path, false).map_err(|e| e.to_string());
            let _ = tx.send(result);
        });
    }

    pub fn sync_site_now(&mut self) {
        if self.site_sync.is_some() {
            self.flash("tasks site sync already running");
            return;
        }
        if !self.check_external_changes() {
            self.flash("tasks site sync skipped: file changed; press V again");
            return;
        }
        let tasks = self.store.tasks().to_vec();
        let today = self.store.today().to_string();
        let source_path = self.store.file_path().to_path_buf();
        let (tx, rx) = channel();
        self.site_sync = Some(rx);
        self.flash("tasks site syncing...");
        thread::spawn(move || {
            let result = crate::site::sync(&tasks, &today, &source_path).map_err(|e| e.to_string());
            let _ = tx.send(result);
        });
    }

    /// Read-only view of the parsed task list. Mutations go through
    /// dedicated methods so history/persist/visible-cache stay coherent.
    pub fn tasks(&self) -> &[Task] {
        self.store.tasks()
    }

    /// The cached "today" (ISO `YYYY-MM-DD`) the store resolves dates against.
    pub fn today(&self) -> &str {
        self.store.today()
    }

    /// Cloned `raw` for the task at `abs`, or `None` if out of range.
    /// Returning an owned `String` so the caller can hold it across `&mut self`
    /// calls (the common shape for "load draft from current task").
    pub fn task_raw(&self, abs: usize) -> Option<String> {
        self.store.task_raw(abs)
    }

    pub fn task_editable_raw(&self, abs: usize) -> Option<String> {
        self.store.task_editable_raw(abs)
    }

    pub fn task_editor_raw(&self, abs: usize) -> Option<String> {
        self.store.task_editor_raw(abs)
    }

    /// Task under the cursor.
    pub fn cur_task(&self) -> Option<&Task> {
        let i = self.cur_abs()?;
        self.store.tasks().get(i)
    }

    /// Index of the task under the cursor into `self.tasks`.
    pub fn cur_task_index_in_tasks(&self) -> Option<usize> {
        self.cur_abs()
    }

    /// Read-only view of the active filter.
    pub fn filter(&self) -> &Filter {
        &self.filter
    }

    /// Set the search-filter text. Cursor resets and the cache is recomputed.
    /// Typing into the search prompt calls this on every keystroke.
    pub fn set_search(&mut self, search: String) {
        self.filter.search = search;
        self.cursor = 0;
        self.recompute_visible();
    }

    /// Clear just the search component of the filter.
    pub fn clear_search(&mut self) {
        if self.filter.search.is_empty() {
            return;
        }
        self.filter.search.clear();
        self.cursor = 0;
        self.recompute_visible();
    }

    /// Set or clear the active context filter. `None` removes it.
    pub fn set_context_filter(&mut self, context: Option<String>) {
        self.filter.context = context;
        self.filter.context_group = None;
        self.cursor = 0;
        self.recompute_visible();
    }

    /// Set or clear the active combo context filter. `None` removes it.
    pub fn set_context_group_filter(&mut self, group: Option<ContextGroup>) {
        self.filter.context = None;
        self.filter.context_group = group;
        self.cursor = 0;
        self.recompute_visible();
    }

    /// Update the cached "today" string. When it changes, the visible cache
    /// is recomputed so threshold-hidden tasks become visible the moment the
    /// wall clock crosses midnight (without requiring an app restart).
    /// Returns `true` iff the date actually advanced — callers use this to
    /// trigger a redraw.
    pub fn refresh_today(&mut self, now: String) -> bool {
        if self.store.set_today(now) {
            self.recompute_visible();
            self.start_gcal_today_refresh();
            true
        } else {
            false
        }
    }

    /// Drop every filter component (context + combo + search).
    pub fn clear_filter(&mut self) {
        if !self.filter.has_any() {
            return;
        }
        self.filter.clear();
        self.cursor = 0;
        self.recompute_visible();
    }

    // ---- shared helpers for the mutation wrappers -----------------------

    /// After a successful mutation that returned an absolute task index,
    /// rebuild the visible cache and move the cursor to follow that task.
    pub(crate) fn after_mutation(&mut self, follow_abs: usize) {
        self.recompute_visible();
        self.follow_cursor(follow_abs);
    }

    /// Drop the absolute task indices held by Visual mode. Structural store
    /// mutations can insert, remove, or reorder tasks, so retaining this set
    /// could make the next bulk action target entirely different rows.
    pub(crate) fn clear_visual_selection(&mut self) {
        self.selection.clear();
    }

    /// Refresh after a mutation that may change absolute task indices.
    /// Keeping selection invalidation beside the cache rebuild makes it hard
    /// for a new structural App wrapper to update one without the other.
    pub(crate) fn after_structural_mutation(&mut self, follow_abs: Option<usize>) {
        self.pending_nest = None;
        self.clear_visual_selection();
        self.recompute_visible();
        if let Some(abs) = follow_abs {
            self.follow_cursor(abs);
        } else {
            self.clamp_cursor();
        }
    }

    /// Follow a task created from the TUI even when the active combo,
    /// context, search, or visibility preferences would otherwise hide it.
    /// Only fall back to the unfiltered list when necessary, so captures that
    /// already belong in the current view do not disturb the user's place.
    pub(crate) fn after_new_task(&mut self, follow_abs: usize) {
        self.pending_nest = None;
        self.clear_visual_selection();
        self.recompute_visible();
        if !self.visible_cache.contains(&follow_abs) {
            self.filter.clear();
            self.recompute_visible();
        }
        if !self.visible_cache.contains(&follow_abs) {
            self.prefs.show_done = true;
            self.prefs.show_future = true;
            self.recompute_visible();
        }
        self.follow_cursor(follow_abs);
    }

    /// Handle a store reconcile that reloaded the file from disk: reset
    /// transient input state and refresh the view, matching the old
    /// `apply_external_state` behavior.
    pub(crate) fn on_reload(&mut self) {
        let canceled_insert = self.mode == Mode::Insert;
        let canceled_nest = self.pending_nest.take().is_some();
        self.clear_visual_selection();
        self.finish_task_edit();
        if canceled_insert || canceled_nest {
            self.cancel_task_draft();
            self.mode = Mode::Normal;
        }
        self.recompute_visible();
        self.clamp_cursor();
        self.flash(if canceled_insert {
            "file changed on disk — reloaded; edit canceled"
        } else if canceled_nest {
            "file changed on disk — reloaded; move canceled"
        } else {
            "file changed on disk — reloaded"
        });
    }

    /// Map a store reconcile result to the matching flash + view refresh for a
    /// mutation that produced no change of its own (used on the abort paths).
    pub(crate) fn handle_reconcile_abort(&mut self, r: Reconcile) {
        match r {
            Reconcile::Reloaded => self.on_reload(),
            Reconcile::ReadError => self.flash("read failed"),
            Reconcile::Unchanged => {}
        }
    }

    /// Surface a [`DrainReport`] from `Store::drain_inbox` as a flash, matching
    /// the wording the inline drain used to emit, and refresh the view when
    /// tasks were merged.
    pub(crate) fn apply_drain(&mut self, report: DrainReport) {
        if report.merged > 0 {
            self.after_structural_mutation(None);
        }
        if let Some(err) = report.error {
            self.flash(err);
        } else if report.merged > 0 {
            if report.skipped > 0 {
                self.flash(format!(
                    "merged {} from inbox ({} skipped)",
                    report.merged, report.skipped
                ));
            } else {
                self.flash(format!("merged {} from inbox", report.merged));
            }
        } else if report.skipped > 0 {
            self.flash(format!(
                "inbox: {} unparseable, nothing merged",
                report.skipped
            ));
        }
    }

    /// Reconcile against disk and drain the inbox. Returns `true` when it is
    /// safe to proceed (disk unchanged); `false` when the file was reloaded or
    /// unreadable. The TUI run loop and `handle_key` call this each tick.
    pub fn check_external_changes(&mut self) -> bool {
        let reconcile = self.store.reconcile();
        if matches!(reconcile, Reconcile::Reloaded) {
            self.on_reload();
        }
        let report = self.store.drain_inbox();
        self.apply_drain(report);
        matches!(reconcile, Reconcile::Unchanged)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;
    use crate::app::test_support::build_app;

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    #[test]
    fn task_has_current_gcal_event_matches_synced_key_and_window() {
        let mut app = build_app("Call dentist due:2026-05-06\nOther task due:2026-05-06\n");
        let key = crate::gcal::task_key(0, &app.store.tasks()[0]);
        app.gcal_today_events = vec![crate::gcal::SyncedTaskEvent {
            key,
            title: "Call dentist".to_string(),
            start: dt("2026-05-06 09:00"),
            end: dt("2026-05-06 09:30"),
        }];

        assert!(app.task_has_current_gcal_event_at(0, dt("2026-05-06 09:15")));
        assert!(!app.task_has_current_gcal_event_at(0, dt("2026-05-06 09:30")));
        assert!(!app.task_has_current_gcal_event_at(1, dt("2026-05-06 09:15")));
    }

    #[test]
    fn task_has_current_gcal_event_falls_back_to_title_for_old_keys() {
        let mut app = build_app("Call dentist due:2026-05-06\n");
        app.gcal_today_events = vec![crate::gcal::SyncedTaskEvent {
            key: "line:999:old-key".to_string(),
            title: "Call dentist".to_string(),
            start: dt("2026-05-06 09:00"),
            end: dt("2026-05-06 09:30"),
        }];

        assert!(app.task_has_current_gcal_event_at(0, dt("2026-05-06 09:15")));
    }

    #[test]
    fn task_command_pump_returns_snapshots_and_applies_subtasks() {
        use crate::serve::tasks::{TaskCommand, TaskOperation, command_channel};

        let mut app = build_app("Parent @Paul\nNext\n");
        let (commands, receiver) = command_channel();
        app.task_commands = Some(receiver);

        let (reply, response) = std::sync::mpsc::sync_channel(1);
        commands
            .send(TaskCommand {
                expected_revision: None,
                operation: TaskOperation::Snapshot,
                reply,
            })
            .unwrap();
        assert!(!app.poll_task_commands());
        let initial = response.recv().unwrap().unwrap();
        assert_eq!(initial.tasks.len(), 2);
        assert_eq!(initial.combos[0].id, "work");
        assert_eq!(initial.combos[0].name, "Work");
        app.selection.toggle(1);
        app.mode = Mode::Visual;

        let (reply, response) = std::sync::mpsc::sync_channel(1);
        commands
            .send(TaskCommand {
                expected_revision: Some(initial.revision),
                operation: TaskOperation::Add {
                    text: "Child".into(),
                    parent_index: Some(0),
                },
                reply,
            })
            .unwrap();
        assert!(app.poll_task_commands());
        let updated = response.recv().unwrap().unwrap();
        assert_eq!(updated.tasks.len(), 3);
        assert_eq!(updated.tasks[1].depth, 1);
        assert_eq!(updated.tasks[1].contexts, vec!["Paul"]);
        assert!(!updated.tasks[1].raw.contains("modified:"));
        assert!(app.tasks()[1].modified_date.is_none());
        assert_eq!(app.tasks()[1].inferred_modified_date(), Some("2026-05-06"));
        assert!(app.selection.is_empty());
        assert_eq!(app.flash_active(), Some("web: sub-task added"));
    }

    #[test]
    fn browser_indent_honors_explicit_visible_sibling_over_hidden_file_neighbor() {
        use crate::serve::tasks::TaskOperation;

        // Under an @Paul browser filter, A and C are visible while B is hidden.
        // The API must carry A's explicit index rather than letting Store infer
        // the immediately preceding file sibling B.
        let mut app = build_app("A @Paul\nB @Other\nC @Paul\n");
        let revision = app.task_revision();
        let snapshot = app
            .apply_task_command(
                Some(revision),
                TaskOperation::Indent {
                    index: 2,
                    parent_index: 0,
                },
            )
            .unwrap();

        let shape = snapshot
            .tasks
            .iter()
            .map(|task| (task.raw.as_str(), task.depth))
            .collect::<Vec<_>>();
        assert_eq!(shape, vec![("A @Paul", 0), ("C @Paul", 1), ("B @Other", 0)]);
    }

    #[test]
    fn browser_capture_matches_tui_context_defaults_and_nl_overrides() {
        use crate::serve::tasks::{TaskCommandError, TaskOperation};

        let mut app = build_app("Parent @Paul\nContextless parent\n");

        let revision = app.task_revision();
        let snapshot = app
            .apply_task_command(
                Some(revision),
                TaskOperation::Add {
                    text: "Browser root".into(),
                    parent_index: None,
                },
            )
            .unwrap();
        assert_eq!(snapshot.tasks.last().unwrap().contexts, vec!["Paul"]);

        let snapshot = app
            .apply_task_command(
                Some(snapshot.revision),
                TaskOperation::Add {
                    text: "Contextless child".into(),
                    parent_index: Some(1),
                },
            )
            .unwrap();
        assert_eq!(snapshot.tasks[2].depth, 1);
        assert_eq!(snapshot.tasks[2].contexts, vec!["Paul"]);

        let snapshot = app
            .apply_task_command(
                Some(snapshot.revision),
                TaskOperation::Add {
                    text: "Send update tomorrow context Tanishq".into(),
                    parent_index: Some(0),
                },
            )
            .unwrap();
        assert_eq!(snapshot.tasks[1].depth, 1);
        assert_eq!(snapshot.tasks[1].contexts, vec!["Tanishq"]);
        assert!(snapshot.tasks[1].raw.contains("due:"));

        let before = snapshot.tasks.len();
        let result = app.apply_task_command(
            Some(snapshot.revision),
            TaskOperation::Add {
                text: "context Tanishq".into(),
                parent_index: None,
            },
        );
        assert!(matches!(result, Err(TaskCommandError::Invalid(_))));
        assert_eq!(app.tasks().len(), before);
    }

    #[test]
    fn browser_snapshot_hides_notes_and_browser_edit_preserves_them() {
        use crate::serve::tasks::TaskOperation;

        let mut app = build_app(concat!(
            r#"2026-05-01 Draft @Paul notes:"Private Mayo details""#,
            "\n"
        ));
        let snapshot = app.task_snapshot();
        assert_eq!(snapshot.tasks[0].raw, "2026-05-01 Draft @Paul");
        assert!(!snapshot.tasks[0].raw.contains("Mayo"));

        let snapshot = app
            .apply_task_command(
                Some(snapshot.revision),
                TaskOperation::Edit {
                    index: 0,
                    text: "2026-05-01 Revised @Paul".into(),
                },
            )
            .unwrap();
        assert_eq!(snapshot.tasks[0].raw, "2026-05-01 Revised @Paul");
        assert_eq!(
            app.tasks()[0].notes.as_deref(),
            Some("Private Mayo details")
        );
    }

    #[test]
    fn external_reload_cancels_stale_edit_draft() {
        let mut app = build_app("Original\nOther\n");
        app.selection.enter_edit(0);
        app.draft_set("Stale replacement".into());
        app.mode = Mode::Insert;
        std::fs::write(&app.file_path, "Fresh first\nFresh second\n").unwrap();

        assert!(!app.check_external_changes());
        assert_eq!(app.mode, Mode::Normal);
        assert!(app.selection.editing().is_none());
        assert!(app.draft.text().is_empty());
        assert_eq!(app.draft_parent(), None);
        assert_eq!(
            app.flash_active(),
            Some("file changed on disk — reloaded; edit canceled")
        );
        assert_eq!(app.tasks()[0].raw, "Fresh first");
    }

    #[test]
    fn external_reload_cancels_stale_subtask_draft() {
        let mut app = build_app("Original parent\nOther\n");
        app.selection.toggle(1);
        app.begin_subtask_draft(0);
        app.draft_set("Stale child".into());
        app.mode = Mode::Insert;
        std::fs::write(&app.file_path, "Replacement parent\nOther\n").unwrap();

        assert!(!app.check_external_changes());
        assert_eq!(app.mode, Mode::Normal);
        assert!(app.draft.text().is_empty());
        assert_eq!(app.draft_parent(), None);
        assert!(app.selection.is_empty());
        assert_eq!(
            app.flash_active(),
            Some("file changed on disk — reloaded; edit canceled")
        );
        assert_eq!(app.tasks().len(), 2);
    }

    #[test]
    fn external_reload_cancels_a_pending_parent_choice() {
        let mut app = build_app("Moving\nOther\n");
        app.indent_task(0);
        assert_eq!(app.pending_nest_source(), Some(0));
        std::fs::write(&app.file_path, "Fresh first\nFresh second\n").unwrap();

        assert!(!app.check_external_changes());
        assert_eq!(app.pending_nest_source(), None);
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(
            app.flash_active(),
            Some("file changed on disk — reloaded; move canceled")
        );
        assert_eq!(app.tasks()[0].raw, "Fresh first");
    }
}

fn has_context_token(text: &str) -> bool {
    crate::todo::tokens(text).into_iter().any(|token| {
        token
            .raw
            .strip_prefix('@')
            .is_some_and(|context| !context.is_empty())
    })
}

pub enum GcalTodayStatus<'a> {
    Unloaded,
    Loading,
    Ready,
    Error(&'a str),
}

fn calendar_clock_tick() -> i64 {
    Local::now().timestamp() / 60
}
