#![warn(clippy::unwrap_used)]

use std::io;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;

use std::io::Write;

use tuxedo::action::Action;
use tuxedo::app::{AddOutcome, App, CalendarTarget, ContextGroup, Mode, OverlayKind};
use tuxedo::cli;
use tuxedo::config::Config;
use tuxedo::config_watcher;
use tuxedo::keybinds::{KeyBindings, ResolvedKey};
use tuxedo::theme;
use tuxedo::ui::hyperlinks;
use tuxedo::{clipboard, todo, ui, update};

const EVENT_POLL: Duration = Duration::from_millis(250);
const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(450);

fn main() -> Result<()> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    // A recognized subcommand (possibly preceded by `-f`/`--json`) runs the
    // one-shot CLI and exits; otherwise we fall through to the TUI.
    if let Some(code) = tuxedo::cmd::run(&argv)? {
        std::process::exit(code);
    }
    let arg = argv.first().cloned();
    // `start_mode` is `Welcome` only on a true first run (no target and no
    // ./todo.txt); every other entry opens straight into Normal.
    let (path, personal_path, start_mode) = match arg.as_deref() {
        Some("--help") | Some("-h") => {
            print_usage();
            return Ok(());
        }
        Some("--version") | Some("-V") => {
            println!("tuxedo {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("update") => {
            update::run()?;
            return Ok(());
        }
        Some("--sample") => (cli::sample_path()?, None, Mode::Normal),
        Some(s) if s.starts_with('-') => {
            eprintln!("tuxedo: unknown option: {s}");
            eprintln!("try `tuxedo --help`");
            std::process::exit(2);
        }
        _ => {
            if argv.len() > 2 {
                eprintln!("tuxedo: expected at most TODO_FILE and PERSONAL_TODO_FILE");
                eprintln!("try `tuxedo --help`");
                std::process::exit(2);
            }
            let personal_path = argv
                .get(1)
                .cloned()
                .map(std::path::PathBuf::from)
                .map(cli::ensure_file)
                .transpose()?;
            match cli::resolve_target(arg)? {
                cli::Target::File(p) => (p, personal_path, Mode::Normal),
                // Open into the welcome prompt backed by an as-yet-uncreated
                // ./todo.txt; `handle_welcome` materializes the file the user picks.
                cli::Target::FirstRun => (
                    std::path::PathBuf::from("todo.txt"),
                    personal_path,
                    Mode::Welcome,
                ),
            }
        }
    };
    if let Some(personal_path) = &personal_path
        && std::fs::canonicalize(&path)? == std::fs::canonicalize(personal_path)?
    {
        return Err(anyhow::anyhow!(
            "TODO_FILE and PERSONAL_TODO_FILE must be different files"
        ));
    }
    // A freshly-created file is empty; otherwise read it. We accept NotFound
    // (race with deletion between resolve_path and now) as "empty file" but
    // refuse to silently swallow other IO errors — an unreadable or non-UTF-8
    // file would otherwise present as an empty editor that, on first save,
    // overwrites the user's data.
    let body = read_task_file(&path)?;
    let personal_body = personal_path.as_deref().map(read_task_file).transpose()?;
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let cfg = Config::load();
    let keybinds = KeyBindings::load();
    // Load user-supplied themes before constructing App, so the theme named
    // in cfg can resolve to a custom theme on the first `Prefs::from_config`.
    let theme_warnings = match theme::themes_dir() {
        Some(dir) => {
            let (user_themes, warnings) = theme::load_user_themes(&dir);
            theme::init(user_themes);
            warnings
        }
        None => {
            theme::init(Vec::new());
            Vec::new()
        }
    };
    let mut app_state = match (personal_path, personal_body) {
        (Some(personal_path), Some(personal_body)) => {
            App::new_with_personal(path.clone(), personal_path, body, personal_body, today, cfg)
        }
        _ => App::new(path.clone(), body, today, cfg),
    };
    app_state
        .ensure_personal_partition()
        .context("separating @Personal tasks into the personal todo file")?;
    apply_tui_startup_defaults(&mut app_state);
    app_state.config_path = Config::path();
    app_state.mode = start_mode;
    let config_rx = app_state
        .config_path
        .as_ref()
        .and_then(|path| config_watcher::spawn(path.clone()));
    // Surface theme-load problems on the first frame. Flash is single-line,
    // so collapse multiple warnings to a count and let the user investigate
    // their themes directory.
    match theme_warnings.len() {
        0 => {}
        1 => app_state.flash(theme_warnings.into_iter().next().expect("len==1")),
        n => app_state.flash(format!(
            "{n} theme(s) skipped — check ~/.config/tuxedo/themes/"
        )),
    }
    if std::env::var_os("TUXEDO_NO_UPDATE_CHECK").is_none() {
        app_state.set_update_check(update::spawn_check());
    }
    app_state.ensure_gcal_today_loaded();

    let terminal = ratatui::init();
    // Give the window/tab a consistent `tuxedo <path>` title across terminals
    // and operating systems, shortening long paths to fit a fixed budget.
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let title = ui::title::terminal_title(&path, home.as_deref(), ui::title::DEFAULT_BUDGET);
    let _ = crossterm::execute!(io::stdout(), crossterm::terminal::SetTitle(title));
    if apply_terminal_mouse_capture(true).is_err() {
        app_state.flash("mouse capture unavailable");
    }
    let result = run(terminal, &mut app_state, &keybinds, config_rx);
    let _ = apply_terminal_mouse_capture(false);
    ratatui::restore();
    // Clear the title on exit so the shell retitles on its next prompt rather
    // than leaving `tuxedo …` behind.
    let _ = crossterm::execute!(io::stdout(), crossterm::terminal::SetTitle(""));
    // Print the file path *after* restoring the terminal so the message
    // survives in the user's scrollback rather than being eaten by the
    // alt-screen. Read it back from the app: the welcome prompt may have
    // rebound to the sample. Skip the line if the user quit the welcome
    // prompt without choosing — no file was opened.
    if app_state.mode != Mode::Welcome {
        eprintln!("tuxedo: {}", app_state.file_path.display());
    }
    result
}

fn apply_tui_startup_defaults(app: &mut App) {
    app.set_context_group_filter(Some(ContextGroup::PaulPersonal));
}

fn apply_terminal_mouse_capture(enabled: bool) -> io::Result<()> {
    if enabled {
        crossterm::execute!(io::stdout(), EnableMouseCapture)?;
    } else {
        crossterm::execute!(io::stdout(), DisableMouseCapture)?;
    }
    Ok(())
}

fn print_usage() {
    println!("usage: tuxedo [TODO_FILE [PERSONAL_TODO_FILE]]  launch the TUI");
    println!("       tuxedo <command> [args]       run a one-shot command");
    println!("       tuxedo update");
    println!();
    println!("Without FILE or a command, opens ./todo.txt if present; otherwise");
    println!("prompts to create ./todo.txt here or open a sample todo.txt, in");
    println!("the interactive TUI.");
    println!();
    println!("Inside the TUI, press `s` to open a phone-friendly task");
    println!("workspace on your LAN and show a QR code for it.");
    println!();
    println!("Commands (task numbers are 1-based file lines, as shown by `list`):");
    println!("  add, a TEXT...            add a task (natural-language dates supported)");
    println!("  subtask N TEXT...         add a nested task beneath task N");
    println!("  indent N                  make task N a child of its previous sibling");
    println!("  outdent N                 move task N one level toward the root");
    println!("  append, app N TEXT...     append text to task N");
    println!("  prepend, prep N TEXT...   prepend text to task N");
    println!("  replace N TEXT...         replace task N");
    println!("  pri, p N PRIORITY         set priority 1-9 or A-Z on task N");
    println!("  depri, dp N...            remove priority from task N");
    println!("  done, do N...             mark task N complete");
    println!("  del, rm N [TERM]          delete task N (prompts; -f to force), or remove TERM");
    println!("  list, ls [TERM...]        list tasks (TERM: @context or text)");
    println!("  listpri, lsp [PRIORITY]   list prioritized tasks");
    println!("  listcon, lsc              list @contexts");
    println!("  site sync                 generate/push the static tasks website");
    println!("  update                    print instructions for upgrading tuxedo");
    println!();
    println!("Options:");
    println!("  -f, --force      skip confirmation prompts (e.g. for del)");
    println!("      --json       machine-readable output for the commands above");
    println!("  -h, --help       show this message and exit");
    println!("  -V, --version    print version and exit");
    println!("      --sample     open the sample todo.txt in the TUI");
    println!();
    println!("Environment:");
    println!("  TODO_DIR     directory holding todo.txt");
    println!("  TODO_FILE    path to the todo file (default $TODO_DIR/todo.txt)");
}

fn read_task_file(path: &std::path::Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(body) => Ok(body),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClickTarget {
    Task(usize),
    EditDue(usize),
}

#[derive(Default)]
struct ClickTracker {
    last: Option<(ClickTarget, Instant)>,
}

impl ClickTracker {
    fn register(&mut self, target: ClickTarget, now: Instant) -> bool {
        let double = self.last.is_some_and(|(last, at)| {
            last == target && now.saturating_duration_since(at) <= DOUBLE_CLICK_WINDOW
        });
        self.last = if double { None } else { Some((target, now)) };
        double
    }

    fn clear(&mut self) {
        self.last = None;
    }
}

fn run(
    mut terminal: DefaultTerminal,
    app: &mut App,
    keybinds: &KeyBindings,
    config_rx: Option<mpsc::Receiver<()>>,
) -> Result<()> {
    let mut dirty = true;
    let mut clicks = ClickTracker::default();
    while !app.should_quit {
        // Pick up midnight rollover so threshold-hidden tasks reveal
        // themselves without requiring an app restart.
        if app.refresh_today(chrono::Local::now().format("%Y-%m-%d").to_string()) {
            dirty = true;
        }
        // Pick up the update-check result so the status-bar indicator can
        // appear without waiting for a keystroke.
        if app.poll_update_check() {
            dirty = true;
        }
        if app.poll_task_commands() {
            dirty = true;
        }
        if poll_config_reload(app, &config_rx) {
            dirty = true;
        }
        // Pick up explicit Google Calendar sync completion. The sync itself
        // runs off-thread so pressing `C` can paint a progress indicator
        // immediately instead of freezing until Google replies.
        if app.poll_gcal_sync() {
            dirty = true;
        }
        if app.poll_gcal_today_refresh() {
            dirty = true;
        }
        if app.poll_gcal_clock() {
            dirty = true;
        }
        if app.poll_site_sync() {
            dirty = true;
        }
        if dirty {
            // Extract URL runs from the completed frame before the borrow on
            // terminal ends, then write the OSC 8 overlay directly to the
            // backend writer. Doing this here (rather than inside `ui::draw`)
            // keeps cell symbols byte-identical to a plain render, so
            // ratatui's diff width calculation doesn't skip cells past the
            // URL — see `ui::hyperlinks` for the full explanation.
            let runs = {
                let frame = terminal.draw(|f| ui::draw(f, app))?;
                hyperlinks::collect(frame.buffer)
            };
            if !runs.is_empty() {
                let backend = terminal.backend_mut();
                hyperlinks::emit_overlay(backend, &runs)?;
                backend.flush()?;
            }
            dirty = false;
        }
        let timeout = next_timeout(app);
        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    handle_key(app, key, keybinds);
                    dirty = true;
                }
                Event::Mouse(mouse) => {
                    let size = terminal.size()?;
                    let area = Rect {
                        x: 0,
                        y: 0,
                        width: size.width,
                        height: size.height,
                    };
                    if handle_mouse(app, mouse, area, &mut clicks, Instant::now()) {
                        dirty = true;
                    }
                }
                // A terminal resize must trigger an immediate redraw;
                // otherwise the screen stays stale until the next keystroke.
                Event::Resize(_, _) => {
                    dirty = true;
                }
                _ => {}
            }
        } else if !app.check_external_changes() {
            // Idle tick — file changed under us; reload was performed.
            dirty = true;
        }
        if app.flash_should_clear() {
            app.clear_flash();
            dirty = true;
        }
        if app.chord.should_clear() {
            app.chord.clear();
            dirty = true;
        }
    }
    Ok(())
}

fn poll_config_reload(app: &mut App, rx: &Option<mpsc::Receiver<()>>) -> bool {
    let Some(rx) = rx else {
        return false;
    };
    match rx.try_recv() {
        Ok(()) => {}
        Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => return false,
    }
    let Some(path) = app.config_path.clone() else {
        return false;
    };
    match Config::load_strict(&path) {
        Ok(config) => {
            app.reload_config(config);
            app.flash("config reloaded");
        }
        Err(error) => app.flash(format!("config reload failed: {error}")),
    }
    true
}

fn next_timeout(app: &App) -> Duration {
    let earliest = match (app.flash_deadline(), app.chord.deadline()) {
        (Some(f), Some(c)) => Some(f.min(c)),
        (a, b) => a.or(b),
    };
    match earliest {
        Some(deadline) => deadline
            .saturating_duration_since(Instant::now())
            .min(EVENT_POLL),
        None => EVENT_POLL,
    }
}

fn handle_key(app: &mut App, key: KeyEvent, keybinds: &KeyBindings) {
    // Detect external edits before processing the key. On detection the
    // file is reloaded, the keystroke is consumed (re-press to act on the
    // new state), and the per-mutator checks become no-ops downstream.
    if !app.check_external_changes() {
        return;
    }
    if app.pending_nest_source().is_some() {
        handle_pending_nest_key(app, key);
        return;
    }
    match app.mode {
        Mode::Insert => handle_insert(app, key),
        Mode::Search => handle_search(app, key),
        Mode::Help => handle_help(app, key),
        Mode::Settings => handle_settings(app, key),
        Mode::PromptContext | Mode::PromptSaveFilter => handle_prompt(app, key),
        Mode::PickContext | Mode::PickSavedFilter => handle_pick(app, key),
        Mode::PickTheme => handle_pick_theme(app, key),
        Mode::CommandPalette => handle_command_palette(app, key),
        Mode::Share => handle_share(app, key),
        Mode::Welcome => handle_welcome(app, key),
        Mode::Normal | Mode::Visual => handle_normal(app, key, keybinds),
    }
}

fn handle_pending_nest_key(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            let len = app.visible_indices().len();
            if len > 0 {
                app.cursor = (app.cursor + 1).min(len - 1);
            }
        }
        KeyCode::Char('k') | KeyCode::Up => app.cursor = app.cursor.saturating_sub(1),
        KeyCode::Enter => {
            if let Some(parent_abs) = app.cur_abs() {
                app.nest_pending_under(parent_abs);
            }
        }
        KeyCode::Esc => app.cancel_pending_nest(),
        _ => {}
    }
}

fn handle_mouse(
    app: &mut App,
    mouse: MouseEvent,
    screen: Rect,
    clicks: &mut ClickTracker,
    now: Instant,
) -> bool {
    let actionable = matches!(
        mouse.kind,
        MouseEventKind::Down(MouseButton::Left)
            | MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
    );
    if !actionable {
        return false;
    }

    if !app.check_external_changes() {
        return true;
    }

    if app.pending_nest_source().is_some() {
        clicks.clear();
        return match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(parent_abs) = clicked_task_abs(app, mouse.column, mouse.row, screen) {
                    app.nest_pending_under(parent_abs);
                    true
                } else {
                    false
                }
            }
            MouseEventKind::ScrollUp => handle_scroll(app, false),
            MouseEventKind::ScrollDown => handle_scroll(app, true),
            _ => false,
        };
    }

    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            let target = clicked_task_abs(app, mouse.column, mouse.row, screen)
                .map(ClickTarget::Task)
                .or_else(|| {
                    clicked_edit_due_token(app, mouse.column, mouse.row, screen)
                        .map(ClickTarget::EditDue)
                });
            let changed = handle_click(app, mouse.column, mouse.row, screen);
            if let Some(target) = target {
                if clicks.register(target, now) {
                    match target {
                        ClickTarget::Task(_) if app.mode != Mode::Visual => {
                            apply_action(app, Action::BeginEdit);
                            return true;
                        }
                        ClickTarget::EditDue(_) if app.mode == Mode::Insert => {
                            app.open_calendar(CalendarTarget::Due);
                            return true;
                        }
                        _ => {}
                    }
                }
            } else {
                clicks.clear();
            }
            changed
        }
        MouseEventKind::ScrollUp => {
            clicks.clear();
            handle_scroll(app, false)
        }
        MouseEventKind::ScrollDown => {
            clicks.clear();
            handle_scroll(app, true)
        }
        _ => false,
    }
}

fn clicked_task_abs(app: &App, x: u16, y: u16, screen: Rect) -> Option<usize> {
    if !matches!(app.mode, Mode::Normal | Mode::Visual | Mode::Search) {
        return None;
    }
    let areas = ui::frame_areas(screen, app);
    if !ui::contains(areas.center, x, y) {
        return None;
    }
    let cursor = ui::list::hit_cursor(areas.center, app, x, y)?;
    app.visible_indices().get(cursor).copied()
}

fn clicked_edit_due_token(app: &App, x: u16, y: u16, screen: Rect) -> Option<usize> {
    if app.mode != Mode::Insert || app.selection.editing().is_none() {
        return None;
    }
    let areas = ui::frame_areas(screen, app);
    let dlg = ui::insert_dialog_rect(screen, areas.center, app);
    ui::dialog::hit_edit_due_token(dlg, app, x, y)
}

fn handle_scroll(app: &mut App, down: bool) -> bool {
    match app.mode {
        Mode::CommandPalette => {
            app.command_palette.step(if down { 1 } else { -1 });
            true
        }
        Mode::PickTheme => {
            app.pick_theme_step(down);
            true
        }
        Mode::Insert => match app.draft.overlay().map(|o| o.kind()) {
            Some(OverlayKind::SlashMenu) => {
                app.slash_step(down);
                true
            }
            Some(OverlayKind::Calendar) => {
                app.calendar_move(0, if down { 1 } else { -1 });
                true
            }
            Some(OverlayKind::RecurrenceBuilder) => {
                app.recurrence_adjust(if down { 1 } else { -1 });
                true
            }
            Some(OverlayKind::PriorityChooser) => {
                app.priority_step(down);
                true
            }
            None if app.autocomplete_visible() => {
                app.autocomplete_step(down);
                true
            }
            _ => false,
        },
        Mode::PromptContext if app.autocomplete_visible() => {
            app.autocomplete_step(down);
            true
        }
        Mode::PickContext | Mode::PickSavedFilter => {
            app.pick_step(down);
            true
        }
        Mode::Search | Mode::Normal | Mode::Visual => {
            let len = app.visible_indices().len();
            if len == 0 {
                return false;
            }
            if down {
                app.cursor = (app.cursor + 3).min(len - 1);
            } else {
                app.cursor = app.cursor.saturating_sub(3);
            }
            true
        }
        _ => false,
    }
}

fn handle_click(app: &mut App, x: u16, y: u16, screen: Rect) -> bool {
    match app.mode {
        Mode::Welcome => handle_welcome_click(app, x, y, screen),
        Mode::Share => {
            app.mode = Mode::Normal;
            true
        }
        Mode::Help => {
            app.mode = Mode::Normal;
            true
        }
        Mode::Settings => handle_settings_click(app, x, y, screen),
        Mode::CommandPalette => handle_command_palette_click(app, x, y, screen),
        Mode::PickTheme => handle_theme_picker_click(app, x, y, screen),
        Mode::Insert => handle_insert_click(app, x, y, screen),
        Mode::PromptContext | Mode::PromptSaveFilter => handle_prompt_click(app, x, y, screen),
        Mode::Normal | Mode::Visual | Mode::PickContext | Mode::PickSavedFilter | Mode::Search => {
            handle_main_click(app, x, y, screen)
        }
    }
}

fn handle_main_click(app: &mut App, x: u16, y: u16, screen: Rect) -> bool {
    let areas = ui::frame_areas(screen, app);
    if let Some(left) = areas.left
        && let Some(hit) = ui::filters::hit_test(left, app, x, y)
    {
        apply_filter_hit(app, hit);
        return true;
    }

    if !ui::contains(areas.center, x, y) {
        return false;
    }
    let hit = ui::list::hit_cursor(areas.center, app, x, y);
    if let Some(cursor) = hit {
        app.cursor = cursor;
        app.clamp_cursor();
        // Clicking a search result means focus has moved from the search
        // field back to the task list. Keep the active query, but restore
        // normal task bindings so actions such as Tab work immediately.
        if app.mode == Mode::Search {
            app.mode = Mode::Normal;
            app.draft_clear();
        }
        if app.mode == Mode::Visual
            && let Some(abs) = app.cur_abs()
        {
            app.selection.toggle(abs);
        }
        return true;
    }
    false
}

fn apply_filter_hit(app: &mut App, hit: ui::filters::FilterHit) {
    match hit {
        ui::filters::FilterHit::Context(name) => {
            if app.filter().context.as_deref() == Some(name.as_str()) {
                app.set_context_filter(None);
            } else {
                app.set_context_filter(Some(name));
            }
            app.mode = Mode::Normal;
        }
        ui::filters::FilterHit::ContextGroup(group) => {
            if app.filter().context_group == Some(group) {
                app.set_context_group_filter(None);
            } else {
                app.set_context_group_filter(Some(group));
            }
            app.mode = Mode::Normal;
        }
        ui::filters::FilterHit::Saved { query, .. } => {
            if app.filter().search == query {
                app.clear_search();
            } else {
                app.set_search(query);
            }
            app.mode = Mode::Normal;
        }
    }
}

fn handle_settings_click(app: &mut App, x: u16, y: u16, screen: Rect) -> bool {
    let areas = ui::frame_areas(screen, app);
    let Some(hit) = ui::settings::hit_test(areas.body, x, y) else {
        app.mode = Mode::Normal;
        return true;
    };
    match hit {
        ui::settings::SettingsHit::Theme => apply_action(app, Action::OpenThemePicker),
        ui::settings::SettingsHit::Density => apply_action(app, Action::CycleDensity),
        ui::settings::SettingsHit::LineNumbers => apply_action(app, Action::ToggleLineNum),
        ui::settings::SettingsHit::StatusBar => {
            app.prefs.layout.status_bar = !app.prefs.layout.status_bar;
            app.save_prefs();
        }
        ui::settings::SettingsHit::FilterSidebar => apply_action(app, Action::ToggleLeftPane),
        ui::settings::SettingsHit::DetailSidebar => apply_action(app, Action::ToggleRightPane),
        ui::settings::SettingsHit::ShowDone => apply_action(app, Action::ToggleShowDone),
        ui::settings::SettingsHit::ShowFuture => apply_action(app, Action::ToggleShowFuture),
        ui::settings::SettingsHit::DefaultSort => apply_action(app, Action::CycleSort),
        ui::settings::SettingsHit::Help => app.mode = Mode::Help,
    }
    true
}

fn handle_command_palette_click(app: &mut App, x: u16, y: u16, screen: Rect) -> bool {
    let area = ui::palette_rect(screen);
    if let Some(idx) = ui::command_palette::hit_index(area, app, x, y) {
        app.command_palette.select(idx);
        accept_command_palette(app);
        return true;
    }
    if !ui::contains(area, x, y) {
        app.mode = app.command_palette.take_prior();
        return true;
    }
    false
}

fn handle_theme_picker_click(app: &mut App, x: u16, y: u16, screen: Rect) -> bool {
    let area = ui::palette_rect(screen);
    if let Some(idx) = ui::theme_picker::hit_index(area, x, y) {
        app.prefs.set_theme_idx(idx);
        app.pick_theme_accept();
        return true;
    }
    if !ui::contains(area, x, y) {
        app.pick_theme_cancel();
        return true;
    }
    false
}

fn handle_welcome_click(app: &mut App, x: u16, y: u16, screen: Rect) -> bool {
    let area = ui::welcome_rect(screen);
    let Some(choice) = ui::welcome::hit_choice(area, x, y) else {
        return false;
    };
    handle_welcome(
        app,
        KeyEvent::new(KeyCode::Char(choice), KeyModifiers::NONE),
    );
    true
}

fn handle_insert_click(app: &mut App, x: u16, y: u16, screen: Rect) -> bool {
    let areas = ui::frame_areas(screen, app);
    let dlg = ui::insert_dialog_rect(screen, areas.center, app);
    let Some(hit) = ui::dialog::hit_insert(dlg, screen, app, x, y) else {
        return false;
    };
    apply_dialog_hit(app, hit)
}

fn handle_prompt_click(app: &mut App, x: u16, y: u16, screen: Rect) -> bool {
    let dlg = ui::prompt_rect(screen);
    let Some(hit) = ui::dialog::hit_prompt(dlg, screen, app, x, y) else {
        return false;
    };
    apply_dialog_hit(app, hit)
}

fn apply_dialog_hit(app: &mut App, hit: ui::dialog::DialogHit) -> bool {
    match hit {
        ui::dialog::DialogHit::DraftCursor(byte) => {
            app.draft_move_to(byte);
        }
        ui::dialog::DialogHit::EditTaskCursor(byte) => {
            app.edit_task_move_to(byte);
        }
        ui::dialog::DialogHit::EditNotesCursor(byte) => {
            app.edit_notes_move_to(byte);
        }
        ui::dialog::DialogHit::AddAlreadyDone => app.toggle_add_already_done(),
        ui::dialog::DialogHit::Autocomplete(idx) => {
            app.autocomplete_select(idx);
            app.autocomplete_accept();
        }
        ui::dialog::DialogHit::Slash(idx) => {
            app.slash_select(idx);
            app.slash_accept();
        }
        ui::dialog::DialogHit::CalendarDay(date) => {
            app.calendar_focus(date);
            app.calendar_accept();
        }
        ui::dialog::DialogHit::CalendarPrevMonth => app.calendar_add_months(-1),
        ui::dialog::DialogHit::CalendarNextMonth => app.calendar_add_months(1),
        ui::dialog::DialogHit::CalendarToday => app.calendar_set_relative(0),
        ui::dialog::DialogHit::CalendarTomorrow => app.calendar_set_relative(1),
        ui::dialog::DialogHit::CalendarWeek => app.calendar_set_relative(7),
        ui::dialog::DialogHit::CalendarMonth => app.calendar_add_months(1),
        ui::dialog::DialogHit::CalendarClear => app.calendar_clear(),
        ui::dialog::DialogHit::RecurrenceField(field) => app.recurrence_focus_field(field),
        ui::dialog::DialogHit::RecurrenceUnit(unit) => app.recurrence_set_unit(unit),
        ui::dialog::DialogHit::RecurrenceStrict(strict) => app.recurrence_set_strict(strict),
        ui::dialog::DialogHit::RecurrenceAccept => app.recurrence_accept(),
        ui::dialog::DialogHit::RecurrenceCancel => app.recurrence_cancel(),
        ui::dialog::DialogHit::Priority(idx) => {
            app.priority_select(idx);
            app.priority_accept();
        }
    }
    true
}

/// First-run welcome prompt. `c` creates `./todo.txt` (the App's current
/// `file_path`) and edits it; `s` opens the bundled sample; `q`/`Esc` quits
/// without creating anything. Any other key is ignored so a stray press
/// doesn't silently pick an option.
fn handle_welcome(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Char('c') => match cli::ensure_file(app.file_path.clone()) {
            Ok(_) => app.mode = Mode::Normal,
            Err(e) => app.flash(format!("could not create {}: {e}", app.file_path.display())),
        },
        KeyCode::Char('s') => match cli::sample_path() {
            Ok(sample) => {
                let body = std::fs::read_to_string(&sample).unwrap_or_default();
                app.open_file(sample, body);
                app.mode = Mode::Normal;
            }
            Err(e) => app.flash(format!("could not open sample: {e}")),
        },
        KeyCode::Char('q') | KeyCode::Esc => app.should_quit = true,
        _ => {}
    }
}

/// Share overlay: any key dismisses, returning to Normal. The server
/// keeps running in the background; pressing `s` again re-shows the
/// same QR without rebinding.
fn handle_share(app: &mut App, _key: KeyEvent) {
    app.mode = Mode::Normal;
}

/// What the draft buffer changed (or didn't) in response to a key. Lets
/// callers like search distinguish a text edit (which must re-run the filter)
/// from a cursor move (which must not, otherwise navigating within the search
/// box would reset the visible-list cursor on every arrow press).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DraftEffect {
    Unhandled,
    CursorMoved,
    TextChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditAction {
    Insert(char),
    DeleteBackward,
    DeleteForward,
    DeleteWordBackward,
    DeleteWordForward,
    KillToStart,
    KillToEnd,
    MoveLeft,
    MoveRight,
    MoveHome,
    MoveEnd,
    MoveWordForward,
    MoveWordBackward,
}

impl EditAction {
    fn apply(self, app: &mut App) -> DraftEffect {
        match self {
            EditAction::Insert(c) => {
                app.input_insert_char(c);
                DraftEffect::TextChanged
            }
            EditAction::DeleteBackward => {
                app.input_backspace();
                DraftEffect::TextChanged
            }
            EditAction::DeleteForward => {
                app.input_delete_forward();
                DraftEffect::TextChanged
            }
            EditAction::DeleteWordBackward => {
                app.input_delete_word_backward();
                DraftEffect::TextChanged
            }
            EditAction::DeleteWordForward => {
                app.input_delete_word_forward();
                DraftEffect::TextChanged
            }
            EditAction::KillToStart => {
                app.input_kill_to_start();
                DraftEffect::TextChanged
            }
            EditAction::KillToEnd => {
                app.input_kill_to_end();
                DraftEffect::TextChanged
            }
            EditAction::MoveLeft => {
                app.input_left();
                DraftEffect::CursorMoved
            }
            EditAction::MoveRight => {
                app.input_right();
                DraftEffect::CursorMoved
            }
            EditAction::MoveHome => {
                app.input_home();
                DraftEffect::CursorMoved
            }
            EditAction::MoveEnd => {
                app.input_end();
                DraftEffect::CursorMoved
            }
            EditAction::MoveWordForward => {
                app.input_word_forward();
                DraftEffect::CursorMoved
            }
            EditAction::MoveWordBackward => {
                app.input_word_backward();
                DraftEffect::CursorMoved
            }
        }
    }
}

/// Resolve readline-style editing chords before printable characters so
/// Ctrl-H deletes instead of inserting `h`. Ctrl+Alt is left printable for
/// AltGr layouts.
fn resolve_edit_key(key: KeyEvent) -> Option<EditAction> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);

    if ctrl && !alt {
        return match key.code {
            KeyCode::Char('a') => Some(EditAction::MoveHome),
            KeyCode::Char('e') => Some(EditAction::MoveEnd),
            KeyCode::Char('b') => Some(EditAction::MoveLeft),
            KeyCode::Char('f') => Some(EditAction::MoveRight),
            KeyCode::Char('h') => Some(EditAction::DeleteBackward),
            KeyCode::Char('d') => Some(EditAction::DeleteForward),
            KeyCode::Char('w') | KeyCode::Backspace => Some(EditAction::DeleteWordBackward),
            KeyCode::Char('u') => Some(EditAction::KillToStart),
            KeyCode::Char('k') => Some(EditAction::KillToEnd),
            _ => None,
        };
    }
    if alt && !ctrl {
        return match key.code {
            KeyCode::Char('b') => Some(EditAction::MoveWordBackward),
            KeyCode::Char('f') => Some(EditAction::MoveWordForward),
            KeyCode::Char('d') => Some(EditAction::DeleteWordForward),
            KeyCode::Backspace => Some(EditAction::DeleteWordBackward),
            _ => None,
        };
    }
    match key.code {
        KeyCode::Backspace => Some(EditAction::DeleteBackward),
        KeyCode::Delete => Some(EditAction::DeleteForward),
        KeyCode::Left => Some(EditAction::MoveLeft),
        KeyCode::Right => Some(EditAction::MoveRight),
        KeyCode::Home => Some(EditAction::MoveHome),
        KeyCode::End => Some(EditAction::MoveEnd),
        KeyCode::Char(c) => Some(EditAction::Insert(c)),
        _ => None,
    }
}

fn apply_to_draft(app: &mut App, key: KeyEvent) -> DraftEffect {
    match resolve_edit_key(key) {
        Some(action) => action.apply(app),
        None => DraftEffect::Unhandled,
    }
}

fn handle_insert(app: &mut App, key: KeyEvent) {
    // Metadata-picker overlays take precedence. Non-slash overlays fully
    // consume keys until accepted or cancelled; the slash menu intercepts
    // only its navigation keys and lets text editing flow through so the
    // filter text in the buffer keeps growing as the user types.
    let overlay = app.draft.overlay().map(|o| o.kind());
    match overlay {
        Some(OverlayKind::Calendar) => {
            handle_insert_calendar(app, key);
            return;
        }
        Some(OverlayKind::RecurrenceBuilder) => {
            if app.recurrence_builder_auto_triggered() {
                if handle_insert_rec_builder_auto(app, key) {
                    return;
                }
            } else {
                handle_insert_rec_builder(app, key);
                return;
            }
        }
        Some(OverlayKind::PriorityChooser) => {
            handle_insert_priority(app, key);
            return;
        }
        Some(OverlayKind::SlashMenu) => {
            if handle_insert_slash_menu(app, key) {
                return;
            }
            // Fall through — let the key flow into the editor so filter chars
            // can be typed/erased. We re-check the overlay invariants after.
            apply_to_draft(app, key);
            // Backspacing past the `/` closes the menu; typing more chars
            // just narrows the filter.
            app.slash_menu_revalidate();
            return;
        }
        None => {}
    }

    // The direct editor has Task and Notes fields. Tab moves between them and
    // Enter saves from either one. Notes deliberately bypass todo.txt
    // metadata completion so ordinary prose stays ordinary prose.
    let editing = app.selection.editing().is_some();
    if editing {
        match key.code {
            KeyCode::Tab => {
                app.edit_step_field(false);
                return;
            }
            KeyCode::BackTab => {
                app.edit_step_field(true);
                return;
            }
            KeyCode::Esc => {
                app.mode = Mode::Normal;
                app.finish_task_edit();
                app.cancel_task_draft();
                return;
            }
            KeyCode::Enter => {
                app.save_edit();
                app.mode = Mode::Normal;
                app.cancel_task_draft();
                app.finish_task_edit();
                return;
            }
            _ if app.edit_field() == tuxedo::app::EditField::Notes => {
                apply_to_draft(app, key);
                return;
            }
            _ => {}
        }
    }

    // Tab accepts autocomplete while adding a new task.
    if app.autocomplete_visible() {
        match key.code {
            KeyCode::Tab => {
                app.autocomplete_accept();
                app.draft.suppress_autocomplete();
                return;
            }
            _ => {
                if handle_autocomplete_keys(app, key) {
                    return;
                }
            }
        }
    }

    // New-task capture adds a third focusable control. Enter saves from Task
    // or Notes, while Enter/Space on Already done toggles the checkbox without
    // accidentally submitting the form.
    if !editing {
        match key.code {
            KeyCode::Tab => {
                app.edit_step_field(false);
                return;
            }
            KeyCode::BackTab => {
                app.edit_step_field(true);
                return;
            }
            KeyCode::Enter | KeyCode::Char(' ')
                if app.edit_field() == tuxedo::app::EditField::AlreadyDone =>
            {
                app.toggle_add_already_done();
                return;
            }
            KeyCode::Enter | KeyCode::Esc => {}
            _ if app.edit_field() == tuxedo::app::EditField::Notes => {
                apply_to_draft(app, key);
                return;
            }
            _ if app.edit_field() == tuxedo::app::EditField::AlreadyDone => return,
            _ => {}
        }
    }

    match key.code {
        KeyCode::Esc => {
            app.mode = Mode::Normal;
            app.cancel_task_draft();
            app.selection.exit_edit();
        }
        KeyCode::Enter => {
            let outcome = if editing {
                app.save_edit();
                AddOutcome::Saved
            } else {
                app.add_from_draft()
            };
            // `Parsed` means the NL parser rewrote the draft into canonical
            // todo.txt and is asking the user to confirm — stay in Insert so
            // they can review/edit before a second Enter saves.
            if !matches!(outcome, AddOutcome::Parsed) {
                app.mode = Mode::Normal;
                app.cancel_task_draft();
                app.finish_task_edit();
            }
        }
        _ => {
            let before = app.draft.text().len();
            let effect = apply_to_draft(app, key);
            // `/` opens the slash menu; `:` after a recognised key
            // (`due` / `t` / `rec`) opens the matching picker directly. Both
            // detections run post-insert so they inspect what actually
            // landed in the buffer.
            if effect == DraftEffect::TextChanged && app.draft.text().len() > before {
                match key.code {
                    KeyCode::Char('/') => app.maybe_open_slash_menu(),
                    KeyCode::Char(':') => app.maybe_open_kv_overlay(),
                    _ => {}
                }
            }
            if app.recurrence_builder_auto_triggered() {
                app.recurrence_builder_revalidate();
            }
        }
    }
}

/// Slash-menu key handler. Returns `true` when the key was consumed by the
/// menu (navigation, accept, dismiss); `false` when the key should fall
/// through to text editing so filter chars are typed into the buffer.
fn handle_insert_slash_menu(app: &mut App, key: KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Up => {
            app.slash_step(false);
            true
        }
        KeyCode::Down => {
            app.slash_step(true);
            true
        }
        KeyCode::Char('n') if ctrl => {
            app.slash_step(true);
            true
        }
        KeyCode::Char('p') if ctrl => {
            app.slash_step(false);
            true
        }
        KeyCode::Tab | KeyCode::Enter => {
            app.slash_accept();
            true
        }
        KeyCode::Esc => {
            app.slash_cancel();
            true
        }
        _ => false,
    }
}

fn handle_insert_calendar(app: &mut App, key: KeyEvent) {
    // A calendar auto-opened by typing `due:` / `t:` also accepts a literal
    // ISO date. The focused day follows once the typed value is valid.
    if app.calendar_state().is_some_and(|s| s.anchor.is_some()) {
        let is_date_char = matches!(key.code, KeyCode::Char(c) if c.is_ascii_digit() || c == '-');
        if is_date_char || matches!(key.code, KeyCode::Backspace) {
            apply_to_draft(app, key);
            app.calendar_sync_from_draft();
            return;
        }
    }
    match key.code {
        KeyCode::Char('h') | KeyCode::Left => app.calendar_move(-1, 0),
        KeyCode::Char('l') | KeyCode::Right => app.calendar_move(1, 0),
        KeyCode::Char('k') | KeyCode::Up => app.calendar_move(0, -1),
        KeyCode::Char('j') | KeyCode::Down => app.calendar_move(0, 1),
        KeyCode::Char('t') => app.calendar_set_relative(0),
        KeyCode::Char('T') => app.calendar_set_relative(1),
        KeyCode::Char('w') => app.calendar_set_relative(7),
        KeyCode::Char('m') => app.calendar_add_months(1),
        KeyCode::Char('M') => app.calendar_add_months(-1),
        KeyCode::Char('x') => app.calendar_clear(),
        KeyCode::Enter => app.calendar_accept(),
        KeyCode::Esc => app.calendar_cancel(),
        _ => {}
    }
}

fn handle_insert_rec_builder(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Char('h') | KeyCode::Left => app.recurrence_focus(-1),
        KeyCode::Char('l') | KeyCode::Right => app.recurrence_focus(1),
        KeyCode::Char('j') | KeyCode::Down => app.recurrence_focus(1),
        KeyCode::Char('k') | KeyCode::Up => app.recurrence_focus(-1),
        // `=` is the unshifted `+` on US keyboards — accept both so users
        // don't have to chord Shift to bump the interval.
        KeyCode::Char('+') | KeyCode::Char('=') => app.recurrence_adjust(1),
        KeyCode::Char('-') | KeyCode::Char('_') => app.recurrence_adjust(-1),
        KeyCode::Enter => app.recurrence_accept(),
        KeyCode::Esc => app.recurrence_cancel(),
        _ => {}
    }
}

fn handle_insert_rec_builder_auto(app: &mut App, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Up => {
            app.recurrence_focus(-1);
            true
        }
        KeyCode::Down => {
            app.recurrence_focus(1);
            true
        }
        KeyCode::Enter if !app.recurrence_anchor_has_value() => {
            app.recurrence_accept();
            true
        }
        KeyCode::Enter => {
            app.recurrence_cancel();
            false
        }
        KeyCode::Esc => {
            app.recurrence_cancel();
            true
        }
        _ => false,
    }
}

fn handle_insert_priority(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => app.priority_step(true),
        KeyCode::Char('k') | KeyCode::Up => app.priority_step(false),
        KeyCode::Enter => app.priority_accept(),
        KeyCode::Esc => app.priority_cancel(),
        _ => {}
    }
}

fn handle_search(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => {
            app.mode = Mode::Normal;
            app.draft_clear();
            app.clear_search();
        }
        KeyCode::Enter => {
            app.mode = Mode::Normal;
            app.cursor = 0;
        }
        _ => {
            if apply_to_draft(app, key) == DraftEffect::TextChanged {
                app.set_search(app.draft.text().to_string());
            }
        }
    }
}

fn handle_help(app: &mut App, key: KeyEvent) {
    if matches!(
        key.code,
        KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q')
    ) {
        app.mode = Mode::Normal;
    }
}

fn handle_settings(app: &mut App, key: KeyEvent) {
    if matches!(
        key.code,
        KeyCode::Esc | KeyCode::Char(',') | KeyCode::Char('q')
    ) {
        app.mode = Mode::Normal;
    }
}

fn handle_pick(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => app.pick_step(true),
        KeyCode::Char('k') | KeyCode::Up => app.pick_step(false),
        KeyCode::Enter => app.pick_accept(),
        KeyCode::Esc => app.pick_cancel(),
        _ => {}
    }
}

fn handle_pick_theme(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => app.pick_theme_step(true),
        KeyCode::Char('k') | KeyCode::Up => app.pick_theme_step(false),
        KeyCode::Enter => app.pick_theme_accept(),
        KeyCode::Esc => app.pick_theme_cancel(),
        _ => {}
    }
}

fn handle_command_palette(app: &mut App, key: KeyEvent) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    // List navigation. Plain j/k must type into the search box — the user
    // might be searching for "jump" — so navigation goes via arrows or
    // Ctrl-N/Ctrl-P (matches the autocomplete popup in handle_insert).
    match key.code {
        KeyCode::Esc => {
            app.mode = app.command_palette.take_prior();
            app.draft_clear();
            return;
        }
        KeyCode::Enter => {
            accept_command_palette(app);
            return;
        }
        KeyCode::Down => {
            app.command_palette.step(1);
            return;
        }
        KeyCode::Up => {
            app.command_palette.step(-1);
            return;
        }
        KeyCode::Char('n') if ctrl => {
            app.command_palette.step(1);
            return;
        }
        KeyCode::Char('p') if ctrl => {
            app.command_palette.step(-1);
            return;
        }
        _ => {}
    }
    if apply_to_draft(app, key) == DraftEffect::TextChanged {
        // `refresh` resets the cursor when the needle actually changes; a
        // same-needle call (e.g. typed-and-deleted character) is a no-op.
        app.command_palette.refresh(app.draft.text());
    }
}

fn accept_command_palette(app: &mut App) {
    let chosen = app.command_palette.current_action();
    // Restore the prior mode (Normal or Visual) *before* dispatching
    // so visual-aware actions (ToggleComplete, Delete, ToggleSelected)
    // see the selection. The dispatched action may then set its own
    // mode (BeginAdd -> Insert, etc.); we don't stomp it after.
    app.mode = app.command_palette.take_prior();
    app.draft_clear();
    if let Some(action) = chosen {
        apply_action(app, action);
    }
}

fn handle_autocomplete_keys(app: &mut App, key: KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Up => {
            app.autocomplete_step(false);
            true
        }
        KeyCode::Down => {
            app.autocomplete_step(true);
            true
        }
        KeyCode::Char('n') if ctrl => {
            app.autocomplete_step(true);
            true
        }
        KeyCode::Char('p') if ctrl => {
            app.autocomplete_step(false);
            true
        }
        _ => false,
    }
}

fn handle_prompt(app: &mut App, key: KeyEvent) {
    if app.autocomplete_visible() {
        match key.code {
            KeyCode::Tab => {
                app.autocomplete_accept();
                return;
            }
            _ => {
                if handle_autocomplete_keys(app, key) {
                    return;
                }
            }
        }
    }

    match key.code {
        KeyCode::Esc => {
            app.mode = Mode::Normal;
            app.draft_clear();
        }
        KeyCode::Enter => {
            let prev_mode = app.mode;
            let value = app.draft.text().to_string();
            app.draft_clear();
            app.mode = Mode::Normal;
            match prev_mode {
                Mode::PromptContext => app.toggle_context_on_current(&value),
                Mode::PromptSaveFilter => app.save_current_filter_as(&value),
                _ => {}
            }
        }
        _ => {
            apply_to_draft(app, key);
        }
    }
}

// `Action` lives in `tuxedo::action` (see `src/action.rs`). Keeping it in the
// library lets the command palette enumerate every variant without pulling
// main.rs into the dependency graph.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NormalCommand {
    Action(Action),
}

/// Map a single keystroke to a normal-mode command. Returns `None` when the
/// keystroke is the *first* press of a chord (for example, `d` of `dd`) or unknown —
/// in both cases there is no immediate behavior to apply.
///
/// Mutates the chord state because chord progress is part of interpreting
/// the key, not a separate concern.
fn resolve_normal_key(
    app: &mut App,
    key: KeyEvent,
    keybinds: &KeyBindings,
) -> Option<NormalCommand> {
    match keybinds.resolve_normal(key, &mut app.chord) {
        Some(ResolvedKey::Action(action)) => return Some(NormalCommand::Action(action)),
        Some(ResolvedKey::Pending) => return None,
        None => {}
    }

    // The default surface is deliberately compact. Everything else remains
    // available from `:` or an explicit user key binding.
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return None;
    }
    Some(match key.code {
        KeyCode::Char('q') => NormalCommand::Action(Action::Quit),
        KeyCode::Char('j') | KeyCode::Down => NormalCommand::Action(Action::CursorDown),
        KeyCode::Char('k') | KeyCode::Up => NormalCommand::Action(Action::CursorUp),
        KeyCode::Char('n') => NormalCommand::Action(Action::BeginAdd),
        KeyCode::Char('N') => NormalCommand::Action(Action::BeginSubtask),
        KeyCode::Enter => NormalCommand::Action(Action::BeginEdit),
        KeyCode::Tab => NormalCommand::Action(Action::IndentTask),
        KeyCode::BackTab => NormalCommand::Action(Action::OutdentTask),
        KeyCode::Char('r') => NormalCommand::Action(Action::Reschedule),
        KeyCode::Char('x') => NormalCommand::Action(Action::ToggleComplete),
        // 'dd' chord. First press arms; second fires.
        KeyCode::Char('d') if app.chord.toggle('d') => NormalCommand::Action(Action::Delete),
        KeyCode::Delete => NormalCommand::Action(Action::Delete),
        KeyCode::Char('p') => NormalCommand::Action(Action::CyclePriority),
        KeyCode::Char('P') => NormalCommand::Action(Action::TogglePending),
        KeyCode::Char('W') => NormalCommand::Action(Action::ToggleWaiting),
        KeyCode::Char('c') => NormalCommand::Action(Action::CopyBody),
        KeyCode::Char('/') => NormalCommand::Action(Action::BeginSearch),
        KeyCode::Char('[') => NormalCommand::Action(Action::ToggleLeftPane),
        KeyCode::Char(']') => NormalCommand::Action(Action::ToggleRightPane),
        KeyCode::Char('?') => NormalCommand::Action(Action::OpenHelp),
        KeyCode::Char(',') => NormalCommand::Action(Action::OpenSettings),
        KeyCode::Char(':') => NormalCommand::Action(Action::OpenCommandPalette),
        KeyCode::Char('u') => NormalCommand::Action(Action::Undo),
        KeyCode::Char(' ') if app.mode == Mode::Visual => {
            NormalCommand::Action(Action::ToggleSelected)
        }
        KeyCode::Char('s') => NormalCommand::Action(Action::OpenShare),
        KeyCode::Char('V') => NormalCommand::Action(Action::SyncTasksSite),
        KeyCode::Esc => NormalCommand::Action(Action::EscapeStack),
        _ => return None,
    })
}

fn apply_action(app: &mut App, action: Action) {
    let len = app.visible_indices().len();
    match action {
        Action::Quit => app.should_quit = true,
        Action::CursorDown => {
            if len > 0 {
                app.cursor = (app.cursor + 1).min(len - 1);
            }
        }
        Action::CursorUp => app.cursor = app.cursor.saturating_sub(1),
        Action::CursorTop => app.cursor = 0,
        Action::CursorBottom => {
            if len > 0 {
                app.cursor = len - 1;
            }
        }
        Action::HalfPageDown => {
            app.cursor = (app.cursor + 10).min(len.saturating_sub(1));
        }
        Action::HalfPageUp => app.cursor = app.cursor.saturating_sub(10),
        Action::BeginAdd => {
            app.mode = Mode::Insert;
            app.begin_root_draft();
            app.finish_task_edit();
        }
        Action::BeginSubtask => {
            if let Some(parent_abs) = app.cur_abs() {
                app.mode = Mode::Insert;
                app.begin_subtask_draft(parent_abs);
                app.finish_task_edit();
            }
        }
        Action::BeginEdit => {
            if let Some(abs) = app.cur_abs()
                && app.begin_task_edit(abs)
            {
                app.mode = Mode::Insert;
            }
        }
        Action::IndentTask => {
            if let Some(abs) = app.cur_abs() {
                app.indent_task(abs);
            }
        }
        Action::OutdentTask => {
            if let Some(abs) = app.cur_abs() {
                app.outdent_task(abs);
            }
        }
        Action::ToggleComplete => {
            if app.mode == Mode::Visual && !app.selection.is_empty() {
                app.complete_selected();
            } else if let Some(abs) = app.cur_abs() {
                app.toggle_complete(abs);
            }
        }
        Action::Delete => {
            if app.mode == Mode::Visual && !app.selection.is_empty() {
                app.delete_selected();
            } else if let Some(abs) = app.cur_abs() {
                app.delete(abs);
            }
        }
        Action::CyclePriority => {
            if let Some(abs) = app.cur_abs() {
                app.cycle_priority(abs);
            }
        }
        Action::TogglePending => {
            if let Some(abs) = app.cur_abs() {
                app.toggle_pending(abs);
            }
        }
        Action::ToggleWaiting => {
            if let Some(abs) = app.cur_abs() {
                app.toggle_waiting(abs);
            }
        }
        Action::BeginSearch => {
            app.mode = Mode::Search;
            app.draft_clear();
            app.clear_search();
        }
        Action::OpenHelp => app.mode = Mode::Help,
        Action::OpenSettings => app.mode = Mode::Settings,
        Action::OpenCommandPalette => {
            // Snapshot the current mode (Normal or Visual) so cancel/run
            // can restore it — otherwise opening the palette from Visual
            // and cancelling silently exits Visual.
            let prior = app.mode;
            app.command_palette.open(prior);
            app.mode = Mode::CommandPalette;
            app.draft_clear();
        }
        Action::Undo => app.undo(),
        Action::ToggleVisual => {
            app.mode = if app.mode == Mode::Visual {
                Mode::Normal
            } else {
                Mode::Visual
            };
        }
        Action::ToggleSelected => {
            if app.mode == Mode::Visual
                && let Some(abs) = app.cur_abs()
            {
                app.selection.toggle(abs);
            }
        }
        Action::PickContext => app.enter_pick_context(),
        Action::PickSavedFilter => app.enter_pick_saved(),
        Action::SaveCurrentFilter => {
            if app.filter().search.is_empty() {
                app.flash("no active search to save");
            } else {
                app.mode = Mode::PromptSaveFilter;
                app.draft_clear();
            }
        }
        Action::CycleSort => app.cycle_sort(),
        Action::CycleWeekStart => app.cycle_week_start(),
        Action::BeginPromptContext => {
            app.mode = Mode::PromptContext;
            app.draft_clear();
        }
        Action::ToggleLeftPane => {
            app.prefs.toggle_left();
            app.save_prefs();
        }
        Action::ToggleRightPane => {
            app.prefs.toggle_right();
            if app.prefs.layout.right {
                app.ensure_gcal_today_loaded();
            }
            app.save_prefs();
        }
        Action::CycleTheme => app.cycle_theme(),
        Action::CycleDensity => app.cycle_density(),
        Action::ToggleLineNum => {
            app.prefs.toggle_line_num();
            app.save_prefs();
        }
        Action::ToggleShowDone => {
            app.prefs.toggle_show_done();
            app.cursor = 0;
            app.recompute_visible();
            app.save_prefs();
        }
        Action::ToggleShowFuture => {
            app.prefs.toggle_show_future();
            app.cursor = 0;
            app.recompute_visible();
            app.save_prefs();
        }
        Action::CopyLine => copy_current_task(app, false),
        Action::CopyBody => copy_current_task(app, true),
        Action::SyncCalendar => app.sync_gcal_now(),
        Action::SyncTasksSite => app.sync_site_now(),
        Action::OpenShare => match app.ensure_share_started() {
            Ok(_) => {
                app.mode = Mode::Share;
            }
            Err(e) => app.flash(format!("share unavailable: {e}")),
        },
        Action::OpenThemePicker => {
            if theme::all().len() <= 1 {
                app.flash("only one theme");
            } else {
                app.enter_pick_theme();
            }
        }
        Action::EscapeStack => {
            let has_context =
                app.filter().context.is_some() || app.filter().context_group.is_some();
            let has_search = !app.filter().search.is_empty();
            if has_context {
                app.set_context_filter(None);
                app.set_context_group_filter(None);
            } else if has_search {
                app.draft_clear();
                app.clear_search();
            } else if !app.selection.is_empty() {
                app.selection.clear();
            } else if app.mode == Mode::Visual {
                app.mode = Mode::Normal;
            }
        }
        // Opens to insert mode just like i/e but with the calendar open and the cursor on the calendar
        // If there is a due date, the cursor begins on the current due date
        // If there is no due date, the cursor begins on today
        // Enter/escape takes the user back to insert mode on the task
        Action::Reschedule => {
            if let Some(abs) = app.cur_abs()
                && app.begin_task_edit(abs)
            {
                app.mode = Mode::Insert;
                app.open_calendar(CalendarTarget::Due);
            }
        }
    }
}

fn handle_normal(app: &mut App, key: KeyEvent, keybinds: &KeyBindings) {
    if let Some(command) = resolve_normal_key(app, key, keybinds) {
        let NormalCommand::Action(action) = command;
        apply_action(app, action);
    }
    app.clamp_cursor();
}

fn copy_current_task(app: &mut App, body_only: bool) {
    let Some(raw) = app.cur_task().map(|t| t.raw.clone()) else {
        return;
    };
    let payload = task_clipboard_payload(&raw, body_only);
    match clipboard::copy(&payload) {
        Ok(()) => app.flash(if body_only {
            "copied task text"
        } else {
            "copied"
        }),
        Err(e) => app.flash(format!("copy failed: {e}")),
    }
}

fn task_clipboard_payload(raw: &str, body_only: bool) -> String {
    if body_only {
        todo::body_only(raw)
    } else {
        todo::without_internal_metadata(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
    use tuxedo::app::{Density, Sort};
    use tuxedo::config::Config;

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn alt(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
    }

    fn resolve(app: &mut App, key: KeyEvent) -> Option<NormalCommand> {
        resolve_normal_key(app, key, &KeyBindings::default())
    }

    fn cmd(action: Action) -> NormalCommand {
        NormalCommand::Action(action)
    }

    #[test]
    fn secondary_features_are_not_default_keybindings() {
        let mut app = build_app();
        assert_eq!(resolve(&mut app, key('o')), None);
        assert_eq!(resolve(&mut app, key('O')), None);
        assert_eq!(resolve(&mut app, key('S')), None);
        assert_eq!(resolve(&mut app, key('C')), None);
        assert_eq!(resolve(&mut app, key('\\')), None);
    }

    #[test]
    fn capital_v_syncs_the_static_tasks_website() {
        let mut app = build_app();
        assert_eq!(
            resolve(&mut app, key('V')),
            Some(cmd(Action::SyncTasksSite))
        );
    }

    #[test]
    fn brackets_toggle_the_filter_and_detail_sidebars() {
        let mut app = build_app();
        assert_eq!(
            resolve(&mut app, key('[')),
            Some(cmd(Action::ToggleLeftPane))
        );
        assert_eq!(
            resolve(&mut app, key(']')),
            Some(cmd(Action::ToggleRightPane))
        );
    }

    fn welcome_app(name: &str) -> (App, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "tuxedo-welcome-{name}-{}-{:?}.txt",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut app = App::new(
            path.clone(),
            String::new(),
            "2026-05-07".into(),
            Config::default(),
        );
        app.mode = Mode::Welcome;
        (app, path)
    }

    #[test]
    fn welcome_c_creates_cwd_file_and_enters_normal() {
        let (mut app, path) = welcome_app("c");
        assert!(!path.exists(), "precondition: file must not exist yet");
        handle_welcome(&mut app, key('c'));
        assert!(path.exists(), "`c` must create the target file");
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.file_path, path, "`c` keeps the cwd target path");
        assert!(!app.should_quit);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn welcome_s_opens_sample_and_enters_normal() {
        let (mut app, path) = welcome_app("s");
        handle_welcome(&mut app, key('s'));
        assert_eq!(app.mode, Mode::Normal);
        assert_ne!(app.file_path, path, "`s` rebinds away from the cwd target");
        assert!(
            app.file_path.ends_with("tuxedo-sample.txt"),
            "`s` opens the bundled sample, got {:?}",
            app.file_path
        );
        assert!(!app.tasks().is_empty(), "sample must load tasks");
        assert!(!path.exists(), "`s` must not create the cwd file");
    }

    #[test]
    fn welcome_q_and_esc_quit_without_creating_anything() {
        let (mut app, path) = welcome_app("q");
        handle_welcome(&mut app, key('q'));
        assert!(app.should_quit, "`q` must quit");
        assert!(!path.exists(), "`q` must not create a file");

        let (mut app, path) = welcome_app("esc");
        handle_welcome(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.should_quit, "Esc must quit");
        assert!(!path.exists(), "Esc must not create a file");
    }

    fn build_app() -> App {
        let dir = std::env::temp_dir().join(format!(
            "tuxedo-bindings-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("todo.txt");
        let _ = std::fs::write(&path, "a\nb\nc\n");
        App::new(
            path,
            "a\nb\nc\n".into(),
            "2026-05-07".into(),
            Config::default(),
        )
    }

    fn build_app_with_body(body: &str) -> App {
        let dir = std::env::temp_dir().join(format!(
            "tuxedo-mouse-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("todo.txt");
        let _ = std::fs::write(&path, body);
        App::new(path, body.into(), "2026-05-07".into(), Config::default())
    }

    #[test]
    fn tui_startup_defaults_to_paul_personal_combo() {
        let mut app = build_app_with_body(
            "mine @Paul\n\
             private @Personal\n\
             other @Tanishq\n\
             uncategorized\n",
        );

        apply_tui_startup_defaults(&mut app);

        assert_eq!(app.filter().context, None);
        assert_eq!(app.filter().context_group, Some(ContextGroup::PaulPersonal));
        let visible = app
            .visible_indices()
            .iter()
            .map(|&abs| app.tasks()[abs].raw.as_str())
            .collect::<Vec<_>>();
        assert_eq!(visible, vec!["mine @Paul", "private @Personal"]);
    }

    #[test]
    fn escape_clears_startup_combo_filter() {
        let mut app = build_app_with_body("mine @Paul\nprivate @Personal\nother @Tanishq\n");
        apply_tui_startup_defaults(&mut app);

        apply_action(&mut app, Action::EscapeStack);

        assert_eq!(app.filter().context, None);
        assert_eq!(app.filter().context_group, None);
        assert_eq!(app.visible_indices().len(), 3);
    }

    fn screen() -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 32,
        }
    }

    fn build_app_with_due() -> App {
        let dir = std::env::temp_dir().join(format!(
            "tuxedo-due-bindings-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("todo.txt");
        let _ = std::fs::write(&path, "Buy milk due:2026-06-30\n");
        App::new(
            path,
            "Buy milk due:2026-06-30\n".into(),
            "2026-05-07".into(),
            Config::default(),
        )
    }

    #[test]
    fn plain_keys_resolve_to_their_actions() {
        let mut app = build_app();
        assert_eq!(resolve(&mut app, key('q')), Some(cmd(Action::Quit)));
        assert_eq!(resolve(&mut app, key('j')), Some(cmd(Action::CursorDown)),);
        assert_eq!(resolve(&mut app, key('?')), Some(cmd(Action::OpenHelp)));
        assert_eq!(resolve(&mut app, ctrl('d')), None);
        assert_eq!(resolve(&mut app, key('n')), Some(cmd(Action::BeginAdd)),);
        assert_eq!(resolve(&mut app, key('N')), Some(cmd(Action::BeginSubtask)));
        assert_eq!(resolve(&mut app, key('c')), Some(cmd(Action::CopyBody)));
        assert_eq!(
            resolve(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(cmd(Action::BeginEdit))
        );
        assert_eq!(
            resolve(&mut app, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
            Some(cmd(Action::IndentTask))
        );
        assert_eq!(
            resolve(
                &mut app,
                KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)
            ),
            Some(cmd(Action::OutdentTask))
        );
    }

    #[test]
    fn copy_shortcut_payload_is_only_the_human_task_description() {
        let raw = r#"(A) 2026-07-19 Inquire with Cleveland Clinic @Paul @phone due:2026-07-20 rec:+1w l:15m uid:abc notes:"private detail" modified:2026-07-20T21:30:00.000Z"#;
        assert_eq!(
            task_clipboard_payload(raw, true),
            "Inquire with Cleveland Clinic"
        );
        assert_eq!(
            task_clipboard_payload(raw, false),
            "(A) 2026-07-19 Inquire with Cleveland Clinic @Paul @phone due:2026-07-20 rec:+1w l:15m uid:abc"
        );
    }

    #[test]
    fn custom_keybinds_override_builtins() {
        let mut app = build_app();
        let keybinds = KeyBindings::parse("[normal]\nopen_help = \"q\"\n");
        assert_eq!(
            resolve_normal_key(&mut app, key('q'), &keybinds),
            Some(cmd(Action::OpenHelp))
        );
        assert_eq!(resolve_normal_key(&mut app, ctrl('d'), &keybinds), None);
        assert_eq!(
            resolve_normal_key(&mut app, key('n'), &keybinds),
            Some(cmd(Action::BeginAdd)),
        );
        assert_eq!(
            resolve_normal_key(&mut app, key('r'), &keybinds),
            Some(cmd(Action::Reschedule)),
        );
    }

    #[test]
    fn p_without_chord_cycles_priority() {
        let mut app = build_app();
        assert_eq!(
            resolve(&mut app, key('p')),
            Some(cmd(Action::CyclePriority)),
        );
    }

    #[test]
    fn capital_p_toggles_pending_and_groups_it_above_waiting() {
        let mut app = build_app_with_body("ordinary\nmark pending\n(W) waiting\n");
        app.prefs.sort = Sort::Due;
        app.recompute_visible();
        app.cursor = 1;

        assert_eq!(
            resolve(&mut app, key('P')),
            Some(cmd(Action::TogglePending))
        );
        handle_normal(&mut app, key('P'), &KeyBindings::default());

        assert_eq!(app.tasks()[1].priority, Some('P'));
        assert_eq!(app.visible_indices(), &[0, 1, 2]);
        assert_eq!(
            app.visible_groups(),
            &[
                tuxedo::app::GroupKey::ListDue(tuxedo::app::ListDueBucket::NoDue),
                tuxedo::app::GroupKey::ListDue(tuxedo::app::ListDueBucket::Pending),
                tuxedo::app::GroupKey::ListDue(tuxedo::app::ListDueBucket::Waiting),
            ]
        );
        assert_eq!(app.cursor, 1, "cursor should follow the moved task");
    }

    #[test]
    fn capital_w_toggles_waiting_and_keeps_the_task_selected() {
        let mut app = build_app_with_body("ordinary\nmark waiting\n");
        app.prefs.sort = Sort::Due;
        app.recompute_visible();
        app.cursor = 1;

        assert_eq!(
            resolve(&mut app, key('W')),
            Some(cmd(Action::ToggleWaiting))
        );
        handle_normal(&mut app, key('W'), &KeyBindings::default());

        assert_eq!(app.tasks()[1].priority, Some('W'));
        assert_eq!(app.tasks()[1].editable_raw(), "(W) mark waiting");
        assert_eq!(
            app.visible_groups(),
            &[
                tuxedo::app::GroupKey::ListDue(tuxedo::app::ListDueBucket::NoDue),
                tuxedo::app::GroupKey::ListDue(tuxedo::app::ListDueBucket::Waiting),
            ]
        );
        assert_eq!(
            app.cur_abs(),
            Some(1),
            "cursor should follow the moved task"
        );

        handle_normal(&mut app, key('W'), &KeyBindings::default());
        assert_eq!(app.tasks()[1].priority, None);
        assert_eq!(app.tasks()[1].editable_raw(), "mark waiting");
        assert_eq!(app.cur_abs(), Some(1));
    }

    #[test]
    fn lowercase_p_still_cycles_priority() {
        let mut app = build_app_with_body("alpha\n");

        handle_normal(&mut app, key('p'), &KeyBindings::default());

        assert_eq!(app.tasks()[0].priority, Some('A'));
        assert_eq!(app.tasks()[0].editable_raw(), "(A) alpha");
    }

    #[test]
    fn custom_number_key_binding_overrides_numeric_priority() {
        let mut app = build_app_with_body("alpha\n");
        let keybinds = KeyBindings::parse("[normal]\nopen_help = \"1\"\n");

        handle_normal(&mut app, key('1'), &keybinds);

        assert_eq!(app.mode, Mode::Help);
        assert_eq!(app.tasks()[0].priority, None);
    }

    #[test]
    fn unknown_key_returns_none() {
        let mut app = build_app();
        let k = KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE);
        assert_eq!(resolve(&mut app, k), None);
    }

    #[test]
    fn plain_b_without_y_armed_is_unhandled() {
        let mut app = build_app();
        // No leader → 'b' is not bound to anything else, so nothing fires.
        assert_eq!(resolve(&mut app, key('b')), None);
    }

    #[test]
    fn cursor_actions_clamp_to_visible_range() {
        let mut app = build_app();
        // 3 visible tasks, cursor starts at 0.
        apply_action(&mut app, Action::CursorBottom);
        assert_eq!(app.cursor, 2);
        apply_action(&mut app, Action::CursorDown);
        assert_eq!(app.cursor, 2);
        apply_action(&mut app, Action::CursorTop);
        assert_eq!(app.cursor, 0);
        apply_action(&mut app, Action::CursorUp);
        assert_eq!(app.cursor, 0);
    }

    #[test]
    fn mouse_click_list_row_moves_cursor() {
        let mut app = build_app();
        app.prefs.density = Density::Compact;
        app.prefs.sort = Sort::File;
        app.recompute_visible();

        let areas = ui::frame_areas(screen(), &app);
        let body = ui::list::body_area(areas.center);
        assert!(handle_click(
            &mut app,
            body.x.saturating_add(2),
            body.y.saturating_add(1),
            screen()
        ));
        assert_eq!(app.cursor, 1);
    }

    #[test]
    fn mouse_click_work_combo_applies_its_exclusion_filter() {
        let mut app = build_app_with_body(
            "work @Paul\n\
             personal @Personal\n\
             journal @JournalClub\n\
             reading @Reading\n\
             untagged\n",
        );
        let left = ui::frame_areas(screen(), &app)
            .left
            .expect("default layout has filter sidebar");

        assert!(handle_click(
            &mut app,
            left.x.saturating_add(2),
            left.y.saturating_add(3),
            screen()
        ));

        assert_eq!(app.filter().context_group, Some(ContextGroup::Work));
        let visible = app
            .visible_indices()
            .iter()
            .map(|&abs| app.tasks()[abs].raw.as_str())
            .collect::<Vec<_>>();
        assert_eq!(visible, vec!["work @Paul", "untagged"]);
    }

    #[test]
    fn tab_then_click_moves_the_subtree_under_the_clicked_task() {
        let mut app = build_app();
        app.prefs.density = Density::Compact;
        app.prefs.sort = Sort::File;
        app.recompute_visible();
        app.cursor = 2;
        apply_action(&mut app, Action::IndentTask);
        assert_eq!(app.pending_nest_source(), Some(2));

        let body = ui::list::body_area(ui::frame_areas(screen(), &app).center);
        let click_parent = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: body.x.saturating_add(2),
            row: body.y,
            modifiers: KeyModifiers::NONE,
        };
        let mut tracker = ClickTracker::default();
        assert!(handle_mouse(
            &mut app,
            click_parent,
            screen(),
            &mut tracker,
            Instant::now()
        ));

        let shape = app
            .tasks()
            .iter()
            .map(|task| (task.editable_raw(), task.depth))
            .collect::<Vec<_>>();
        assert_eq!(
            shape,
            vec![
                ("a".to_string(), 0),
                ("c".to_string(), 1),
                ("b".to_string(), 0)
            ]
        );
        assert_eq!(app.pending_nest_source(), None);
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn clicking_a_search_result_then_tab_can_choose_another_result_as_parent() {
        let mut app = build_app_with_body(
            "Mayo Clinic partnership follow-up @Paul\n\
             inquire w cleveland clinic post-mayo clinic @Tanishq\n\
             unrelated task @Paul\n",
        );
        app.prefs.density = Density::Compact;
        app.prefs.sort = Sort::File;
        apply_action(&mut app, Action::BeginSearch);
        for character in "mayo".chars() {
            handle_key(&mut app, key(character), &KeyBindings::default());
        }
        assert_eq!(app.mode, Mode::Search);
        assert_eq!(app.visible_indices(), &[0, 1]);

        let body = ui::list::body_area(ui::frame_areas(screen(), &app).center);
        let mut tracker = ClickTracker::default();
        let click_source = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: body.x.saturating_add(2),
            row: body.y.saturating_add(1),
            modifiers: KeyModifiers::NONE,
        };
        assert!(handle_mouse(
            &mut app,
            click_source,
            screen(),
            &mut tracker,
            Instant::now()
        ));
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.filter().search, "mayo");
        assert_eq!(app.cur_abs(), Some(1));

        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
            &KeyBindings::default(),
        );
        assert_eq!(app.pending_nest_source(), Some(1));

        let click_parent = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: body.x.saturating_add(2),
            row: body.y,
            modifiers: KeyModifiers::NONE,
        };
        assert!(handle_mouse(
            &mut app,
            click_parent,
            screen(),
            &mut tracker,
            Instant::now()
        ));

        let shape = app
            .tasks()
            .iter()
            .map(|task| (task.editable_raw(), task.depth))
            .collect::<Vec<_>>();
        assert_eq!(
            shape,
            vec![
                ("Mayo Clinic partnership follow-up @Paul".to_string(), 0),
                (
                    "inquire w cleveland clinic post-mayo clinic @Tanishq".to_string(),
                    1
                ),
                ("unrelated task @Paul".to_string(), 0),
            ]
        );
        assert_eq!(app.filter().search, "mayo");
        assert_eq!(app.visible_indices(), &[0, 1]);
        assert_eq!(app.pending_nest_source(), None);
    }

    #[test]
    fn parent_choice_supports_keyboard_confirmation_and_escape() {
        let mut app = build_app();
        app.prefs.sort = Sort::File;
        app.recompute_visible();
        app.cursor = 2;
        apply_action(&mut app, Action::IndentTask);

        handle_key(&mut app, key('k'), &KeyBindings::default());
        handle_key(&mut app, key('k'), &KeyBindings::default());
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &KeyBindings::default(),
        );
        assert_eq!(app.tasks()[1].editable_raw(), "c");
        assert_eq!(app.tasks()[1].depth, 1);

        apply_action(&mut app, Action::IndentTask);
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &KeyBindings::default(),
        );
        assert_eq!(app.pending_nest_source(), None);
        assert_eq!(app.flash_active(), Some("move canceled"));
    }

    #[test]
    fn multi_select_uses_click_or_contextual_space_without_entering_editor() {
        let mut app = build_app();
        app.prefs.density = Density::Compact;
        app.prefs.sort = Sort::File;
        app.mode = Mode::Visual;
        app.recompute_visible();
        let areas = ui::frame_areas(screen(), &app);
        let body = ui::list::body_area(areas.center);
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: body.x.saturating_add(2),
            row: body.y.saturating_add(1),
            modifiers: KeyModifiers::NONE,
        };
        let start = Instant::now();
        let mut tracker = ClickTracker::default();

        assert!(handle_mouse(&mut app, click, screen(), &mut tracker, start));
        let selected = app.cur_abs().expect("clicked task should remain visible");
        assert!(app.selection.is_selected(selected));
        assert_eq!(app.mode, Mode::Visual);
        assert!(handle_mouse(
            &mut app,
            click,
            screen(),
            &mut tracker,
            start + Duration::from_millis(100)
        ));
        assert_eq!(app.mode, Mode::Visual);

        assert_eq!(
            resolve(&mut app, key(' ')),
            Some(cmd(Action::ToggleSelected))
        );
    }

    #[test]
    fn double_click_opens_direct_editor_and_click_moves_caret() {
        let mut app = build_app();
        app.prefs.density = Density::Compact;
        app.prefs.sort = Sort::File;
        app.recompute_visible();
        let areas = ui::frame_areas(screen(), &app);
        let body = ui::list::body_area(areas.center);
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: body.x.saturating_add(2),
            row: body.y.saturating_add(1),
            modifiers: KeyModifiers::NONE,
        };
        let start = Instant::now();
        let mut tracker = ClickTracker::default();

        assert!(handle_mouse(&mut app, click, screen(), &mut tracker, start));
        assert_eq!(app.cursor, 1);
        assert_eq!(app.mode, Mode::Normal);
        assert!(handle_mouse(
            &mut app,
            click,
            screen(),
            &mut tracker,
            start + Duration::from_millis(100)
        ));
        assert_eq!(app.mode, Mode::Insert);
        assert_eq!(app.draft.text(), "b");

        app.draft_set("move caret here".into());
        let areas = ui::frame_areas(screen(), &app);
        let dlg = ui::insert_dialog_rect(screen(), areas.center, &app);
        // Dialog inner edge + four-character prompt + column 2.
        assert!(handle_click(
            &mut app,
            dlg.x.saturating_add(7),
            dlg.y.saturating_add(2),
            screen()
        ));
        assert_eq!(app.draft.cursor(), 2);
    }

    #[test]
    fn double_clicking_due_token_opens_calendar_on_existing_date() {
        let mut app = build_app_with_body("Review launch due:2026-08-17 @Paul\n");
        apply_action(&mut app, Action::BeginEdit);
        let original = app.draft.text().to_string();
        let screen = screen();
        let areas = ui::frame_areas(screen, &app);
        let dlg = ui::insert_dialog_rect(screen, areas.center, &app);
        let click = (dlg.y..dlg.y.saturating_add(dlg.height))
            .flat_map(|y| (dlg.x..dlg.x.saturating_add(dlg.width)).map(move |x| (x, y)))
            .find(|&(x, y)| ui::dialog::hit_edit_due_token(dlg, &app, x, y).is_some())
            .expect("due token should have a hit target");
        let mouse = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: click.0,
            row: click.1,
            modifiers: KeyModifiers::NONE,
        };
        let start = Instant::now();
        let mut tracker = ClickTracker::default();

        assert!(handle_mouse(&mut app, mouse, screen, &mut tracker, start));
        assert!(
            app.calendar_state().is_none(),
            "single click moves the caret"
        );
        assert_eq!(app.draft.text(), original);

        assert!(handle_mouse(
            &mut app,
            mouse,
            screen,
            &mut tracker,
            start + Duration::from_millis(100)
        ));
        let calendar = app.calendar_state().expect("calendar should open");
        assert_eq!(calendar.target, CalendarTarget::Due);
        assert_eq!(
            calendar.focused,
            NaiveDate::from_ymd_opt(2026, 8, 17).expect("test date must be valid")
        );
        assert_eq!(calendar.anchor, None);
        assert_eq!(app.draft.text(), original);
    }

    #[test]
    fn direct_editor_hides_creation_and_modified_metadata_and_restores_on_save() {
        let mut app = build_app_with_body(
            "(A) 2026-05-01 Draft report @Paul modified:2000-01-01T00:00:00.000Z\n",
        );

        apply_action(&mut app, Action::BeginEdit);

        assert_eq!(app.mode, Mode::Insert);
        assert_eq!(app.draft.text(), "(A) Draft report @Paul");
        assert!(!app.draft.text().contains("2026-05-01"));
        assert!(!app.draft.text().contains("modified:"));

        app.draft_set("(B) Revised report @Paul".to_string());
        app.save_edit();
        let task = &app.tasks()[0];
        assert_eq!(task.created_date.as_deref(), Some("2026-05-01"));
        assert_eq!(task.priority, Some('B'));
        assert_eq!(task.editor_raw(), "(B) Revised report @Paul");
        assert_eq!(task.modified_date.as_deref(), Some("2026-05-07"));
    }

    #[test]
    fn tab_moves_to_wrapped_notes_and_enter_saves_both_fields() {
        let mut app = build_app_with_body("2026-05-01 Draft report @Paul\n");
        apply_action(&mut app, Action::BeginEdit);
        assert_eq!(app.edit_field(), tuxedo::app::EditField::Task);

        handle_insert(&mut app, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.edit_field(), tuxedo::app::EditField::Notes);
        for character in "Confirm with Mayo before sending".chars() {
            handle_insert(&mut app, key(character));
        }
        handle_insert(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(
            app.tasks()[0].notes.as_deref(),
            Some("Confirm with Mayo before sending")
        );
        assert!(!app.tasks()[0].editable_raw().contains("Mayo"));
    }

    #[test]
    fn new_task_tabs_through_notes_and_already_done_before_saving() {
        let mut app = build_app_with_body("Existing @Paul\n");
        apply_action(&mut app, Action::BeginAdd);
        app.draft_set("Captured completed work @Personal".into());

        handle_insert(&mut app, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.edit_field(), tuxedo::app::EditField::Notes);
        for character in "Useful completion context".chars() {
            handle_insert(&mut app, key(character));
        }

        handle_insert(&mut app, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.edit_field(), tuxedo::app::EditField::AlreadyDone);
        handle_insert(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.add_already_done());
        assert_eq!(app.mode, Mode::Insert, "checkbox Enter must not submit");
        assert_eq!(app.tasks().len(), 1);

        handle_insert(&mut app, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.edit_field(), tuxedo::app::EditField::Task);
        handle_insert(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert_eq!(app.mode, Mode::Normal);
        let added = app.tasks().last().expect("task should be added");
        assert!(added.done);
        assert_eq!(added.notes.as_deref(), Some("Useful completion context"));
        assert_eq!(app.cur_abs(), Some(app.tasks().len() - 1));
    }

    #[test]
    fn add_dialog_already_done_checkbox_is_mouse_clickable() {
        let mut app = build_app_with_body("Existing @Paul\n");
        apply_action(&mut app, Action::BeginAdd);
        app.draft_set("Completed capture @Paul".into());
        let screen = screen();
        let areas = ui::frame_areas(screen, &app);
        let dlg = ui::insert_dialog_rect(screen, areas.center, &app);
        let click = (dlg.y..dlg.y.saturating_add(dlg.height))
            .flat_map(|y| (dlg.x..dlg.x.saturating_add(dlg.width)).map(move |x| (x, y)))
            .find(|&(x, y)| {
                ui::dialog::hit_insert(dlg, screen, &app, x, y)
                    == Some(ui::dialog::DialogHit::AddAlreadyDone)
            })
            .expect("checkbox should have a hit target");
        let mut tracker = ClickTracker::default();

        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: click.0,
                row: click.1,
                modifiers: KeyModifiers::NONE,
            },
            screen,
            &mut tracker,
            Instant::now(),
        ));
        assert!(app.add_already_done());
        assert_eq!(app.edit_field(), tuxedo::app::EditField::AlreadyDone);
    }

    #[test]
    fn slow_or_cross_task_clicks_do_not_open_editor() {
        let mut app = build_app();
        app.prefs.density = Density::Compact;
        app.prefs.sort = Sort::File;
        app.recompute_visible();
        let body = ui::list::body_area(ui::frame_areas(screen(), &app).center);
        let mut tracker = ClickTracker::default();
        let start = Instant::now();
        let click_at = |row| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: body.x.saturating_add(2),
            row,
            modifiers: KeyModifiers::NONE,
        };

        handle_mouse(&mut app, click_at(body.y), screen(), &mut tracker, start);
        handle_mouse(
            &mut app,
            click_at(body.y.saturating_add(1)),
            screen(),
            &mut tracker,
            start + Duration::from_millis(100),
        );
        assert_eq!(app.mode, Mode::Normal);
        handle_mouse(
            &mut app,
            click_at(body.y.saturating_add(1)),
            screen(),
            &mut tracker,
            start + Duration::from_millis(100) + DOUBLE_CLICK_WINDOW + Duration::from_millis(1),
        );
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn mouse_click_command_palette_row_runs_action() {
        let mut app = build_app();
        apply_action(&mut app, Action::OpenCommandPalette);
        assert_eq!(app.mode, Mode::CommandPalette);

        let palette = ui::palette_rect(screen());
        let x = palette.x.saturating_add(3);
        let y = palette.y.saturating_add(3);
        assert!(handle_click(&mut app, x, y, screen()));
        assert_eq!(app.mode, Mode::Insert);
    }

    #[test]
    fn mouse_click_priority_popup_sets_priority() {
        let mut app = build_app();
        app.mode = Mode::Insert;
        app.draft_set_insert("task".into());
        app.open_priority_chooser();

        let areas = ui::frame_areas(screen(), &app);
        let dlg = ui::insert_dialog_rect(screen(), areas.center, &app);
        let x = dlg.x.saturating_add(6);
        let y = dlg.y.saturating_add(dlg.height).saturating_add(1);
        assert!(handle_click(&mut app, x, y, screen()));
        assert!(app.draft.overlay().is_none());
        assert!(app.draft.text().starts_with("(A) "));
    }

    #[test]
    fn rec_colon_popup_allows_literal_spec_typing() {
        let mut app = build_app();
        app.mode = Mode::Insert;
        app.draft_clear();

        for c in "Water plants rec:".chars() {
            handle_insert(&mut app, key(c));
        }
        assert!(app.recurrence_builder_auto_triggered());

        for c in "+1d".chars() {
            handle_insert(&mut app, key(c));
        }

        assert_eq!(app.draft.text(), "Water plants rec:+1d");
        let state = app.recurrence_state().expect("builder should stay visible");
        assert!(state.strict);
        assert_eq!(state.interval, 1);
        assert_eq!(state.unit, tuxedo::recurrence::RecUnit::Day);

        handle_insert(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let task = app.tasks().last().expect("task should be saved");
        assert_eq!(task.rec.as_deref(), Some("+1d"));
        assert_eq!(task.due.as_deref(), Some("2026-05-07"));
        assert_eq!(task.contexts, vec!["Paul"]);
    }

    #[test]
    fn weekday_rec_colon_task_starts_due_today() {
        let mut app = build_app();
        app.mode = Mode::Insert;
        app.draft_clear();

        for c in "Exercise rec:1b".chars() {
            handle_insert(&mut app, key(c));
        }
        let state = app.recurrence_state().expect("builder should stay visible");
        assert!(!state.strict);
        assert_eq!(state.unit, tuxedo::recurrence::RecUnit::BusinessDay);

        handle_insert(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let task = app.tasks().last().expect("task should be saved");
        assert_eq!(task.rec.as_deref(), Some("1b"));
        assert_eq!(task.due.as_deref(), Some("2026-05-07"));
        assert!(task.raw.contains("due:2026-05-07 rec:1b"));
    }

    #[test]
    fn mouse_click_settings_theme_row_opens_theme_picker() {
        let mut app = build_app();
        app.mode = Mode::Settings;

        let areas = ui::frame_areas(screen(), &app);
        assert!(handle_click(
            &mut app,
            areas.body.x.saturating_add(3),
            areas.body.y.saturating_add(7),
            screen()
        ));
        assert_eq!(app.mode, Mode::PickTheme);
    }

    #[test]
    fn ignored_mouse_events_do_not_reconcile_disk() {
        let mut app = build_app();
        std::fs::write(&app.file_path, "changed on disk\n").expect("rewrite todo.txt");

        let changed = handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Moved,
                column: 1,
                row: 1,
                modifiers: KeyModifiers::NONE,
            },
            screen(),
            &mut ClickTracker::default(),
            Instant::now(),
        );

        assert!(!changed);
        assert_eq!(app.tasks()[0].raw, "a");
    }

    #[test]
    fn lowercase_r_reschedules_task_with_due_date() {
        let mut app = build_app_with_due();
        assert_eq!(app.tasks().len(), 1);
        assert_eq!(app.tasks()[0].due.as_deref(), Some("2026-06-30"));
        assert_eq!(app.mode, Mode::Normal);

        assert_eq!(resolve(&mut app, key('r')), Some(cmd(Action::Reschedule)),);
        apply_action(&mut app, Action::Reschedule);
        assert_eq!(app.mode, Mode::Insert);

        let s = app.calendar_state().expect("calendar should be open");
        assert_eq!(
            s.focused,
            NaiveDate::from_ymd_opt(2026, 6, 30).expect("there should be a date set")
        );

        app.calendar_add_months(1);
        app.calendar_accept();
        assert!(app.draft.overlay().is_none());
        app.add_from_draft();
        let task = app.tasks().last().expect("task added");
        assert_eq!(task.due.as_deref(), Some("2026-07-30"));
    }

    #[test]
    fn lowercase_r_reschedules_task_without_due_date() {
        let mut app = build_app();
        assert_eq!(app.tasks().len(), 3);
        assert_eq!(app.tasks()[0].due.as_deref(), None);
        assert_eq!(app.mode, Mode::Normal);

        assert_eq!(resolve(&mut app, key('r')), Some(cmd(Action::Reschedule)),);
        apply_action(&mut app, Action::Reschedule);
        assert_eq!(app.mode, Mode::Insert);

        let s = app.calendar_state().expect("calendar should be open");
        assert_eq!(
            s.focused,
            NaiveDate::from_ymd_opt(2026, 5, 7).expect("there should be a date set")
        );

        app.calendar_add_months(1);
        app.calendar_accept();
        app.add_from_draft();
        assert!(app.draft.overlay().is_none());
        let task = app.tasks().last().expect("task added");
        assert_eq!(task.due.as_deref(), Some("2026-06-07"));
    }

    #[test]
    fn readline_keys_edit_without_inserting_control_letters() {
        assert_eq!(resolve_edit_key(ctrl('a')), Some(EditAction::MoveHome));
        assert_eq!(
            resolve_edit_key(ctrl('w')),
            Some(EditAction::DeleteWordBackward)
        );
        assert_eq!(resolve_edit_key(ctrl('k')), Some(EditAction::KillToEnd));
        assert_eq!(
            resolve_edit_key(alt('f')),
            Some(EditAction::MoveWordForward)
        );
        assert_eq!(resolve_edit_key(ctrl('g')), None);

        let mut app = build_app();
        app.mode = Mode::Insert;
        app.draft_clear();
        app.draft_insert_char('a');
        app.draft_insert_char('b');
        handle_insert(&mut app, ctrl('h'));
        assert_eq!(app.draft.text(), "a");
    }

    #[test]
    fn auto_calendar_accepts_a_typed_iso_date() {
        let mut app = build_app();
        app.mode = Mode::Insert;
        app.draft_clear();
        for c in "Book flight due:2026-12-25".chars() {
            handle_insert(&mut app, key(c));
        }
        let expected = NaiveDate::from_ymd_opt(2026, 12, 25).expect("valid static date");
        assert_eq!(
            app.calendar_state().expect("calendar open").focused,
            expected
        );
        handle_insert(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.draft.text(), "Book flight due:2026-12-25");
    }

    #[test]
    fn config_reload_updates_prefs_and_saved_filters() {
        let mut app = build_app();
        let path = std::env::temp_dir().join(format!(
            "tuxedo-hot-reload-{}-{:?}.toml",
            std::process::id(),
            std::thread::current().id()
        ));
        let config = Config {
            density: Some(Density::Cozy),
            week_start: Some(tuxedo::app::WeekStart::Monday),
            filters: vec![("mine".into(), "@Paul".into())],
            ..Config::default()
        };
        config.save_to(&path).expect("write reload config");
        app.config_path = Some(path.clone());
        let (tx, rx) = mpsc::channel();
        tx.send(()).expect("signal config reload");

        assert!(poll_config_reload(&mut app, &Some(rx)));
        assert_eq!(app.prefs.density, Density::Cozy);
        assert_eq!(app.prefs.week_start, tuxedo::app::WeekStart::Monday);
        assert_eq!(app.saved_filters[0].name, "mine");
        let _ = std::fs::remove_file(path);
    }
}
