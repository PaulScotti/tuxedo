use std::cell::Cell;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;

use chrono::{Local, NaiveDateTime};

use crate::config::Config;
use crate::core::Store;
use crate::core::outcome::{DrainReport, Reconcile};
use crate::note;
use crate::serve::{self, ShareInfo};
use crate::theme::{self, Theme};
use crate::todo::Task;

mod ai_project;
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
mod project;
mod saved;
mod selection;
mod types;
mod visibility;

#[cfg(test)]
pub(crate) mod test_support;

pub use crate::core::Archive;
pub use crate::core::History;
pub use crate::core::filter::{ListDueBucket, ordered_unique};
pub use autocomplete::{ActiveToken, AutocompleteTarget, TokenKind, active_token};
pub use chord::Chord;
pub use draft::{DialogInputMode, DraftCursor, DraftState};
pub use draft_overlay::{
    BuilderField, CalendarState, CalendarTarget, DraftOverlay, OverlayKind, PriorityChooserState,
    REC_UNIT_ORDER, RecurrenceBuilderState, SLASH_ENTRIES, SlashEntry, SlashKind, SlashMenuState,
    format_rec_value, recurrence_next_preview,
};
pub use flash::Flash;
pub use palette::CommandPaletteState;
pub use prefs::{Layout, Prefs};
pub use project::ProjectFilterRow;
pub use selection::Selection;
pub use types::{
    AUTOCOMPLETE_CAP, AddOutcome, ContextGroup, Density, FLASH_TTL, Filter, LEADER_WINDOW, Mode,
    ProjectDashboardState, ProjectEditTarget, SavedFilter, Sort, UNDO_LIMIT, View, WeekStart,
};
pub use visibility::GroupKey;

pub struct App {
    /// The headless durable store: tasks, archive, history, persistence, and
    /// `today`. Mutate via the methods on `App` (which map store outcomes to
    /// flash messages and refresh the visible cache); read via `tasks()`,
    /// `archive()`, `task_raw()`, etc.
    pub(crate) store: Store,
    /// Crate-private: writing here would not invalidate `visible_cache`.
    /// Read via `view()`; mutate via `set_view()`.
    pub(crate) view: View,
    pub mode: Mode,
    pub prefs: Prefs,
    pub cursor: usize,
    /// Per-view saved cursor, indexed by `View::idx()`. `set_view` snapshots
    /// the outgoing view's cursor here and restores the incoming view's, so
    /// each view remembers where the user last was.
    pub(crate) view_cursor: [usize; 2],
    /// Crate-private: same reason as `view` — `visible_cache` would drift.
    /// Read via `filter()`; mutate via `set_search`/`set_project`/etc.
    pub(crate) filter: Filter,
    pub draft: DraftState,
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
    /// `Sort::File`; priority/due bucket keys under other List sorts; date
    /// keys for Archive. Renderers read this to draw section headers.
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
    /// AI classifications for newly-added projectless tasks. Each request is
    /// independent so rapid capture/add flows can finish out of order.
    ai_project_jobs: Vec<ai_project::PendingAiProject>,
    /// One coherent backlog taxonomy request, started explicitly from the
    /// command palette. Kept separate from per-task auto assignments.
    ai_project_batch: Option<ai_project::PendingAiProjectBatch>,
    /// One supervised portfolio-level Terra request. Its result can only
    /// stage suggestions in the private project sidecar.
    ai_portfolio_refresh: Option<ai_project::PendingAiPortfolioRefresh>,
    /// Whether terminal mouse capture is currently active. When false, the
    /// terminal owns drag selection so visible text can be copied normally.
    mouse_capture: bool,
    /// User-named saved searches, loaded from config at startup and
    /// upserted via `fs`. Recalled with the `ff` picker.
    pub saved_filters: Vec<SavedFilter>,
    /// The search string that was active when the `ff` picker opened, so
    /// cancelling (`Esc`) restores it instead of leaving the previewed
    /// filter applied. `None` outside `Mode::PickSavedFilter`.
    saved_pick_restore: Option<String>,
    /// Index into `saved_filters` of the row the `ff` picker currently
    /// previews. Tracked explicitly rather than re-derived from
    /// `filter.search` so duplicate queries don't strand j/k. Only
    /// meaningful while `Mode::PickSavedFilter`; re-seeded on each open.
    saved_pick_idx: usize,
    pub command_palette: CommandPaletteState,
    /// Selection/edit state for the expanded project dashboard. The active
    /// project name is copied here when the overlay opens so later filter
    /// changes cannot retarget an in-progress edit.
    pub(crate) project_dashboard: ProjectDashboardState,
    /// Vertical scroll offset (rows from the top of the line list) for each
    /// view, keyed by `View::idx()`. Updated at render time via `Cell` so the
    /// renderer can keep the cursor row visible without taking `&mut self`.
    pub(crate) view_scroll: [Cell<u16>; 2],
    /// Handle to the in-TUI capture server. `None` until the first time
    /// the user presses `s` (or invokes "show capture QR" from the
    /// palette). Once bound, the entry stays for the rest of the
    /// session and the overlay just re-displays the saved QR.
    share: Option<ShareInfo>,
    /// Root used to resolve all relative task-note attachments.
    notes_dir: PathBuf,
    /// Editor launch is deferred until the event loop can restore the TUI.
    pending_editor_path: Option<PathBuf>,
    /// Theme index captured when the theme picker opened, so cancel
    /// can restore it.
    theme_pick_orig: usize,
}

impl App {
    /// Construct an App whose archive is the sibling `done.txt` of `file_path`.
    pub fn new(file_path: PathBuf, body: String, today: String, cfg: Config) -> Self {
        let store = Store::new(file_path.clone(), body, today);
        Self::from_store(store, file_path, cfg)
    }

    /// Like [`App::new`] but with an explicit `done.txt` path (e.g. `DONE_FILE`).
    pub fn new_with_done(
        file_path: PathBuf,
        done_path: PathBuf,
        body: String,
        today: String,
        cfg: Config,
    ) -> Self {
        let store = Store::new_with_done(file_path.clone(), done_path, body, today);
        Self::from_store(store, file_path, cfg)
    }

    fn from_store(store: Store, file_path: PathBuf, cfg: Config) -> Self {
        // Read saved filters before `cfg` is moved into `Prefs::from_config`.
        let notes_dir = note::notes_dir_from_config(cfg.notes_dir.as_deref());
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
            view: View::List,
            mode: Mode::Normal,
            prefs: Prefs::from_config(cfg),
            cursor: 0,
            view_cursor: [0; 2],
            filter: Filter::default(),
            draft: DraftState::default(),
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
            ai_project_jobs: Vec::new(),
            ai_project_batch: None,
            ai_portfolio_refresh: None,
            mouse_capture: false,
            saved_filters,
            saved_pick_restore: None,
            saved_pick_idx: 0,
            command_palette: CommandPaletteState::default(),
            project_dashboard: ProjectDashboardState::default(),
            view_scroll: [Cell::new(0), Cell::new(0)],
            share: None,
            notes_dir,
            pending_editor_path: None,
            theme_pick_orig: 0,
        };
        app.recompute_visible();
        app
    }

    /// Rebind the App to a different on-disk file at runtime, replacing the
    /// store (tasks, archive, history, external-change baseline) with a fresh
    /// one for `file_path`/`done_path` loaded from `body`. Prefs, saved
    /// filters, theme, and config live on `App` and are left intact. Used by
    /// the first-run welcome prompt to swap from the placeholder file to the
    /// chosen one. Resets the cursor and recomputes the visible cache.
    pub fn open_file(&mut self, file_path: PathBuf, done_path: PathBuf, body: String) {
        let today = self.store.today().to_string();
        self.store = Store::new_with_done(file_path.clone(), done_path, body, today);
        self.ai_project_jobs.clear();
        self.ai_project_batch = None;
        self.ai_portfolio_refresh = None;
        self.project_dashboard = ProjectDashboardState::default();
        self.pending_editor_path = None;
        self.file_path = file_path;
        self.cursor = 0;
        self.recompute_visible();
    }

    /// Idempotent: bind the capture server on first call, then store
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
        let info = match serve::start(self.file_path.clone(), token.clone(), requested_port) {
            Ok(info) => info,
            Err(_) if requested_port != 0 => {
                // Configured port is taken — fall back to OS-assigned.
                serve::start(self.file_path.clone(), token.clone(), 0)
                    .map_err(|e| format!("bind: {e}"))?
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
        Ok(info)
    }

    pub fn share_info(&self) -> Option<&ShareInfo> {
        self.share.as_ref()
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

    pub fn mouse_capture_enabled(&self) -> bool {
        self.mouse_capture
    }

    pub fn set_mouse_capture_enabled(&mut self, enabled: bool) {
        self.mouse_capture = enabled;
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
        self.notes_dir = note::notes_dir_from_config(new_cfg.notes_dir.as_deref());
        self.prefs = Prefs::from_config(new_cfg.clone());
        if !self.prefs.ai_project.enabled {
            self.ai_project_jobs.clear();
            self.ai_project_batch = None;
            self.ai_portfolio_refresh = None;
        }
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

    /// Read-only view of the archived (`done.txt`) tasks.
    pub fn archive(&self) -> &Archive {
        self.store.archive()
    }

    /// The cached "today" (ISO `YYYY-MM-DD`) the store resolves dates against.
    pub fn today(&self) -> &str {
        self.store.today()
    }

    pub fn notes_dir(&self) -> &PathBuf {
        &self.notes_dir
    }

    pub fn queue_editor_path(&mut self, path: PathBuf) {
        self.pending_editor_path = Some(path);
    }

    pub fn take_pending_editor_path(&mut self) -> Option<PathBuf> {
        self.pending_editor_path.take()
    }

    /// True when at least one task is marked done. Used by the binary to
    /// decide whether `A` archives or just toggles the archive view.
    pub fn has_completed_tasks(&self) -> bool {
        self.store.has_completed()
    }

    /// Cloned `raw` for the task at `abs`, or `None` if out of range.
    /// Returning an owned `String` so the caller can hold it across `&mut self`
    /// calls (the common shape for "load draft from current task").
    pub fn task_raw(&self, abs: usize) -> Option<String> {
        self.store.task_raw(abs)
    }

    /// Task under the cursor, resolved against the active view's source:
    /// `archive.tasks()` in Archive view, `tasks` otherwise.
    pub fn cur_task(&self) -> Option<&Task> {
        let i = self.cur_abs()?;
        match self.view {
            View::Archive => self.store.archive().tasks().get(i),
            _ => self.store.tasks().get(i),
        }
    }

    /// Pump archive state (startup loader + external `done.txt` edits). Returns
    /// true when the visible archive changed, so the caller redraws. Refreshes
    /// the visible cache when the Archive view is active.
    pub fn poll_archive(&mut self) -> bool {
        let changed = self.store.poll_archive();
        if changed && matches!(self.view, View::Archive) {
            self.recompute_visible();
            self.clamp_cursor();
        }
        changed
    }

    /// Index of the task under the cursor *into `self.tasks`*. Returns `None`
    /// in Archive view because the cursor there points into `archive.tasks()`.
    /// Use this — not `cur_abs()` — for any write that mutates `self.tasks`.
    pub fn cur_task_index_in_tasks(&self) -> Option<usize> {
        if matches!(self.view, View::Archive) {
            return None;
        }
        self.cur_abs()
    }

    /// Read-only view of the active filter.
    pub fn filter(&self) -> &Filter {
        &self.filter
    }

    /// Active top-level view (List/Archive).
    pub fn view(&self) -> View {
        self.view
    }

    /// Switch top-level view. Recomputes the cache so the next frame reflects
    /// the change, snapshots the outgoing view's cursor, and restores the
    /// incoming view's saved cursor (clamped to the new visible length).
    pub fn set_view(&mut self, view: View) {
        if self.view == view {
            return;
        }
        self.view_cursor[self.view.idx()] = self.cursor;
        self.view = view;
        self.recompute_visible();
        self.cursor = self.view_cursor[view.idx()];
        self.clamp_cursor();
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

    /// Set or clear the active project filter. `None` removes it.
    pub fn set_project_filter(&mut self, project: Option<String>) {
        self.filter.project = project;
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

    /// Drop every filter component (project + context + search).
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

    /// Handle a store reconcile that reloaded the file from disk: reset
    /// transient input state and refresh the view, matching the old
    /// `apply_external_state` behavior.
    pub(crate) fn on_reload(&mut self) {
        self.selection.clear();
        self.selection.exit_edit();
        self.recompute_visible();
        self.clamp_cursor();
        self.flash("file changed on disk — reloaded");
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
        let mut ai_started = 0usize;
        let mut ai_error = None;
        if report.merged > 0 {
            let first = self.store.tasks().len().saturating_sub(report.merged);
            for abs in first..self.store.tasks().len() {
                match self.start_ai_project_for(abs) {
                    Ok(true) => ai_started += 1,
                    Ok(false) => {}
                    Err(error) if ai_error.is_none() => ai_error = Some(error),
                    Err(_) => {}
                }
            }
            self.recompute_visible();
            self.clamp_cursor();
        }
        if let Some(err) = report.error {
            self.flash(err);
        } else if report.merged > 0 {
            if report.skipped > 0 {
                self.flash(format!(
                    "merged {} from inbox ({} skipped){}",
                    report.merged,
                    report.skipped,
                    if ai_started > 0 {
                        "; AI categorizing"
                    } else {
                        ""
                    }
                ));
            } else {
                self.flash(format!(
                    "merged {} from inbox{}",
                    report.merged,
                    if ai_started > 0 {
                        "; AI categorizing"
                    } else {
                        ""
                    }
                ));
            }
        } else if report.skipped > 0 {
            self.flash(format!(
                "inbox: {} unparseable, nothing merged",
                report.skipped
            ));
        }
        if let Some(error) = ai_error {
            self.flash(error);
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
