//! One-shot CLI commands (a todo.txt-cli-style surface), driving the headless
//! [`Store`](crate::core::Store). Invoked by `main` when the first argument is a
//! recognized subcommand; otherwise the binary launches the TUI.

mod json;

use anyhow::{Context, Result};

use crate::app::Filter;
use crate::core::filter as corefilter;
use crate::core::{
    AddOutcome, ArchiveOutcome, CompleteOutcome, DeleteOutcome, EditOutcome, PriorityOutcome,
    ProjectBatchOutcome, Store, TagOutcome,
};
use crate::todo::Task;

/// Parsed global options shared by every subcommand.
struct Args {
    json: bool,
    /// `-f`/`--force`: skip confirmation prompts (matches todo.sh's `-f`).
    force: bool,
    free: Vec<String>,
}

fn parse_args(rest: &[String]) -> Result<Args, String> {
    let mut json = false;
    let mut force = false;
    let mut free = Vec::new();
    for a in rest {
        match a.as_str() {
            "--json" => json = true,
            "-f" | "--force" => force = true,
            s if s.starts_with('-') && s != "-" => {
                return Err(format!("unknown option: {s}"));
            }
            _ => free.push(a.clone()),
        }
    }
    Ok(Args { json, force, free })
}

/// Every recognized subcommand and alias.
const SUBCOMMANDS: &[&str] = &[
    "add",
    "a",
    "append",
    "app",
    "prepend",
    "prep",
    "replace",
    "pri",
    "p",
    "depri",
    "dp",
    "done",
    "do",
    "complete",
    "del",
    "rm",
    "archive",
    "list",
    "ls",
    "listall",
    "lsa",
    "listpri",
    "lsp",
    "listproj",
    "lsprj",
    "listcon",
    "lsc",
    "gcal",
    "site",
    "projects-ai",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SubcommandPos {
    cmd: usize,
    path: Option<usize>,
}

/// Locate the subcommand. The normal shape is the first non-global token, but
/// `gcal` also accepts the TUI-style `PATH gcal sync` form so the same
/// explicit todo path works for manual calendar syncs.
fn find_subcommand(argv: &[String]) -> Option<SubcommandPos> {
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--json" || a == "-f" || a == "--force" {
            i += 1;
        } else {
            if SUBCOMMANDS.contains(&a) {
                return Some(SubcommandPos { cmd: i, path: None });
            }
            if argv
                .get(i + 1)
                .is_some_and(|next| next == "gcal" || next == "site")
            {
                return Some(SubcommandPos {
                    cmd: i + 1,
                    path: Some(i),
                });
            }
            return None;
        }
    }
    None
}

/// Try to run a one-shot CLI command from the full argument list (everything
/// after the binary name). Returns `Ok(None)` when the args are not a CLI
/// invocation, so the caller falls through to the TUI. Otherwise returns the
/// process exit code (0 ok, 1 user error, 2 usage error).
pub fn run(argv: &[String]) -> Result<Option<i32>> {
    let Some(pos) = find_subcommand(argv) else {
        return Ok(None);
    };
    let cmd_pos = pos.cmd;
    let cmd = argv[cmd_pos].clone();
    // Everything except the subcommand token is options + the command's args.
    let mut rest: Vec<String> = Vec::with_capacity(argv.len().saturating_sub(1));
    for (i, arg) in argv.iter().enumerate() {
        if i != cmd_pos && Some(i) != pos.path {
            rest.push(arg.clone());
        }
    }

    let args = match parse_args(&rest) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("tuxedo: {e}");
            return Ok(Some(2));
        }
    };

    // todo.sh-style path resolution via $TODO_FILE / $TODO_DIR / $DONE_FILE.
    let path_arg = pos.path.map(|i| argv[i].clone());
    let path = crate::cli::resolve_path(path_arg).context("resolving todo file")?;
    let done = crate::cli::done_path(&path);
    let body = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let mut store = Store::open_sync_with_done(path, done, body, today);

    let json = args.json;
    let force = args.force;
    let pos = &args.free;
    let code = match cmd.as_str() {
        "add" | "a" => cmd_add(&mut store, pos, json),
        "append" | "app" => cmd_text_op(&mut store, pos, json, TextOp::Append),
        "prepend" | "prep" => cmd_text_op(&mut store, pos, json, TextOp::Prepend),
        "replace" => cmd_text_op(&mut store, pos, json, TextOp::Replace),
        "pri" | "p" => cmd_pri(&mut store, pos, json),
        "depri" | "dp" => cmd_depri(&mut store, pos, json),
        "done" | "do" | "complete" => cmd_done(&mut store, pos, json),
        "del" | "rm" => cmd_del(&mut store, pos, json, force),
        "archive" => cmd_archive(&mut store, json),
        "list" | "ls" => cmd_list(&store, pos, json),
        "listall" | "lsa" => cmd_listall(&store, pos, json),
        "listpri" | "lsp" => cmd_listpri(&store, pos, json),
        "listproj" | "lsprj" => cmd_listtags(&store, json, TagKind::Project),
        "listcon" | "lsc" => cmd_listtags(&store, json, TagKind::Context),
        "gcal" => cmd_gcal(&store, pos, json),
        "site" => cmd_site(&store, pos, json),
        "projects-ai" => cmd_projects_ai(&mut store, pos, json),
        other => {
            eprintln!("tuxedo: unknown command: {other}");
            2
        }
    };
    Ok(Some(code))
}

// ----- helpers -----------------------------------------------------------

fn err(msg: impl std::fmt::Display) -> i32 {
    eprintln!("tuxedo: {msg}");
    1
}

fn usage(msg: impl std::fmt::Display) -> i32 {
    eprintln!("usage: tuxedo {msg}");
    2
}

/// Parse a 1-based task number against the live list, returning a 0-based index.
fn parse_index(s: &str, len: usize) -> Result<usize, String> {
    let n: usize = s.parse().map_err(|_| format!("not a task number: {s}"))?;
    if n == 0 || n > len {
        return Err(format!("no task {n}"));
    }
    Ok(n - 1)
}

/// The message prefix todo.sh derives from the file name: the basename up to
/// the first `.`, uppercased (e.g. `todo.txt` → `TODO`).
fn file_prefix(store: &Store) -> String {
    store
        .file_path()
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.split('.').next())
        .unwrap_or("TODO")
        .to_uppercase()
}

/// Emit a single-task JSON success object (`{"ok":true,"action":..,"task":..}`).
fn json_task(action: &str, n: usize, t: &Task) {
    let mut s = String::from("{\"ok\":true,\"action\":\"");
    s.push_str(action);
    s.push_str("\",\"task\":");
    json::task_object(n, t, &mut s);
    s.push('}');
    println!("{s}");
}

fn store_error(json: bool, action: &str, e: impl std::fmt::Display) -> i32 {
    if json {
        let mut s = String::from("{\"ok\":false,\"action\":\"");
        s.push_str(action);
        s.push_str("\",\"error\":");
        json::esc(&e.to_string(), &mut s);
        s.push('}');
        eprintln!("{s}");
    } else {
        eprintln!("tuxedo: {e}");
    }
    1
}

fn cmd_gcal(store: &Store, pos: &[String], json: bool) -> i32 {
    let Some(subcmd) = pos.first().map(String::as_str) else {
        return usage("gcal auth|plan|sync");
    };
    match subcmd {
        "auth" => match crate::gcal::auth() {
            Ok(()) => 0,
            Err(e) => store_error(json, "gcal auth", e),
        },
        "plan" => match crate::gcal::plan(store.tasks(), store.today()) {
            Ok(plan) => {
                if json {
                    print_gcal_plan_json(&plan);
                } else {
                    print_gcal_plan(&plan);
                }
                0
            }
            Err(e) => store_error(json, "gcal plan", e),
        },
        "sync" => match crate::gcal::sync(store.tasks(), store.today(), store.file_path(), false) {
            Ok(report) => {
                print_gcal_report(&report, json);
                0
            }
            Err(e) => store_error(json, "gcal sync", e),
        },
        _ => usage("gcal auth|plan|sync"),
    }
}

fn cmd_site(store: &Store, pos: &[String], json: bool) -> i32 {
    let Some(cmd) = pos.first().map(String::as_str) else {
        return err("usage: tuxedo [TODO] site sync");
    };
    if cmd != "sync" {
        return err("usage: tuxedo [TODO] site sync");
    }
    match crate::site::sync(store.tasks(), store.today(), store.file_path()) {
        Ok(report) if json => {
            let mut branch = String::new();
            json::esc(&report.branch, &mut branch);
            let commit = match report.commit {
                Some(commit) => {
                    let mut out = String::new();
                    json::esc(&commit, &mut out);
                    out
                }
                None => "null".to_string(),
            };
            println!(
                "{{\"ok\":true,\"tasks\":{},\"contexts\":{},\"files\":{},\"committed\":{},\"pushed\":{},\"branch\":{},\"commit\":{}}}",
                report.tasks,
                report.contexts,
                report.files,
                report.committed,
                report.pushed,
                branch,
                commit
            );
            0
        }
        Ok(report) => {
            if report.committed {
                println!(
                    "TASKS SITE: {} tasks, {} contexts, pushed {} to {}",
                    report.tasks,
                    report.contexts,
                    report.commit.as_deref().unwrap_or("commit"),
                    report.branch
                );
            } else {
                println!(
                    "TASKS SITE: unchanged; no push ({} tasks, {} contexts)",
                    report.tasks, report.contexts
                );
            }
            0
        }
        Err(e) if json => {
            let mut error = String::new();
            json::esc(&e.to_string(), &mut error);
            println!("{{\"ok\":false,\"error\":{error}}}");
            1
        }
        Err(e) => err(format!("site sync failed: {e}")),
    }
}

fn print_gcal_report(report: &crate::gcal::SyncReport, json: bool) {
    if json {
        println!(
            "{{\"ok\":true,\"action\":\"gcal sync\",\"planned\":{},\"inserted\":{},\"updated\":{},\"deleted\":{},\"unscheduled\":{}}}",
            report.planned, report.inserted, report.updated, report.deleted, report.unscheduled
        );
    } else {
        println!(
            "GCAL: {} planned, {} inserted, {} updated, {} deleted, {} unscheduled.",
            report.planned, report.inserted, report.updated, report.deleted, report.unscheduled
        );
    }
}

fn print_gcal_plan(plan: &[crate::calendar::PlannedEvent]) {
    for event in plan {
        match (event.start, event.end) {
            (Some(start), Some(end)) => {
                println!(
                    "{} {}-{} {} ({}m)",
                    event.due,
                    start.format("%H:%M"),
                    end.format("%H:%M"),
                    event.title,
                    event.duration_minutes
                );
            }
            _ => println!(
                "{} unscheduled {} ({}m)",
                event.due, event.title, event.duration_minutes
            ),
        }
    }
}

fn print_gcal_plan_json(plan: &[crate::calendar::PlannedEvent]) {
    let mut out = String::from("{\"ok\":true,\"action\":\"gcal plan\",\"events\":[");
    for (i, event) in plan.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('{');
        json::esc("task_index", &mut out);
        out.push(':');
        out.push_str(&event.task_index.to_string());
        out.push(',');
        json::esc("title", &mut out);
        out.push(':');
        json::esc(&event.title, &mut out);
        out.push(',');
        json::esc("due", &mut out);
        out.push(':');
        json::esc(&event.due.to_string(), &mut out);
        out.push(',');
        json::esc("duration_minutes", &mut out);
        out.push(':');
        out.push_str(&event.duration_minutes.to_string());
        out.push(',');
        json::esc("start", &mut out);
        out.push(':');
        match event.start {
            Some(start) => json::esc(&start.to_string(), &mut out),
            None => out.push_str("null"),
        }
        out.push(',');
        json::esc("end", &mut out);
        out.push(':');
        match event.end {
            Some(end) => json::esc(&end.to_string(), &mut out),
            None => out.push_str("null"),
        }
        out.push('}');
    }
    out.push_str("]}");
    println!("{out}");
}

// ----- mutating commands -------------------------------------------------

fn cmd_add(store: &mut Store, pos: &[String], json: bool) -> i32 {
    let text = pos.join(" ");
    if text.trim().is_empty() {
        return usage("add TEXT...");
    }
    match store.add_line(&text) {
        AddOutcome::Added { abs } => {
            if let Err(error) = auto_project_added_task(store, abs) {
                eprintln!("tuxedo: {error}");
            }
            let n = abs + 1;
            if json {
                json_task("add", n, &store.tasks()[abs]);
            } else {
                println!("{n} {}", store.tasks()[abs].raw);
                println!("{}: {n} added.", file_prefix(store));
            }
            0
        }
        AddOutcome::Empty => usage("add TEXT..."),
        AddOutcome::Aborted(_) => err("file changed on disk; nothing added"),
        AddOutcome::Error(e) => store_error(json, "add", e),
    }
}

fn auto_project_added_task(store: &mut Store, abs: usize) -> Result<Option<String>, String> {
    let settings = crate::ai_project::Settings::from_config(&crate::config::Config::load());
    if !settings.enabled {
        return Ok(None);
    }
    let Some(task) = store.tasks().get(abs) else {
        return Ok(None);
    };
    if !task.projects.is_empty() {
        return Ok(None);
    }
    let task_body = crate::ai_project::classification_text(task);
    if task_body.trim().is_empty() {
        return Ok(None);
    }
    let existing_projects =
        crate::ai_project::project_names_for_file(store.tasks(), store.file_path());
    let Some(project) = crate::ai_project::classify(&settings, &task_body, &existing_projects)?
    else {
        return Ok(None);
    };
    match store.add_project(abs, &project) {
        TagOutcome::Added { .. } | TagOutcome::Unchanged => Ok(Some(project)),
        TagOutcome::InvalidName => Err(format!("AI project invalid: +{project}")),
        TagOutcome::Aborted(_) => Err("AI project skipped: file changed on disk".to_string()),
        TagOutcome::Error(error) => Err(format!("AI project write failed: {error}")),
        TagOutcome::Removed { .. } | TagOutcome::OutOfRange => Ok(None),
    }
}

fn cmd_projects_ai(store: &mut Store, pos: &[String], json: bool) -> i32 {
    let (operation, context_path) = match pos {
        [operation] if operation == "plan" || operation == "apply" => (operation.as_str(), None),
        [operation] if operation == "refresh" => (operation.as_str(), None),
        [operation, path] if operation == "refresh" => (operation.as_str(), Some(path.as_str())),
        _ => return usage("projects-ai <plan|apply|refresh> [CONTEXT.json]"),
    };
    let settings = crate::ai_project::Settings::from_config(&crate::config::Config::load());
    if !settings.enabled {
        return err("AI projects disabled; set ai_project = true in the tuxedo config");
    }
    if operation == "refresh" {
        return refresh_ai_portfolio(store, &settings, context_path, json);
    }
    let tasks = store
        .tasks()
        .iter()
        .enumerate()
        .filter(|(_, task)| !task.done && task.projects.is_empty())
        .filter_map(|(id, task)| {
            let body = crate::ai_project::classification_text(task);
            (!body.trim().is_empty()).then_some(crate::ai_project::TaskInput { id, body })
        })
        .collect::<Vec<_>>();
    if tasks.is_empty() {
        if json {
            println!("{{\"command\":\"projects-ai\",\"assignments\":[]}}");
        } else {
            println!("All live tasks already have projects.");
        }
        return 0;
    }
    let existing_projects =
        crate::ai_project::project_names_for_file(store.tasks(), store.file_path());
    let plan = match crate::ai_project::plan_existing(&settings, &tasks, &existing_projects) {
        Ok(plan) => plan,
        Err(error) => return err(format!("AI project organizer failed: {error}")),
    };
    if operation == "plan" {
        print_ai_project_plan(store, &plan, json);
        return 0;
    }
    let assignments = plan
        .iter()
        .filter_map(|assignment| {
            assignment
                .project
                .as_ref()
                .map(|project| (assignment.id, project.clone()))
        })
        .collect::<Vec<_>>();
    if assignments.is_empty() {
        if json {
            print_ai_project_plan(store, &plan, true);
        } else {
            println!("AI project plan made no changes.");
        }
        return 0;
    }
    let backup = match backup_before_ai_apply(store) {
        Ok(path) => path,
        Err(error) => return err(format!("creating AI project backup: {error}")),
    };
    match store.add_projects_bulk(&assignments) {
        ProjectBatchOutcome::Applied { count } => {
            if json {
                print_ai_project_plan(store, &plan, true);
                eprintln!("tuxedo: backup: {}", backup.display());
            } else {
                println!("Applied AI projects to {count} tasks.");
                println!("Backup: {}", backup.display());
            }
            0
        }
        ProjectBatchOutcome::Nothing => {
            if !json {
                println!("AI project plan made no changes.");
            }
            0
        }
        ProjectBatchOutcome::Aborted(_) => err("file changed on disk; no AI projects applied"),
        ProjectBatchOutcome::Error(error) => err(format!("applying AI projects: {error}")),
    }
}

fn refresh_ai_portfolio(
    store: &Store,
    settings: &crate::ai_project::Settings,
    context_path: Option<&str>,
    json: bool,
) -> i32 {
    let bundle = match context_path {
        Some(path) => {
            let body = match std::fs::read_to_string(path) {
                Ok(body) => body,
                Err(error) => return err(format!("reading AI context bundle {path}: {error}")),
            };
            match serde_json::from_str::<crate::ai_project::ContextBundle>(&body) {
                Ok(bundle) => bundle,
                Err(error) => return err(format!("invalid AI context bundle {path}: {error}")),
            }
        }
        None => crate::ai_project::ContextBundle::default(),
    };
    let todo_path = store.file_path();
    let catalog_path = crate::project_plan::path_for(todo_path);
    let catalog =
        match crate::project_plan::ProjectCatalog::load_or_default(todo_path, store.tasks()) {
            Ok(catalog) => catalog,
            Err(error) => return err(error),
        };
    if !catalog_path.exists()
        && let Err(error) = catalog.save(todo_path)
    {
        return err(format!("initializing project catalog: {error}"));
    }
    let proposal = match crate::ai_project::propose_portfolio(
        settings,
        &catalog,
        store.tasks(),
        store.today(),
        &bundle.sources,
    ) {
        Ok(proposal) => proposal,
        Err(error) => return err(format!("AI portfolio refresh failed: {error}")),
    };

    let mut preview = catalog.clone();
    let preview_report =
        match crate::ai_project::stage_portfolio(&mut preview, &proposal, &bundle.sources) {
            Ok(report) => report,
            Err(error) => return err(format!("invalid AI portfolio proposal: {error}")),
        };
    if !preview_report.changed() {
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "command": "projects-ai refresh",
                    "revision": catalog.revision,
                    "report": portfolio_report_json(preview_report),
                    "projects": proposal.projects,
                })
            );
        } else {
            println!("Terra found no new project or timeline suggestions.");
        }
        return 0;
    }

    let expected_revision = catalog.revision;
    let mut committed_report = crate::ai_project::PortfolioStageReport::default();
    let updated =
        crate::project_plan::ProjectCatalog::update_file(todo_path, expected_revision, |current| {
            committed_report =
                crate::ai_project::stage_portfolio(current, &proposal, &bundle.sources)
                    .map_err(crate::project_plan::ProjectPlanError::Validation)?;
            Ok(())
        });
    let catalog = match updated {
        Ok(catalog) => catalog,
        Err(error) => return err(format!("staging AI portfolio suggestions: {error}")),
    };
    if json {
        println!(
            "{}",
            serde_json::json!({
                "command": "projects-ai refresh",
                "revision": catalog.revision,
                "report": portfolio_report_json(committed_report),
                "projects": proposal.projects,
            })
        );
    } else {
        println!(
            "Staged {} project and {} timeline suggestions for review.",
            committed_report.suggested_projects, committed_report.suggested_nodes
        );
        if committed_report.skipped_duplicates > 0 {
            println!(
                "Skipped {} existing or dismissed suggestions.",
                committed_report.skipped_duplicates
            );
        }
        println!("Catalog: {}", catalog_path.display());
    }
    0
}

fn portfolio_report_json(report: crate::ai_project::PortfolioStageReport) -> serde_json::Value {
    serde_json::json!({
        "suggested_projects": report.suggested_projects,
        "suggested_nodes": report.suggested_nodes,
        "added_lanes": report.added_lanes,
        "added_evidence": report.added_evidence,
        "updated_briefs": report.updated_briefs,
        "skipped_duplicates": report.skipped_duplicates,
    })
}

fn backup_before_ai_apply(store: &Store) -> std::io::Result<std::path::PathBuf> {
    let source = store.file_path();
    let filename = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "todo.txt".to_string());
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let backup = source.with_file_name(format!("{filename}.ai-backup-{stamp}"));
    std::fs::copy(source, &backup)?;
    Ok(backup)
}

fn print_ai_project_plan(store: &Store, plan: &[crate::ai_project::Assignment], json_output: bool) {
    if json_output {
        let assignments = plan
            .iter()
            .map(|assignment| {
                serde_json::json!({
                    "task": assignment.id + 1,
                    "project": assignment.project,
                    "raw": store.tasks().get(assignment.id).map(|task| &task.raw),
                })
            })
            .collect::<Vec<_>>();
        println!(
            "{}",
            serde_json::json!({"command": "projects-ai", "assignments": assignments})
        );
        return;
    }
    for assignment in plan {
        let project = assignment
            .project
            .as_deref()
            .map(|project| format!("+{project}"))
            .unwrap_or_else(|| "(unassigned)".to_string());
        let body = store
            .tasks()
            .get(assignment.id)
            .map(|task| crate::todo::body_only(&task.raw))
            .unwrap_or_default();
        println!("{}  {:<22} {}", assignment.id + 1, project, body);
    }
}

enum TextOp {
    Append,
    Prepend,
    Replace,
}

fn cmd_text_op(store: &mut Store, pos: &[String], json: bool, op: TextOp) -> i32 {
    let name = match op {
        TextOp::Append => "append",
        TextOp::Prepend => "prepend",
        TextOp::Replace => "replace",
    };
    if pos.len() < 2 {
        return usage(format!("{name} N TEXT..."));
    }
    let len = store.tasks().len();
    let abs = match parse_index(&pos[0], len) {
        Ok(i) => i,
        Err(e) => return err(e),
    };
    let text = pos[1..].join(" ");
    // Capture the pre-edit line so `replace` can echo it like todo.sh.
    let old_raw = store.tasks()[abs].raw.clone();
    let outcome = match op {
        TextOp::Append => store.append_at(abs, &text),
        TextOp::Prepend => store.prepend_at(abs, &text),
        TextOp::Replace => store.edit_line(abs, &text),
    };
    match outcome {
        EditOutcome::Saved { abs } => {
            let n = abs + 1;
            let t = &store.tasks()[abs];
            if json {
                json_task(name, n, t);
            } else if matches!(op, TextOp::Replace) {
                // todo.sh: old line, "Replaced task with:", new line.
                println!("{n} {old_raw}");
                println!("TODO: Replaced task with:");
                println!("{n} {}", t.raw);
            } else {
                // append/prepend: just the updated, renumbered line.
                println!("{n} {}", t.raw);
            }
            0
        }
        EditOutcome::Empty => usage(format!("{name} N TEXT...")),
        EditOutcome::OutOfRange => err(format!("no task {}", abs + 1)),
        EditOutcome::TermNotFound => err("term not found"),
        EditOutcome::Aborted(_) => err("file changed on disk; nothing changed"),
        EditOutcome::Error(e) => store_error(json, name, e),
    }
}

fn cmd_pri(store: &mut Store, pos: &[String], json: bool) -> i32 {
    if pos.len() != 2 {
        return usage("pri N PRIORITY");
    }
    let len = store.tasks().len();
    let abs = match parse_index(&pos[0], len) {
        Ok(i) => i,
        Err(e) => return err(e),
    };
    let p = pos[1].to_uppercase();
    let mut chars = p.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return usage("pri N PRIORITY (1-9 or A-Z)");
    };
    if !crate::todo::is_priority_char(c) {
        return usage("pri N PRIORITY (1-9 or A-Z)");
    }
    let prefix = file_prefix(store);
    let old = store.tasks()[abs].priority;
    match store.set_priority_at(abs, Some(c)) {
        PriorityOutcome::Changed { abs, priority } => {
            let n = abs + 1;
            let t = &store.tasks()[abs];
            if json {
                json_task("pri", n, t);
            } else {
                println!("{n} {}", t.raw);
                let new = priority.unwrap_or(c);
                match old {
                    Some(o) if o != new => {
                        println!("{prefix}: {n} re-prioritized from ({o}) to ({new}).")
                    }
                    _ => println!("{prefix}: {n} prioritized ({new})."),
                }
            }
            0
        }
        PriorityOutcome::OutOfRange => err(format!("no task {}", abs + 1)),
        PriorityOutcome::Aborted(_) => err("file changed on disk; nothing changed"),
        PriorityOutcome::Error(e) => store_error(json, "pri", e),
    }
}

fn cmd_depri(store: &mut Store, pos: &[String], json: bool) -> i32 {
    if pos.is_empty() {
        return usage("depri N...");
    }
    let prefix = file_prefix(store);
    let len = store.tasks().len();
    let mut indices = Vec::new();
    for s in pos {
        match parse_index(s, len) {
            Ok(i) => indices.push(i),
            Err(e) => return err(e),
        }
    }
    let mut code = 0;
    for abs in indices {
        match store.set_priority_at(abs, None) {
            PriorityOutcome::Changed { abs, .. } => {
                let n = abs + 1;
                let t = &store.tasks()[abs];
                if json {
                    json_task("depri", n, t);
                } else {
                    println!("{n} {}", t.raw);
                    println!("{prefix}: {n} deprioritized.");
                }
            }
            PriorityOutcome::OutOfRange => code = err(format!("no task {}", abs + 1)),
            PriorityOutcome::Aborted(_) => code = err("file changed on disk; nothing changed"),
            PriorityOutcome::Error(e) => code = store_error(json, "depri", e),
        }
    }
    code
}

fn cmd_done(store: &mut Store, pos: &[String], json: bool) -> i32 {
    if pos.is_empty() {
        return usage("done N...");
    }
    let len = store.tasks().len();
    let mut indices = Vec::new();
    for s in pos {
        match parse_index(s, len) {
            Ok(i) => indices.push(i),
            Err(e) => return err(e),
        }
    }
    // Process highest-first so a recurrence successor inserted after a row
    // doesn't shift the indices of rows we haven't completed yet.
    indices.sort_unstable();
    indices.dedup();
    indices.reverse();

    let prefix = file_prefix(store);
    // (number, completed task, optional (next number, spawned task))
    type Completed = (usize, Task, Option<(usize, Task)>);
    let mut completed: Vec<Completed> = Vec::new();
    let mut code = 0;
    for abs in indices {
        if store.tasks()[abs].done {
            code = err(format!("task {} already done", abs + 1));
            continue;
        }
        match store.toggle_complete(abs) {
            CompleteOutcome::Completed { abs } => {
                completed.push((abs + 1, store.tasks()[abs].clone(), None));
            }
            CompleteOutcome::CompletedSpawned { abs, next } => {
                completed.push((
                    abs + 1,
                    store.tasks()[abs].clone(),
                    Some((next + 1, store.tasks()[next].clone())),
                ));
            }
            CompleteOutcome::Uncompleted { .. } | CompleteOutcome::OutOfRange => {}
            CompleteOutcome::Aborted(_) => code = err("file changed on disk; nothing done"),
            CompleteOutcome::Error(e) => code = store_error(json, "done", e),
        }
    }
    completed.reverse(); // back to ascending for display
    if json {
        let refs: Vec<(usize, &Task)> = completed.iter().map(|(n, t, _)| (*n, t)).collect();
        println!(
            "{{\"ok\":true,\"action\":\"done\",\"tasks\":{}}}",
            json::task_array(&refs)
        );
    } else {
        for (n, t, next) in &completed {
            // todo.sh format for the completion itself.
            println!("{n} {}", t.raw);
            println!("{prefix}: {n} marked as done.");
            // Recurrence is a tuxedo feature todo.sh lacks; surface the spawned
            // next instance as a freshly-added task in the same idiom.
            if let Some((nn, nt)) = next {
                println!("{nn} {}", nt.raw);
                println!("{prefix}: {nn} added.");
            }
        }
    }
    code
}

/// Ask the user to confirm an action on stdin (todo.sh-style). Returns false on
/// anything but an affirmative answer, including EOF (piped/non-interactive).
fn confirm(prompt: &str) -> bool {
    use std::io::Write;
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(n) if n > 0 => matches!(line.trim(), "y" | "Y" | "yes" | "YES"),
        _ => false,
    }
}

fn cmd_del(store: &mut Store, pos: &[String], json: bool, force: bool) -> i32 {
    if pos.is_empty() {
        return usage("del N [TERM]");
    }
    let prefix = file_prefix(store);
    let len = store.tasks().len();
    let all_numeric = pos.iter().all(|s| s.parse::<usize>().is_ok());

    if !all_numeric {
        // `del N TERM` — remove a single whitespace term from one task. todo.sh
        // does not prompt for term removal, only whole-task deletion.
        let abs = match parse_index(&pos[0], len) {
            Ok(i) => i,
            Err(e) => return err(e),
        };
        let term = pos[1..].join(" ");
        let old_raw = store.tasks()[abs].raw.clone();
        return match store.remove_term_at(abs, &term) {
            EditOutcome::Saved { abs } => {
                let n = abs + 1;
                if json {
                    json_task("del", n, &store.tasks()[abs]);
                } else {
                    // todo.sh: old line, "Removed '..' from task.", new line.
                    println!("{n} {old_raw}");
                    println!("{prefix}: Removed '{term}' from task.");
                    println!("{n} {}", store.tasks()[abs].raw);
                }
                0
            }
            EditOutcome::TermNotFound => {
                err(format!("term '{term}' not found on task {}", abs + 1))
            }
            EditOutcome::OutOfRange => err(format!("no task {}", abs + 1)),
            EditOutcome::Empty => usage("del N TERM"),
            EditOutcome::Aborted(_) => err("file changed on disk; nothing changed"),
            EditOutcome::Error(e) => store_error(json, "del", e),
        };
    }

    // `del N...` — delete whole tasks. Highest-first so removals don't shift.
    let mut indices = Vec::new();
    for s in pos {
        match parse_index(s, len) {
            Ok(i) => indices.push(i),
            Err(e) => return err(e),
        }
    }
    indices.sort_unstable();
    indices.dedup();
    indices.reverse();
    let mut removed: Vec<(usize, Task)> = Vec::new();
    let mut code = 0;
    for abs in indices {
        let task = store.tasks()[abs].clone();
        // todo.sh prompts before each deletion unless `-f`/`--force`.
        if !force && !confirm(&format!("Delete '{}'? (y/n) ", task.raw)) {
            println!("TODO: No tasks were deleted.");
            continue;
        }
        match store.delete(abs) {
            DeleteOutcome::Deleted { .. } => removed.push((abs + 1, task)),
            DeleteOutcome::OutOfRange => code = err(format!("no task {}", abs + 1)),
            DeleteOutcome::Aborted(_) => code = err("file changed on disk; nothing deleted"),
            DeleteOutcome::Error(e) => code = store_error(json, "del", e),
        }
    }
    removed.reverse();
    if json {
        let refs: Vec<(usize, &Task)> = removed.iter().map(|(n, t)| (*n, t)).collect();
        println!(
            "{{\"ok\":true,\"action\":\"del\",\"tasks\":{}}}",
            json::task_array(&refs)
        );
    } else {
        for (n, t) in &removed {
            println!("{n} {}", t.raw);
            println!("{prefix}: {n} deleted.");
        }
    }
    code
}

fn cmd_archive(store: &mut Store, json: bool) -> i32 {
    let path = store.file_path().display().to_string();
    // Capture the completed lines before they move, so we can echo them like
    // todo.sh (which greps `^x ` from the file in verbose mode).
    let moved: Vec<String> = store
        .tasks()
        .iter()
        .filter(|t| t.done)
        .map(|t| t.raw.clone())
        .collect();
    match store.archive_completed() {
        ArchiveOutcome::Archived { count } => {
            if json {
                println!("{{\"ok\":true,\"action\":\"archive\",\"count\":{count}}}");
            } else {
                for line in &moved {
                    println!("{line}");
                }
                println!("TODO: {path} archived.");
            }
            0
        }
        ArchiveOutcome::Nothing => {
            if json {
                println!("{{\"ok\":true,\"action\":\"archive\",\"count\":0}}");
            } else {
                // todo.sh prints this unconditionally; nothing moved is just
                // an empty grep.
                println!("TODO: {path} archived.");
            }
            0
        }
        ArchiveOutcome::Aborted(_) => err("file changed on disk; nothing archived"),
        ArchiveOutcome::Error(e) => store_error(json, "archive", e),
    }
}

// ----- listing commands --------------------------------------------------

/// Build a [`Filter`] from `list` TERM tokens: `+proj`, `@ctx`, else text.
fn filter_from_terms(terms: &[String]) -> Filter {
    let mut f = Filter::default();
    let mut needle = String::new();
    for t in terms {
        if let Some(p) = t.strip_prefix('+').filter(|s| !s.is_empty()) {
            f.project = Some(p.to_string());
        } else if let Some(c) = t.strip_prefix('@').filter(|s| !s.is_empty()) {
            f.context = Some(c.to_string());
        } else {
            if !needle.is_empty() {
                needle.push(' ');
            }
            needle.push_str(t);
        }
    }
    f.search = needle;
    f
}

/// Indices into `tasks` matching `filter` (with an optional extra predicate),
/// ordered like todo.sh's default: a case-insensitive sort of the full task
/// line (`sort -f -k2 -b`), ties broken by file position.
fn matching_indices(tasks: &[Task], filter: &Filter, extra: impl Fn(&Task) -> bool) -> Vec<usize> {
    let needle = (!filter.search.is_empty()).then_some(filter.search.as_str());
    let mut idxs: Vec<usize> = (0..tasks.len())
        .filter(|&i| corefilter::passes_user_filter(&tasks[i], filter, needle) && extra(&tasks[i]))
        .collect();
    idxs.sort_by(|&a, &b| {
        tasks[a]
            .raw
            .to_lowercase()
            .cmp(&tasks[b].raw.to_lowercase())
            .then(a.cmp(&b))
    });
    idxs
}

/// Width to which todo.sh pads task numbers: the digit count of the file's
/// total task count.
fn num_width(total: usize) -> usize {
    total.max(1).to_string().len()
}

/// Print numbered task rows (todo.sh format: right-aligned number, single
/// space, raw line). `width` is shared so columns line up.
fn print_rows(tasks: &[Task], idxs: &[usize], width: usize) {
    for &i in idxs {
        println!("{:>width$} {}", i + 1, tasks[i].raw);
    }
}

fn cmd_list(store: &Store, pos: &[String], json: bool) -> i32 {
    let filter = filter_from_terms(pos);
    let tasks = store.tasks();
    let idxs = matching_indices(tasks, &filter, |_| true);
    if json {
        let refs: Vec<(usize, &Task)> = idxs.iter().map(|&i| (i + 1, &tasks[i])).collect();
        println!("{}", json::task_array(&refs));
    } else {
        print_rows(tasks, &idxs, num_width(tasks.len()));
        println!("--");
        println!(
            "{}: {} of {} tasks shown",
            file_prefix(store),
            idxs.len(),
            tasks.len()
        );
    }
    0
}

fn cmd_listall(store: &Store, pos: &[String], json: bool) -> i32 {
    let filter = filter_from_terms(pos);
    let tasks = store.tasks();
    let live = matching_indices(tasks, &filter, |_| true);
    let archived_tasks = store.archive().tasks();
    let done = matching_indices(archived_tasks, &filter, |_| true);
    if json {
        let live_refs: Vec<(usize, &Task)> = live.iter().map(|&i| (i + 1, &tasks[i])).collect();
        let done_refs: Vec<(usize, &Task)> =
            done.iter().map(|&i| (i + 1, &archived_tasks[i])).collect();
        println!(
            "{{\"ok\":true,\"action\":\"listall\",\"todo\":{},\"done\":{}}}",
            json::task_array(&live_refs),
            json::task_array(&done_refs)
        );
    } else {
        let width = num_width(tasks.len().max(archived_tasks.len()));
        print_rows(tasks, &live, width);
        print_rows(archived_tasks, &done, width);
        println!("--");
        println!(
            "{}: {} of {} tasks shown",
            file_prefix(store),
            live.len(),
            tasks.len()
        );
        println!(
            "DONE: {} of {} tasks shown",
            done.len(),
            archived_tasks.len()
        );
        println!(
            "total: {} of {} tasks shown",
            live.len() + done.len(),
            tasks.len() + archived_tasks.len()
        );
    }
    0
}

fn cmd_listpri(store: &Store, pos: &[String], json: bool) -> i32 {
    // Optional single PRIORITY filter (1-9 or A-Z).
    let only: Option<char> = match pos.first() {
        None => None,
        Some(s) => {
            let up = s.to_uppercase();
            let mut chars = up.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if crate::todo::is_priority_char(c) => Some(c),
                _ => return usage("listpri [PRIORITY]"),
            }
        }
    };
    let tasks = store.tasks();
    let idxs = matching_indices(tasks, &Filter::default(), |t| match only {
        Some(c) => t.priority == Some(c),
        None => t.priority.is_some(),
    });
    if json {
        let refs: Vec<(usize, &Task)> = idxs.iter().map(|&i| (i + 1, &tasks[i])).collect();
        println!("{}", json::task_array(&refs));
    } else {
        print_rows(tasks, &idxs, num_width(tasks.len()));
        println!("--");
        println!(
            "{}: {} of {} tasks shown",
            file_prefix(store),
            idxs.len(),
            tasks.len()
        );
    }
    0
}

enum TagKind {
    Project,
    Context,
}

fn cmd_listtags(store: &Store, json: bool, kind: TagKind) -> i32 {
    // todo.sh `listproj`/`listcon` greps the whole todo.txt (completed lines
    // included) and `sort -u`s the results — alphabetical and unique. This
    // differs from the TUI sidebar, which orders by count and excludes done
    // tasks (`core::filter::unique_values`).
    use std::collections::BTreeSet;
    let (sigil, action) = match kind {
        TagKind::Project => ('+', "listproj"),
        TagKind::Context => ('@', "listcon"),
    };
    let mut set: BTreeSet<&str> = BTreeSet::new();
    for t in store.tasks() {
        let src = match kind {
            TagKind::Project => &t.projects,
            TagKind::Context => &t.contexts,
        };
        for v in src {
            set.insert(v.as_str());
        }
    }
    let names: Vec<String> = set.into_iter().map(|s| s.to_string()).collect();
    if json {
        println!(
            "{{\"ok\":true,\"action\":\"{action}\",\"tags\":{}}}",
            json::string_array(&names)
        );
    } else {
        for n in &names {
            println!("{sigil}{n}");
        }
    }
    0
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn find_subcommand_after_global_flags() {
        assert_eq!(
            find_subcommand(&argv(&["add", "buy"])),
            Some(SubcommandPos { cmd: 0, path: None })
        );
        assert_eq!(
            find_subcommand(&argv(&["--json", "ls"])),
            Some(SubcommandPos { cmd: 1, path: None })
        );
        // `-f`/`--force` take no value; the next token is the subcommand.
        assert_eq!(
            find_subcommand(&argv(&["-f", "del", "3"])),
            Some(SubcommandPos { cmd: 1, path: None })
        );
        assert_eq!(
            find_subcommand(&argv(&["--force", "--json", "done", "3"])),
            Some(SubcommandPos { cmd: 2, path: None })
        );
    }

    #[test]
    fn find_subcommand_allows_path_before_gcal_and_site() {
        assert_eq!(
            find_subcommand(&argv(&["~/todo", "gcal", "sync"])),
            Some(SubcommandPos {
                cmd: 1,
                path: Some(0)
            })
        );
        assert_eq!(
            find_subcommand(&argv(&["--json", "~/todo", "gcal", "plan"])),
            Some(SubcommandPos {
                cmd: 2,
                path: Some(1)
            })
        );
        assert_eq!(
            find_subcommand(&argv(&["~/todo", "site", "sync"])),
            Some(SubcommandPos {
                cmd: 1,
                path: Some(0)
            })
        );
    }

    #[test]
    fn find_subcommand_none_for_tui_invocations() {
        assert_eq!(find_subcommand(&argv(&[])), None);
        assert_eq!(find_subcommand(&argv(&["todo.txt"])), None);
        assert_eq!(find_subcommand(&argv(&["--help"])), None);
        assert_eq!(find_subcommand(&argv(&["--sample"])), None);
    }

    #[test]
    fn parse_args_extracts_globals_anywhere() {
        let a = parse_args(&argv(&["3", "--json", "-f"])).unwrap();
        assert!(a.json);
        assert!(a.force);
        assert_eq!(a.free, vec!["3".to_string()]);
    }

    #[test]
    fn parse_args_rejects_unknown_option() {
        assert!(parse_args(&argv(&["--bogus"])).is_err());
    }

    #[test]
    fn filter_from_terms_splits_sigils_and_text() {
        let f = filter_from_terms(&argv(&["+work", "@home", "pay", "rent"]));
        assert_eq!(f.project.as_deref(), Some("work"));
        assert_eq!(f.context.as_deref(), Some("home"));
        assert_eq!(f.search, "pay rent");
    }
}
