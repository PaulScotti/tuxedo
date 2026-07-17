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
use tuxedo::app::{AddOutcome, App, CalendarTarget, DialogInputMode, Mode, OverlayKind, View};
use tuxedo::cli;
use tuxedo::config::Config;
use tuxedo::config_watcher;
use tuxedo::keybinds::{KeyBindings, ResolvedKey};
use tuxedo::theme;
use tuxedo::ui::hyperlinks;
use tuxedo::{clipboard, todo, ui, update};

const EVENT_POLL: Duration = Duration::from_millis(250);
const DEFAULT_TUI_CONTEXT: &str = "Paul";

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
    let (path, start_mode) = match arg.as_deref() {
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
        Some("--sample") => (cli::sample_path()?, Mode::Normal),
        Some(s) if s.starts_with('-') => {
            eprintln!("tuxedo: unknown option: {s}");
            eprintln!("try `tuxedo --help`");
            std::process::exit(2);
        }
        _ => match cli::resolve_target(arg)? {
            cli::Target::File(p) => (p, Mode::Normal),
            // Open into the welcome prompt backed by an as-yet-uncreated
            // ./todo.txt; `handle_welcome` materializes the file the user picks.
            cli::Target::FirstRun => (std::path::PathBuf::from("todo.txt"), Mode::Welcome),
        },
    };
    // A freshly-created file is empty; otherwise read it. We accept NotFound
    // (race with deletion between resolve_path and now) as "empty file" but
    // refuse to silently swallow other IO errors — an unreadable or non-UTF-8
    // file would otherwise present as an empty editor that, on first save,
    // overwrites the user's data.
    let body = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(e).with_context(|| format!("reading {}", path.display()));
        }
    };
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
    let done = cli::done_path(&path);
    let mut app_state = App::new_with_done(path.clone(), done, body, today, cfg);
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
    let mouse_capture = mouse_capture_enabled();
    app_state.set_mouse_capture_enabled(mouse_capture);
    if mouse_capture && apply_terminal_mouse_capture(true).is_err() {
        app_state.set_mouse_capture_enabled(false);
        app_state.flash("mouse capture unavailable");
    }
    let result = run(terminal, &mut app_state, &keybinds, config_rx);
    if app_state.mouse_capture_enabled() {
        let _ = apply_terminal_mouse_capture(false);
        app_state.set_mouse_capture_enabled(false);
    }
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

fn mouse_capture_enabled() -> bool {
    std::env::var("TUXEDO_MOUSE_CAPTURE")
        .ok()
        .is_some_and(|v| matches_bool_on(&v))
}

fn matches_bool_on(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn apply_tui_startup_defaults(app: &mut App) {
    app.set_context_filter(Some(DEFAULT_TUI_CONTEXT.to_string()));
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
    println!("usage: tuxedo [FILE]                 launch the TUI");
    println!("       tuxedo <command> [args]       run a one-shot command");
    println!("       tuxedo update");
    println!();
    println!("Without FILE or a command, opens ./todo.txt if present; otherwise");
    println!("prompts to create ./todo.txt here or open a sample todo.txt, in");
    println!("the interactive TUI.");
    println!();
    println!("Inside the TUI, press `s` to expose a phone-friendly capture");
    println!("endpoint on your LAN and show a QR code for it. Captures land");
    println!("in a sibling inbox.txt that the TUI merges on the next poll.");
    println!();
    println!("Commands (task numbers are 1-based file lines, as shown by `list`):");
    println!("  add, a TEXT...            add a task (natural-language dates supported)");
    println!("  append, app N TEXT...     append text to task N");
    println!("  prepend, prep N TEXT...   prepend text to task N");
    println!("  replace N TEXT...         replace task N");
    println!("  pri, p N PRIORITY         set priority 1-9 or A-Z on task N");
    println!("  depri, dp N...            remove priority from task N");
    println!("  done, do N...             mark task N complete");
    println!("  del, rm N [TERM]          delete task N (prompts; -f to force), or remove TERM");
    println!("  archive                   move completed tasks to done.txt");
    println!("  list, ls [TERM...]        list tasks (TERM: +project @context or text)");
    println!("  listall, lsa [TERM...]    list todo.txt and done.txt");
    println!("  listpri, lsp [PRIORITY]   list prioritized tasks");
    println!("  listproj, lsprj           list +projects");
    println!("  listcon, lsc              list @contexts");
    println!("  projects-ai plan|apply    plan/apply Terra task organization");
    println!("  projects-ai refresh [JSON] stage Terra portfolio suggestions");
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
    println!("  TODO_DIR     directory holding todo.txt / done.txt");
    println!("  TODO_FILE    path to the todo file (default $TODO_DIR/todo.txt)");
    println!("  DONE_FILE    path to the archive file (default sibling done.txt)");
}

fn run(
    mut terminal: DefaultTerminal,
    app: &mut App,
    keybinds: &KeyBindings,
    config_rx: Option<mpsc::Receiver<()>>,
) -> Result<()> {
    let mut dirty = true;
    while !app.should_quit {
        // Pick up midnight rollover so threshold-hidden tasks reveal
        // themselves without requiring an app restart.
        if app.refresh_today(chrono::Local::now().format("%Y-%m-%d").to_string()) {
            dirty = true;
        }
        // Drain the startup archive loader (and pick up external edits to
        // done.txt). Non-blocking: the first frame can render todo.txt
        // before the archive read completes.
        if app.poll_archive() {
            dirty = true;
        }
        // Pick up the update-check result so the status-bar indicator can
        // appear without waiting for a keystroke.
        if app.poll_update_check() {
            dirty = true;
        }
        if app.poll_ai_projects() {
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
                    if let Some(path) = app.take_pending_editor_path() {
                        let mouse_capture = app.mouse_capture_enabled();
                        if let Err(error) = open_path_in_editor(&path, mouse_capture) {
                            app.flash(format!("note editor failed: {error}"));
                        }
                        // The alternate screen was recreated, so invalidate
                        // ratatui's cached terminal contents before redraw.
                        terminal.clear()?;
                    }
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
                    if handle_mouse(app, mouse, area) {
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

fn open_path_in_editor(path: &std::path::Path, mouse_capture: bool) -> Result<()> {
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "nvim".to_string());
    let parts = parse_editor_command(&editor)?;
    let (program, args) = parts
        .split_first()
        .ok_or_else(|| anyhow::anyhow!("VISUAL/EDITOR is empty"))?;

    if mouse_capture {
        let _ = apply_terminal_mouse_capture(false);
    }
    ratatui::restore();
    let status = std::process::Command::new(program)
        .args(args)
        .arg(path)
        .status()
        .with_context(|| format!("failed to launch editor `{program}`"));

    // Always restore the TUI before propagating editor launch/exit errors.
    ratatui::crossterm::terminal::enable_raw_mode()?;
    ratatui::crossterm::execute!(
        io::stdout(),
        ratatui::crossterm::terminal::EnterAlternateScreen,
        ratatui::crossterm::cursor::Hide
    )?;
    if mouse_capture {
        apply_terminal_mouse_capture(true)?;
    }

    let status = status?;
    if !status.success() {
        anyhow::bail!("editor exited with {status}");
    }
    Ok(())
}

/// Split VISUAL/EDITOR without invoking a shell. Supports the quoting needed
/// for common values such as `code --wait` and paths containing spaces while
/// avoiding shell expansion or command substitution.
fn parse_editor_command(value: &str) -> Result<Vec<String>> {
    #[derive(Clone, Copy)]
    enum Quote {
        None,
        Single,
        Double,
    }
    let mut quote = Quote::None;
    let mut escaped = false;
    let mut token_started = false;
    let mut current = String::new();
    let mut parts = Vec::new();
    for ch in value.chars() {
        if escaped {
            current.push(ch);
            token_started = true;
            escaped = false;
            continue;
        }
        match quote {
            Quote::Single => {
                if ch == '\'' {
                    quote = Quote::None;
                } else {
                    current.push(ch);
                }
                token_started = true;
            }
            Quote::Double => match ch {
                '"' => quote = Quote::None,
                '\\' => escaped = true,
                _ => current.push(ch),
            },
            Quote::None => match ch {
                '\'' => {
                    quote = Quote::Single;
                    token_started = true;
                }
                '"' => {
                    quote = Quote::Double;
                    token_started = true;
                }
                '\\' => {
                    escaped = true;
                    token_started = true;
                }
                _ if ch.is_whitespace() => {
                    if token_started {
                        parts.push(std::mem::take(&mut current));
                        token_started = false;
                    }
                }
                _ => {
                    current.push(ch);
                    token_started = true;
                }
            },
        }
    }
    if escaped || !matches!(quote, Quote::None) {
        anyhow::bail!("malformed quotes in VISUAL/EDITOR");
    }
    if token_started {
        parts.push(current);
    }
    if parts.first().is_none_or(|program| program.is_empty()) {
        anyhow::bail!("VISUAL/EDITOR is empty");
    }
    Ok(parts)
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
    match app.mode {
        Mode::Insert => handle_insert(app, key),
        Mode::Search => handle_search(app, key),
        Mode::Help => handle_help(app, key),
        Mode::Settings => handle_settings(app, key),
        Mode::PromptProject | Mode::PromptContext | Mode::PromptSaveFilter => {
            handle_prompt(app, key)
        }
        Mode::PickProject | Mode::PickContext | Mode::PickSavedFilter => handle_pick(app, key),
        Mode::PickTheme => handle_pick_theme(app, key),
        Mode::ProjectDashboard => handle_project_dashboard(app, key),
        Mode::ProjectEdit => handle_project_edit(app, key),
        Mode::CommandPalette => handle_command_palette(app, key),
        Mode::Share => handle_share(app, key),
        Mode::Welcome => handle_welcome(app, key),
        Mode::Normal | Mode::Visual => handle_normal(app, key, keybinds),
    }
}

fn handle_mouse(app: &mut App, mouse: MouseEvent, screen: Rect) -> bool {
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

    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            handle_click(app, mouse.column, mouse.row, screen)
        }
        MouseEventKind::ScrollUp => handle_scroll(app, false),
        MouseEventKind::ScrollDown => handle_scroll(app, true),
        _ => false,
    }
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
        Mode::PromptProject | Mode::PromptContext if app.autocomplete_visible() => {
            app.autocomplete_step(down);
            true
        }
        Mode::PickProject | Mode::PickContext | Mode::PickSavedFilter => {
            app.pick_step(down);
            true
        }
        Mode::ProjectDashboard => {
            app.project_dashboard_step(if down { 3 } else { -3 });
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
        Mode::ProjectDashboard => handle_project_dashboard_click(app, x, y, screen),
        Mode::ProjectEdit => {
            // The project editor is keyboard-first once opened; clicking
            // outside cancels back to the dashboard instead of leaking the
            // click through to the task list beneath it.
            let editor = ui::prompt_rect(screen);
            if !ui::contains(editor, x, y) {
                app.cancel_project_edit();
            }
            true
        }
        Mode::Insert => handle_insert_click(app, x, y, screen),
        Mode::PromptProject | Mode::PromptContext | Mode::PromptSaveFilter => {
            handle_prompt_click(app, x, y, screen)
        }
        Mode::Normal
        | Mode::Visual
        | Mode::PickProject
        | Mode::PickContext
        | Mode::PickSavedFilter
        | Mode::Search => handle_main_click(app, x, y, screen),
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

    if let Some(right) = areas.right
        && app.project_display_for_filter().is_some()
        && ui::project::hit_compact(right, x, y).is_some()
    {
        app.open_project_dashboard();
        return true;
    }

    if !ui::contains(areas.center, x, y) {
        return false;
    }
    let hit = match app.view() {
        View::List => ui::list::hit_cursor(areas.center, app, x, y),
        View::Archive => ui::archive::hit_cursor(areas.center, app, x, y),
    };
    if let Some(cursor) = hit {
        app.cursor = cursor;
        app.clamp_cursor();
        return true;
    }
    false
}

fn apply_filter_hit(app: &mut App, hit: ui::filters::FilterHit) {
    if app.view() != View::List {
        app.set_view(View::List);
    }
    match hit {
        ui::filters::FilterHit::Project(name) => {
            // Project rows are entry points, not just filters: the first
            // click must reveal the Big Picture even when the persisted
            // detail-pane preference is off.
            app.set_project_filter(Some(name));
            app.open_project_dashboard();
        }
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
    let dlg = ui::insert_dialog_rect(screen, areas.center);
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
                let done = cli::done_path(&sample);
                let body = std::fs::read_to_string(&sample).unwrap_or_default();
                app.open_file(sample, done, body);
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
                app.draft_insert_char(c);
                DraftEffect::TextChanged
            }
            EditAction::DeleteBackward => {
                app.draft_backspace();
                DraftEffect::TextChanged
            }
            EditAction::DeleteForward => {
                app.draft_delete_forward();
                DraftEffect::TextChanged
            }
            EditAction::DeleteWordBackward => {
                app.draft_delete_word_backward();
                DraftEffect::TextChanged
            }
            EditAction::DeleteWordForward => {
                app.draft_delete_word_forward();
                DraftEffect::TextChanged
            }
            EditAction::KillToStart => {
                app.draft_kill_to_start();
                DraftEffect::TextChanged
            }
            EditAction::KillToEnd => {
                app.draft_kill_to_end();
                DraftEffect::TextChanged
            }
            EditAction::MoveLeft => {
                app.draft_left();
                DraftEffect::CursorMoved
            }
            EditAction::MoveRight => {
                app.draft_right();
                DraftEffect::CursorMoved
            }
            EditAction::MoveHome => {
                app.draft_home();
                DraftEffect::CursorMoved
            }
            EditAction::MoveEnd => {
                app.draft_end();
                DraftEffect::CursorMoved
            }
            EditAction::MoveWordForward => {
                app.draft_word_forward();
                DraftEffect::CursorMoved
            }
            EditAction::MoveWordBackward => {
                app.draft_word_backward();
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

fn handle_insert_normal(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Enter => {
            let outcome = if app.selection.editing().is_some() {
                app.save_edit();
                AddOutcome::Saved
            } else {
                app.add_from_draft()
            };
            if !matches!(outcome, AddOutcome::Parsed) {
                app.mode = Mode::Normal;
                app.draft_clear();
                app.selection.exit_edit();
            }
        }
        KeyCode::Esc => {
            app.mode = Mode::Normal;
            app.draft_clear();
            app.selection.exit_edit();
        }
        KeyCode::Char('h') | KeyCode::Left => app.draft_left(),
        KeyCode::Char('l') | KeyCode::Right => app.draft_right(),
        KeyCode::Char('w') if app.chord.consume('d') => app.draft_delete_word_forward(),
        KeyCode::Char('w') if app.chord.consume('c') => {
            app.draft_delete_word_forward();
            app.draft.set_input_mode(DialogInputMode::Insert);
        }
        KeyCode::Char('w') => app.draft_word_forward(),
        KeyCode::Char('b') => app.draft_word_backward(),
        KeyCode::Char('e') => app.draft_word_end(),
        KeyCode::Char('d') => app.chord.arm('d'),
        KeyCode::Char('c') => app.chord.arm('c'),
        KeyCode::Char('x') => app.draft_delete_forward(),
        KeyCode::Char('i') => app.draft.set_input_mode(DialogInputMode::Insert),
        KeyCode::Char('a') => {
            app.draft_right();
            app.draft.set_input_mode(DialogInputMode::Insert);
        }
        KeyCode::Char('A') => {
            app.draft_end();
            app.draft.set_input_mode(DialogInputMode::Insert);
        }
        _ => {}
    }
}

fn handle_insert(app: &mut App, key: KeyEvent) {
    if app.draft.input_mode() == DialogInputMode::Normal {
        handle_insert_normal(app, key);
        return;
    }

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

    // Autocomplete bindings take precedence only while the popup is visible.
    // Tab/Enter accept and suppress it until the next text mutation. Esc
    // dismisses it but leaves Insert mode intact; a second Esc enters Normal.
    if app.autocomplete_visible() {
        match key.code {
            KeyCode::Tab | KeyCode::Enter => {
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

    match key.code {
        KeyCode::Esc => {
            app.draft.set_input_mode(DialogInputMode::Normal);
        }
        KeyCode::Enter => {
            let outcome = if app.selection.editing().is_some() {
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
                app.draft_clear();
                app.selection.exit_edit();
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

fn handle_project_dashboard(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => app.close_project_dashboard(),
        KeyCode::Char('j') | KeyCode::Down => app.project_dashboard_step(1),
        KeyCode::Char('k') | KeyCode::Up => app.project_dashboard_step(-1),
        KeyCode::Char('g') => app.begin_project_goal_edit(),
        KeyCode::Char('S') => app.begin_project_start_edit(),
        KeyCode::Char('t') => app.begin_project_target_edit(),
        KeyCode::Char('n') => app.begin_project_node_add(),
        KeyCode::Char('e') | KeyCode::Enter => app.begin_project_node_edit(),
        KeyCode::Char('s') => app.begin_project_node_start_edit(),
        KeyCode::Char('d') => app.begin_project_node_end_edit(),
        KeyCode::Char('<') => app.make_project_node_parallel(),
        KeyCode::Char('>') => app.chain_project_node_after_previous(),
        KeyCode::Char('A') => app.accept_project_suggestion(),
        KeyCode::Char('X') => app.dismiss_project_suggestion(),
        KeyCode::Char('a') => app.accept_project_node_suggestion(),
        KeyCode::Char('x') => app.dismiss_project_node_suggestion(),
        _ => {}
    }
}

fn handle_project_edit(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => app.cancel_project_edit(),
        KeyCode::Enter => app.save_project_edit(),
        _ => {
            apply_to_draft(app, key);
        }
    }
}

fn handle_project_dashboard_click(app: &mut App, x: u16, y: u16, screen: Rect) -> bool {
    let Some(project) = app.project_display_for_dashboard() else {
        app.close_project_dashboard();
        return true;
    };
    let area = ui::frame_areas(screen, app).body;
    let Some(hit) = ui::project::hit_dashboard(
        area,
        &project,
        app.project_dashboard_cursor(),
        app.project_dashboard_scroll(),
        x,
        y,
    ) else {
        return false;
    };
    match hit {
        ui::project::ProjectHit::Open => {}
        ui::project::ProjectHit::EditGoal => app.begin_project_goal_edit(),
        ui::project::ProjectHit::EditStart => app.begin_project_start_edit(),
        ui::project::ProjectHit::EditTarget => app.begin_project_target_edit(),
        ui::project::ProjectHit::AddNode => app.begin_project_node_add(),
        ui::project::ProjectHit::SelectNode(cursor) => app.set_project_dashboard_cursor(cursor),
        ui::project::ProjectHit::EditNodeTitle(cursor) => {
            app.set_project_dashboard_cursor(cursor);
            app.begin_project_node_edit();
        }
        ui::project::ProjectHit::EditNodeStart(cursor) => {
            app.set_project_dashboard_cursor(cursor);
            app.begin_project_node_start_edit();
        }
        ui::project::ProjectHit::EditNodeEnd(cursor) => {
            app.set_project_dashboard_cursor(cursor);
            app.begin_project_node_end_edit();
        }
        ui::project::ProjectHit::AcceptProject => app.accept_project_suggestion(),
        ui::project::ProjectHit::DismissProject => app.dismiss_project_suggestion(),
        ui::project::ProjectHit::AcceptNode => app.accept_project_node_suggestion(),
        ui::project::ProjectHit::DismissNode => app.dismiss_project_node_suggestion(),
    }
    true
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
        KeyCode::Esc => {
            app.draft.suppress_autocomplete();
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
                Mode::PromptProject => app.add_project_to_current(&value),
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
    SetPriority(char),
}

/// Map a single keystroke to a normal-mode command. Returns `None` when the
/// keystroke is the *first* press of a chord (e.g. `g` of `gg`) or unknown —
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

    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl {
        return match key.code {
            KeyCode::Char('d') => Some(NormalCommand::Action(Action::HalfPageDown)),
            KeyCode::Char('u') => Some(NormalCommand::Action(Action::HalfPageUp)),
            KeyCode::Char('p') => Some(NormalCommand::Action(Action::OpenCommandPalette)),
            _ => None,
        };
    }
    Some(match key.code {
        KeyCode::Char(c @ '1'..='9') => return Some(NormalCommand::SetPriority(c)),
        KeyCode::Char('P') => return Some(NormalCommand::SetPriority('P')),
        KeyCode::Char('W') => return Some(NormalCommand::SetPriority('W')),
        KeyCode::Char('q') => NormalCommand::Action(Action::Quit),
        KeyCode::Char('j') | KeyCode::Down => NormalCommand::Action(Action::CursorDown),
        KeyCode::Char('k') | KeyCode::Up => NormalCommand::Action(Action::CursorUp),
        KeyCode::Char('G') => NormalCommand::Action(Action::CursorBottom),
        // First 'g' arms the chord; second 'g' fires CursorTop.
        KeyCode::Char('g') if app.chord.toggle('g') => NormalCommand::Action(Action::CursorTop),
        KeyCode::Char('n') => NormalCommand::Action(Action::BeginAdd),
        KeyCode::Char('r') => NormalCommand::Action(Action::Reschedule),
        KeyCode::Char('a') => NormalCommand::Action(Action::ToggleArchiveView),
        KeyCode::Char('l') => NormalCommand::Action(Action::GoList),
        KeyCode::Char('e') => NormalCommand::Action(Action::BeginEdit),
        KeyCode::Char('i') => NormalCommand::Action(Action::BeginEditInsert),
        KeyCode::Char('o') => NormalCommand::Action(Action::OpenNote),
        KeyCode::Char('O') => NormalCommand::Action(Action::CreateOrOpenNote),
        KeyCode::Char('x') => NormalCommand::Action(Action::ToggleComplete),
        // 'dd' chord. First press arms; second fires.
        KeyCode::Char('d') if app.chord.toggle('d') => NormalCommand::Action(Action::Delete),
        // 'yy' chord copies the whole line; 'yb' (after 'y' is armed) copies
        // the body only. Plain 'y' just arms the leader.
        KeyCode::Char('y') if app.chord.toggle('y') => NormalCommand::Action(Action::CopyLine),
        KeyCode::Char('b') if app.chord.consume('y') => NormalCommand::Action(Action::CopyBody),
        KeyCode::Char('p') => {
            // After 'f' arms, 'fp' opens the project picker. Otherwise plain
            // 'p' cycles priority.
            if app.chord.consume('f') {
                NormalCommand::Action(Action::PickProject)
            } else {
                NormalCommand::Action(Action::CyclePriority)
            }
        }
        KeyCode::Char('c') => {
            if app.chord.consume('f') {
                NormalCommand::Action(Action::PickContext)
            } else {
                NormalCommand::Action(Action::BeginPromptContext)
            }
        }
        KeyCode::Char('/') => NormalCommand::Action(Action::BeginSearch),
        KeyCode::Char('?') => NormalCommand::Action(Action::OpenHelp),
        KeyCode::Char(',') => NormalCommand::Action(Action::OpenSettings),
        KeyCode::Char(':') => NormalCommand::Action(Action::OpenCommandPalette),
        KeyCode::Char('u') => NormalCommand::Action(Action::Undo),
        KeyCode::Char('v') => NormalCommand::Action(Action::ToggleVisual),
        KeyCode::Char(' ') => NormalCommand::Action(Action::ToggleSelected),
        KeyCode::Char('A') => NormalCommand::Action(Action::ArchiveCompleted),
        // First 'f' arms the leader; a second 'f' (`ff`) opens the saved-
        // search picker. Mirrors the `fp`/`fc` pattern below.
        KeyCode::Char('f') => {
            if app.chord.consume('f') {
                NormalCommand::Action(Action::PickSavedFilter)
            } else {
                NormalCommand::Action(Action::ArmF)
            }
        }
        KeyCode::Char('s') => {
            // `fs` saves the active search; plain 's' opens the share QR.
            if app.chord.consume('f') {
                NormalCommand::Action(Action::SaveCurrentFilter)
            } else {
                NormalCommand::Action(Action::OpenShare)
            }
        }
        KeyCode::Char('S') => NormalCommand::Action(Action::CycleSort),
        KeyCode::Char('+') => NormalCommand::Action(Action::BeginPromptProject),
        KeyCode::Char('[') => NormalCommand::Action(Action::ToggleLeftPane),
        KeyCode::Char(']') => NormalCommand::Action(Action::ToggleRightPane),
        KeyCode::Char('T') => NormalCommand::Action(Action::OpenThemePicker),
        KeyCode::Char('D') => NormalCommand::Action(Action::CycleDensity),
        KeyCode::Enter if app.filter().project.is_some() => {
            NormalCommand::Action(Action::OpenProjectDashboard)
        }
        KeyCode::Char('L') => NormalCommand::Action(Action::ToggleLineNum),
        KeyCode::Char('H') => NormalCommand::Action(Action::ToggleShowDone),
        KeyCode::Char('F') => NormalCommand::Action(Action::ToggleShowFuture),
        KeyCode::Char('C') => NormalCommand::Action(Action::SyncCalendar),
        KeyCode::Char('V') => NormalCommand::Action(Action::SyncTasksSite),
        KeyCode::Char('\\') => NormalCommand::Action(Action::ToggleMouseCapture),
        KeyCode::Esc => NormalCommand::Action(Action::EscapeStack),
        _ => return None,
    })
}

fn apply_action(app: &mut App, action: Action) {
    // Archive view is read-only with two exceptions: `x` un-archives the
    // row at the cursor, `dd` permanently removes it from done.txt. Other
    // mutating actions flash a hint and abort. Navigation, view-switch,
    // theme/density/layout toggles, and overlays (help/settings) fall
    // through to the normal handler below.
    if app.view() == View::Archive {
        match action {
            Action::ToggleComplete => {
                if let Some(idx) = app.cur_abs() {
                    app.unarchive(idx);
                }
                return;
            }
            Action::Delete => {
                if let Some(idx) = app.cur_abs() {
                    app.archive_delete(idx);
                }
                return;
            }
            Action::BeginAdd
            | Action::BeginEdit
            | Action::BeginEditInsert
            | Action::CyclePriority
            | Action::ToggleVisual
            | Action::ToggleSelected
            | Action::BeginSearch
            | Action::BeginPromptProject
            | Action::BeginPromptContext
            | Action::PickProject
            | Action::PickContext
            | Action::PickSavedFilter
            | Action::SaveCurrentFilter
            | Action::CycleSort
            | Action::ToggleShowDone
            | Action::ToggleShowFuture
            | Action::Undo => {
                app.flash("read-only in archive");
                return;
            }
            _ => {}
        }
    }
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
            app.draft_clear();
            app.selection.exit_edit();
        }
        Action::BeginEdit => {
            if let Some(abs) = app.cur_abs()
                && let Some(raw) = app.task_raw(abs)
            {
                app.selection.enter_edit(abs);
                app.draft_set(raw);
                app.mode = Mode::Insert;
            }
        }
        Action::BeginEditInsert => {
            if let Some(abs) = app.cur_abs()
                && let Some(raw) = app.task_raw(abs)
            {
                app.selection.enter_edit(abs);
                app.draft_set_insert(raw);
                app.mode = Mode::Insert;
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
        Action::GoList => app.set_view(View::List),
        Action::ToggleArchiveView => {
            let next = if app.view() == View::Archive {
                View::List
            } else {
                View::Archive
            };
            app.set_view(next);
        }
        Action::ArchiveCompleted => {
            if app.view() == View::Archive {
                app.flash("already in archive");
            } else if app.has_completed_tasks() {
                app.archive_completed();
            } else {
                app.flash("no completed tasks to archive");
            }
        }
        Action::ArmF => app.chord.arm('f'),
        Action::PickProject => app.enter_pick_project(),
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
        Action::AiOrganizeProjects => app.organize_projects_with_ai(),
        Action::AiRefreshPortfolio => app.refresh_project_portfolio_with_ai(),
        Action::OpenProjectDashboard => app.open_project_dashboard(),
        Action::BeginPromptProject => {
            app.mode = Mode::PromptProject;
            app.draft_clear();
        }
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
        Action::OpenNote => app.open_note_for_current(),
        Action::CreateOrOpenNote => app.create_or_open_note_for_current(),
        Action::SyncCalendar => app.sync_gcal_now(),
        Action::SyncTasksSite => app.sync_site_now(),
        Action::ToggleMouseCapture => toggle_mouse_capture(app),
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
            let has_pc = app.filter().project.is_some() || app.filter().context.is_some();
            let has_search = !app.filter().search.is_empty();
            if has_pc {
                app.set_project_filter(None);
                app.set_context_filter(None);
            } else if has_search {
                app.draft_clear();
                app.clear_search();
            } else if !app.selection.is_empty() {
                app.selection.clear();
            } else if app.mode == Mode::Visual {
                app.mode = Mode::Normal;
            } else if app.view() != View::List {
                app.set_view(View::List);
            }
        }
        // Opens to insert mode just like i/e but with the calendar open and the cursor on the calendar
        // If there is a due date, the cursor begins on the current due date
        // If there is no due date, the cursor begins on today
        // Enter/escape takes the user back to insert mode on the task
        Action::Reschedule => {
            if let Some(abs) = app.cur_abs()
                && let Some(raw) = app.task_raw(abs)
            {
                app.selection.enter_edit(abs);
                app.draft_set_insert(raw);
                app.mode = Mode::Insert;
                app.open_calendar(CalendarTarget::Due);
            }
        }
    }
}

fn toggle_mouse_capture(app: &mut App) {
    let enabled = !app.mouse_capture_enabled();
    match apply_terminal_mouse_capture(enabled) {
        Ok(()) => {
            app.set_mouse_capture_enabled(enabled);
            app.flash(if enabled {
                "mouse capture on"
            } else {
                "mouse capture off; drag select enabled"
            });
        }
        Err(e) => app.flash(format!("mouse capture failed: {e}")),
    }
}

fn handle_normal(app: &mut App, key: KeyEvent, keybinds: &KeyBindings) {
    if let Some(command) = resolve_normal_key(app, key, keybinds) {
        match command {
            NormalCommand::Action(action) => apply_action(app, action),
            NormalCommand::SetPriority(priority) => {
                if app.view() == View::Archive {
                    app.flash("read-only in archive");
                } else if let Some(abs) = app.cur_abs() {
                    let same_special_priority = matches!(priority, 'P' | 'W')
                        && app
                            .tasks()
                            .get(abs)
                            .is_some_and(|task| task.priority == Some(priority));
                    if same_special_priority {
                        app.clear_priority(abs);
                    } else {
                        app.set_priority(abs, priority);
                    }
                }
            }
        }
    }
    app.clamp_cursor();
}

fn copy_current_task(app: &mut App, body_only: bool) {
    let Some(raw) = app.cur_task().map(|t| t.raw.clone()) else {
        return;
    };
    let payload = if body_only {
        todo::body_only(&raw)
    } else {
        raw
    };
    match clipboard::copy(&payload) {
        Ok(()) => app.flash(if body_only { "copied (body)" } else { "copied" }),
        Err(e) => app.flash(format!("copy failed: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
    use tuxedo::app::{Density, Sort};
    use tuxedo::config::Config;
    use tuxedo::project_plan::{ProjectCatalog, ProjectPlan, ProposalState};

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
    fn note_keys_resolve_to_note_actions() {
        let mut app = build_app();
        assert_eq!(resolve(&mut app, key('o')), Some(cmd(Action::OpenNote)));
        assert_eq!(
            resolve(&mut app, key('O')),
            Some(cmd(Action::CreateOrOpenNote))
        );
    }

    #[test]
    fn editor_command_parser_supports_args_without_shell_expansion() {
        assert_eq!(
            parse_editor_command(r#"code --wait "profile name" 'literal $HOME'"#)
                .expect("valid editor command"),
            vec!["code", "--wait", "profile name", "literal $HOME"]
        );
        assert!(parse_editor_command("code 'unterminated").is_err());
        assert!(parse_editor_command("   ").is_err());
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
    fn tui_startup_defaults_to_paul_context_filter() {
        let mut app = build_app_with_body("mine @Paul\nother @Tanishq\nuncategorized\n");

        apply_tui_startup_defaults(&mut app);

        assert_eq!(app.filter().context.as_deref(), Some("Paul"));
        assert_eq!(app.visible_indices().len(), 1);
        let abs = app.visible_indices()[0];
        assert!(app.tasks()[abs].raw.contains("@Paul"));
    }

    #[test]
    fn escape_clears_startup_context_filter() {
        let mut app = build_app_with_body("mine @Paul\nother @Tanishq\n");
        apply_tui_startup_defaults(&mut app);

        apply_action(&mut app, Action::EscapeStack);

        assert_eq!(app.filter().context, None);
        assert_eq!(app.visible_indices().len(), 2);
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
        assert_eq!(
            resolve(&mut app, ctrl('d')),
            Some(cmd(Action::HalfPageDown)),
        );
        assert_eq!(resolve(&mut app, key('n')), Some(cmd(Action::BeginAdd)),);
        assert_eq!(
            resolve(&mut app, key('a')),
            Some(cmd(Action::ToggleArchiveView)),
        );
        assert_eq!(
            resolve(&mut app, key('A')),
            Some(cmd(Action::ArchiveCompleted)),
        );
        assert_eq!(resolve(&mut app, key('S')), Some(cmd(Action::CycleSort)),);
        assert_eq!(resolve(&mut app, key('C')), Some(cmd(Action::SyncCalendar)),);
        assert_eq!(
            resolve(&mut app, key('V')),
            Some(cmd(Action::SyncTasksSite)),
        );
        assert_eq!(
            resolve(&mut app, key('\\')),
            Some(cmd(Action::ToggleMouseCapture)),
        );
    }

    #[test]
    fn mouse_capture_env_accepts_only_explicit_on_values() {
        assert!(matches_bool_on("1"));
        assert!(matches_bool_on("true"));
        assert!(matches_bool_on("YES"));
        assert!(matches_bool_on(" on "));
        assert!(!matches_bool_on(""));
        assert!(!matches_bool_on("0"));
        assert!(!matches_bool_on("false"));
        assert!(!matches_bool_on("anything"));
    }

    #[test]
    fn custom_keybinds_override_builtins() {
        let mut app = build_app();
        let keybinds = KeyBindings::parse("[normal]\nopen_help = \"q\"\n");
        assert_eq!(
            resolve_normal_key(&mut app, key('q'), &keybinds),
            Some(cmd(Action::OpenHelp))
        );
        assert_eq!(
            resolve_normal_key(&mut app, ctrl('d'), &keybinds),
            Some(cmd(Action::HalfPageDown)),
        );
        assert_eq!(
            resolve_normal_key(&mut app, key('n'), &keybinds),
            Some(cmd(Action::BeginAdd)),
        );
        assert_eq!(
            resolve_normal_key(&mut app, key('r'), &keybinds),
            Some(cmd(Action::Reschedule)),
        );
        assert_eq!(
            resolve_normal_key(&mut app, key('a'), &keybinds),
            Some(cmd(Action::ToggleArchiveView)),
        );
        assert_eq!(
            resolve_normal_key(&mut app, key('A'), &keybinds),
            Some(cmd(Action::ArchiveCompleted)),
        );
        assert_eq!(
            resolve_normal_key(&mut app, key('S'), &keybinds),
            Some(cmd(Action::CycleSort)),
        );
    }

    #[test]
    fn capital_a_archives_only_when_completed_tasks_exist() {
        // No completed tasks → flash, no archive write.
        let mut app = build_app_with_archive("a\nb\nc\n", None);
        apply_action(&mut app, Action::ArchiveCompleted);
        assert_eq!(app.flash_active(), Some("no completed tasks to archive"));
        assert_eq!(app.tasks().len(), 3);

        // One completed task → archive_completed runs.
        let mut app = build_app_with_archive("x 2026-05-08 done one\nb\n", None);
        apply_action(&mut app, Action::ArchiveCompleted);
        assert_eq!(app.tasks().len(), 1, "completed task must be archived");
    }

    #[test]
    fn lowercase_l_returns_to_list_from_any_view() {
        let mut app = build_app_with_archive("a\n", Some("x 2026-05-02 2026-04-02 done\n"));
        app.set_view(View::Archive);
        apply_action(&mut app, Action::GoList);
        assert_eq!(app.view(), View::List);
    }

    #[test]
    fn lowercase_a_toggles_archive_view() {
        let mut app = build_app_with_archive("a\n", Some("x 2026-05-02 2026-04-02 done\n"));
        assert_eq!(app.view(), View::List);
        apply_action(&mut app, Action::ToggleArchiveView);
        assert_eq!(app.view(), View::Archive);
        apply_action(&mut app, Action::ToggleArchiveView);
        assert_eq!(app.view(), View::List);
    }

    #[test]
    fn gg_chord_only_fires_on_second_press() {
        let mut app = build_app();
        // First 'g' arms the chord but produces no action.
        assert_eq!(resolve(&mut app, key('g')), None);
        // Second 'g' fires.
        assert_eq!(resolve(&mut app, key('g')), Some(cmd(Action::CursorTop)));
    }

    #[test]
    fn fp_chord_routes_to_pick_project() {
        let mut app = build_app();
        // 'f' arms the leader.
        assert_eq!(resolve(&mut app, key('f')), Some(cmd(Action::ArmF)));
        apply_action(&mut app, Action::ArmF);
        // 'p' after armed 'f' picks project, not cycles priority.
        assert_eq!(resolve(&mut app, key('p')), Some(cmd(Action::PickProject)));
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
    fn number_key_resolves_to_numeric_priority() {
        let mut app = build_app();
        assert_eq!(
            resolve(&mut app, key('1')),
            Some(NormalCommand::SetPriority('1'))
        );
        assert_eq!(
            resolve(&mut app, key('9')),
            Some(NormalCommand::SetPriority('9'))
        );
        assert_eq!(
            resolve(&mut app, key('P')),
            Some(NormalCommand::SetPriority('P'))
        );
        assert_eq!(
            resolve(&mut app, key('W')),
            Some(NormalCommand::SetPriority('W'))
        );
    }

    #[test]
    fn number_key_sets_priority_on_highlighted_task() {
        let mut app = build_app_with_body("alpha\nbeta\ngamma\n");
        app.prefs.sort = Sort::Due;
        app.recompute_visible();
        app.cursor = 1;

        handle_normal(&mut app, key('2'), &KeyBindings::default());

        assert_eq!(app.prefs.sort, Sort::Due);
        assert_eq!(app.tasks()[1].priority, Some('2'));
        assert_eq!(app.tasks()[1].raw, "(2) beta");
        assert_eq!(app.visible_indices(), &[1, 0, 2]);
        assert_eq!(app.cursor, 0);
    }

    #[test]
    fn w_key_sets_waiting_priority_at_bottom_of_due_sort() {
        let mut app = build_app_with_body("alpha due:2026-05-06\nbeta due:2026-05-06\ngamma\n");
        app.prefs.sort = Sort::Due;
        app.recompute_visible();
        app.cursor = 0;

        handle_normal(&mut app, key('W'), &KeyBindings::default());

        assert_eq!(app.prefs.sort, Sort::Due);
        assert_eq!(app.tasks()[0].priority, Some('W'));
        assert_eq!(app.tasks()[0].raw, "(W) alpha due:2026-05-06");
        assert_eq!(app.visible_indices(), &[1, 2, 0]);
        assert_eq!(app.cursor, 2);
    }

    #[test]
    fn w_key_clears_existing_waiting_priority() {
        let mut app = build_app_with_body("(W) alpha due:2026-05-06\nbeta due:2026-05-06\ngamma\n");
        app.prefs.sort = Sort::Due;
        app.recompute_visible();
        app.cursor = 2;

        handle_normal(&mut app, key('W'), &KeyBindings::default());

        assert_eq!(app.tasks()[0].priority, None);
        assert_eq!(app.tasks()[0].raw, "alpha due:2026-05-06");
        assert_eq!(app.visible_indices(), &[0, 1, 2]);
        assert_eq!(app.cursor, 0);
    }

    #[test]
    fn capital_p_sets_pending_priority_above_waiting_in_due_sort() {
        let mut app = build_app_with_body(
            "alpha due:2026-05-06\nbeta due:2026-05-06\n(W) waiting due:2026-05-06\ngamma\n",
        );
        app.prefs.sort = Sort::Due;
        app.recompute_visible();
        app.cursor = 0;

        handle_normal(&mut app, key('P'), &KeyBindings::default());

        assert_eq!(app.prefs.sort, Sort::Due);
        assert_eq!(app.tasks()[0].priority, Some('P'));
        assert_eq!(app.tasks()[0].raw, "(P) alpha due:2026-05-06");
        assert_eq!(app.visible_indices(), &[1, 3, 0, 2]);
        assert_eq!(app.cursor, 2);
    }

    #[test]
    fn capital_p_clears_existing_pending_priority() {
        let mut app = build_app_with_body(
            "(P) alpha due:2026-05-06\nbeta due:2026-05-06\n(W) waiting due:2026-05-06\ngamma\n",
        );
        app.prefs.sort = Sort::Due;
        app.recompute_visible();
        app.cursor = 2;

        handle_normal(&mut app, key('P'), &KeyBindings::default());

        assert_eq!(app.tasks()[0].priority, None);
        assert_eq!(app.tasks()[0].raw, "alpha due:2026-05-06");
        assert_eq!(app.visible_indices(), &[0, 1, 3, 2]);
        assert_eq!(app.cursor, 0);
    }

    #[test]
    fn lowercase_p_still_cycles_priority() {
        let mut app = build_app_with_body("alpha\n");

        handle_normal(&mut app, key('p'), &KeyBindings::default());

        assert_eq!(app.tasks()[0].priority, Some('A'));
        assert_eq!(app.tasks()[0].raw, "(A) alpha");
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
    fn yy_chord_only_fires_on_second_press() {
        let mut app = build_app();
        // First 'y' arms the chord but produces no action.
        assert_eq!(resolve(&mut app, key('y')), None);
        // Second 'y' fires the line copy.
        assert_eq!(resolve(&mut app, key('y')), Some(cmd(Action::CopyLine)));
    }

    #[test]
    fn yb_chord_routes_to_copy_body() {
        let mut app = build_app();
        // 'y' arms the leader without firing.
        assert_eq!(resolve(&mut app, key('y')), None);
        // 'b' after armed 'y' copies the body.
        assert_eq!(resolve(&mut app, key('b')), Some(cmd(Action::CopyBody)));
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
    fn mouse_click_project_sidebar_filters_and_opens_dashboard() {
        let mut app = build_app_with_body("alpha +work\nbeta +home\ngamma +work\n");
        app.prefs.density = Density::Compact;
        app.prefs.layout.right = false;

        assert!(handle_click(&mut app, 1, 3, screen()));
        assert_eq!(app.filter().project.as_deref(), Some("work"));
        assert_eq!(app.visible_indices().len(), 2);
        assert_eq!(app.mode, Mode::ProjectDashboard);

        app.close_project_dashboard();
        apply_action(&mut app, Action::EscapeStack);
        assert_eq!(app.filter().project, None);
        assert_eq!(app.visible_indices().len(), 3);
    }

    #[test]
    fn mouse_click_catalog_only_suggestion_opens_empty_project_dashboard() {
        let mut app = build_app_with_body("alpha +work\n");
        let mut suggested = ProjectPlan::stub("Future");
        suggested.goal = "A grounded future outcome".into();
        suggested.proposal_state = ProposalState::Suggested;
        ProjectCatalog {
            projects: vec![ProjectPlan::stub("work"), suggested],
            ..ProjectCatalog::default()
        }
        .save(&app.file_path)
        .expect("save suggested project fixture");
        app.prefs.layout.right = false;

        // PROJECTS header is row 2, accepted +work is row 3, and the
        // catalog-only ◇+Future suggestion is row 4.
        assert!(handle_click(&mut app, 1, 4, screen()));
        assert_eq!(app.filter().project.as_deref(), Some("Future"));
        assert!(app.visible_indices().is_empty());
        assert_eq!(app.mode, Mode::ProjectDashboard);
        assert!(
            app.project_display_for_dashboard()
                .expect("suggested project dashboard")
                .suggested
        );

        handle_project_dashboard(&mut app, key('A'));
        assert_eq!(
            ProjectCatalog::load(&app.file_path)
                .expect("reload accepted project suggestion")
                .projects[1]
                .proposal_state,
            ProposalState::Accepted
        );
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
    fn mouse_click_archive_row_moves_cursor() {
        let mut app = build_app_with_archive(
            "a\n",
            Some("x 2026-05-01 2026-04-01 first\nx 2026-05-02 2026-04-02 second\n"),
        );
        app.prefs.density = Density::Compact;
        app.set_view(View::Archive);

        let areas = ui::frame_areas(screen(), &app);
        let body = ui::archive::body_area(areas.center);
        assert!(handle_click(
            &mut app,
            body.x.saturating_add(2),
            body.y.saturating_add(3),
            screen()
        ));
        assert_eq!(app.cursor, 1);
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
        let dlg = ui::insert_dialog_rect(screen(), areas.center);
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
        assert_eq!(task.contexts, vec!["Paul"]);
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
        );

        assert!(!changed);
        assert_eq!(app.tasks()[0].raw, "a");
    }

    /// Build an isolated App rooted in a fresh temp dir, optionally seeding
    /// done.txt and waiting for the startup loader to land.
    fn build_app_with_archive(todo_raw: &str, done_raw: Option<&str>) -> App {
        use std::time::{Duration, Instant};
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("tuxedo-bindings-{}-{}", std::process::id(), n));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test dir");
        let todo_path = dir.join("todo.txt");
        std::fs::write(&todo_path, todo_raw).expect("write todo.txt");
        if let Some(body) = done_raw {
            std::fs::write(dir.join("done.txt"), body).expect("write done.txt");
        }
        let mut app = App::new(
            todo_path,
            todo_raw.into(),
            "2026-05-06".into(),
            Config::default(),
        );
        if done_raw.is_some() {
            // Drain the startup archive loader so app.archive is populated.
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                let _ = app.poll_archive();
                if !app.archive().is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(!app.archive().is_empty(), "archive failed to load in time");
        }
        app
    }

    #[test]
    fn cursor_navigation_works_in_archive() {
        let mut app = build_app_with_archive(
            "a due:2026-05-04\nb due:2026-05-06\nc due:2026-05-08\n",
            Some("x 2026-05-01 2026-04-01 first\nx 2026-05-02 2026-04-02 second\n"),
        );
        app.set_view(View::Archive);
        assert_eq!(app.cursor, 0);
        apply_action(&mut app, Action::CursorDown);
        assert_eq!(app.cursor, 1, "Archive view must allow CursorDown");
        apply_action(&mut app, Action::CursorTop);
        assert_eq!(app.cursor, 0);
    }

    #[test]
    fn archive_x_unarchives_task_under_cursor() {
        let mut app = build_app_with_archive("a\n", Some("x 2026-05-02 2026-04-02 done one\n"));
        app.set_view(View::Archive);
        apply_action(&mut app, Action::ToggleComplete);
        assert_eq!(app.archive().len(), 0, "task must leave the archive");
        assert!(
            app.tasks()
                .iter()
                .any(|t| t.raw.contains("done one") && !t.done),
            "un-completed entry must rejoin live tasks"
        );
    }

    #[test]
    fn archive_dd_permanently_deletes_task_under_cursor() {
        let mut app = build_app_with_archive("a\n", Some("x 2026-05-02 2026-04-02 done one\n"));
        app.set_view(View::Archive);
        apply_action(&mut app, Action::Delete);
        assert_eq!(app.archive().len(), 0);
        assert_eq!(app.tasks().len(), 1, "todo.txt must be untouched");
    }

    #[test]
    fn archive_e_and_p_flash_readonly() {
        let mut app = build_app_with_archive("a\n", Some("x 2026-05-02 2026-04-02 done one\n"));
        app.set_view(View::Archive);
        apply_action(&mut app, Action::BeginEdit);
        assert_eq!(app.flash_active(), Some("read-only in archive"));
        apply_action(&mut app, Action::CyclePriority);
        assert_eq!(app.flash_active(), Some("read-only in archive"));
        assert!(app.archive().tasks()[0].done);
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
