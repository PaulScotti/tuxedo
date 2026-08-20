//! One-shot CLI commands (a todo.txt-cli-style surface), driving the headless
//! [`Store`](crate::core::Store). Invoked by `main` when the first argument is a
//! recognized subcommand; otherwise the binary launches the TUI.

mod json;

use anyhow::{Context, Result};

use crate::app::Filter;
use crate::core::filter as corefilter;
use crate::core::{
    AddOutcome, CompleteOutcome, DeleteOutcome, EditOutcome, HierarchyOutcome, PriorityOutcome,
    Store,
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
    "add", "a", "subtask", "indent", "outdent", "append", "app", "prepend", "prep", "replace",
    "pri", "p", "depri", "dp", "done", "do", "complete", "del", "rm", "list", "ls", "listpri",
    "lsp", "listcon", "lsc", "gcal", "site",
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

    // todo.sh-style path resolution via $TODO_FILE / $TODO_DIR.
    let path_arg = pos.path.map(|i| argv[i].clone());
    let path = crate::cli::resolve_path(path_arg).context("resolving todo file")?;
    let body = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let mut store = Store::open_sync(path, body, today);

    let json = args.json;
    let force = args.force;
    let pos = &args.free;
    let code = match cmd.as_str() {
        "add" | "a" => cmd_add(&mut store, pos, json),
        "subtask" => cmd_subtask(&mut store, pos, json),
        "indent" => cmd_hierarchy(&mut store, pos, json, HierarchyOp::Indent),
        "outdent" => cmd_hierarchy(&mut store, pos, json, HierarchyOp::Outdent),
        "append" | "app" => cmd_text_op(&mut store, pos, json, TextOp::Append),
        "prepend" | "prep" => cmd_text_op(&mut store, pos, json, TextOp::Prepend),
        "replace" => cmd_text_op(&mut store, pos, json, TextOp::Replace),
        "pri" | "p" => cmd_pri(&mut store, pos, json),
        "depri" | "dp" => cmd_depri(&mut store, pos, json),
        "done" | "do" | "complete" => cmd_done(&mut store, pos, json),
        "del" | "rm" => cmd_del(&mut store, pos, json, force),
        "list" | "ls" => cmd_list(&store, pos, json),
        "listpri" | "lsp" => cmd_listpri(&store, pos, json),
        "listcon" | "lsc" => cmd_list_contexts(&store, json),
        "gcal" => cmd_gcal(&store, pos, json),
        "site" => cmd_site(&store, pos, json),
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

/// Human-facing CLI output restores structural tabs while omitting internal
/// bookkeeping metadata from the task text.
fn task_line(task: &Task) -> String {
    format!("{}{}", "\t".repeat(task.depth), task.editable_raw())
}

fn print_task(n: usize, task: &Task) {
    println!("{n} {}", task_line(task));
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
            let n = abs + 1;
            if json {
                json_task("add", n, &store.tasks()[abs]);
            } else {
                print_task(n, &store.tasks()[abs]);
                println!("{}: {n} added.", file_prefix(store));
            }
            0
        }
        AddOutcome::Empty => usage("add TEXT..."),
        AddOutcome::Aborted(_) => err("file changed on disk; nothing added"),
        AddOutcome::Error(e) => store_error(json, "add", e),
    }
}

fn cmd_subtask(store: &mut Store, pos: &[String], json: bool) -> i32 {
    if pos.len() < 2 {
        return usage("subtask N TEXT...");
    }
    let parent = match parse_index(&pos[0], store.tasks().len()) {
        Ok(i) => i,
        Err(e) => return err(e),
    };
    let text = pos[1..].join(" ");
    match store.add_subtask(parent, &text) {
        AddOutcome::Added { abs } => {
            let n = abs + 1;
            if json {
                json_task("subtask", n, &store.tasks()[abs]);
            } else {
                print_task(n, &store.tasks()[abs]);
                println!("{}: {n} added below {}.", file_prefix(store), parent + 1);
            }
            0
        }
        AddOutcome::Empty => usage("subtask N TEXT..."),
        AddOutcome::Aborted(_) => err("file changed on disk; nothing added"),
        AddOutcome::Error(e) => store_error(json, "subtask", e),
    }
}

#[derive(Debug, Clone, Copy)]
enum HierarchyOp {
    Indent,
    Outdent,
}

fn cmd_hierarchy(store: &mut Store, pos: &[String], json: bool, op: HierarchyOp) -> i32 {
    let name = match op {
        HierarchyOp::Indent => "indent",
        HierarchyOp::Outdent => "outdent",
    };
    if pos.len() != 1 {
        return usage(format!("{name} N"));
    }
    let original = match parse_index(&pos[0], store.tasks().len()) {
        Ok(i) => i,
        Err(e) => return err(e),
    };
    let outcome = match op {
        HierarchyOp::Indent => store.indent_subtree(original),
        HierarchyOp::Outdent => store.outdent_subtree(original),
    };
    match outcome {
        HierarchyOutcome::Changed { abs, depth } => {
            let n = abs + 1;
            if json {
                json_task(name, n, &store.tasks()[abs]);
            } else {
                print_task(n, &store.tasks()[abs]);
                println!("{}: {n} {name}ed to depth {depth}.", file_prefix(store));
            }
            0
        }
        HierarchyOutcome::Unchanged => {
            store_error(json, name, format!("task {} cannot {name}", original + 1))
        }
        HierarchyOutcome::OutOfRange => err(format!("no task {}", original + 1)),
        HierarchyOutcome::Aborted(_) => {
            store_error(json, name, "file changed on disk; nothing changed")
        }
        HierarchyOutcome::Error(e) => store_error(json, name, e),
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
    let old_task = store.tasks()[abs].clone();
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
                print_task(n, &old_task);
                println!("TODO: Replaced task with:");
                print_task(n, t);
            } else {
                // append/prepend: just the updated, renumbered line.
                print_task(n, t);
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
                print_task(n, t);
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
                    print_task(n, t);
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
            print_task(*n, t);
            println!("{prefix}: {n} marked as done.");
            // Recurrence is a tuxedo feature todo.sh lacks; surface the spawned
            // next instance as a freshly-added task in the same idiom.
            if let Some((nn, nt)) = next {
                print_task(*nn, nt);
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
        let old_task = store.tasks()[abs].clone();
        return match store.remove_term_at(abs, &term) {
            EditOutcome::Saved { abs } => {
                let n = abs + 1;
                if json {
                    json_task("del", n, &store.tasks()[abs]);
                } else {
                    // todo.sh: old line, "Removed '..' from task.", new line.
                    print_task(n, &old_task);
                    println!("{prefix}: Removed '{term}' from task.");
                    print_task(n, &store.tasks()[abs]);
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
        if !force && !confirm(&format!("Delete '{}'? (y/n) ", task.editable_raw())) {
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
            print_task(*n, t);
            println!("{prefix}: {n} deleted.");
        }
    }
    code
}

// ----- listing commands --------------------------------------------------

/// Build a [`Filter`] from `list` TERM tokens: `@ctx`, else text.
fn filter_from_terms(terms: &[String]) -> Filter {
    let mut f = Filter::default();
    let mut needle = String::new();
    for t in terms {
        if let Some(c) = t.strip_prefix('@').filter(|s| !s.is_empty()) {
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

/// Indices into `tasks` matching `filter` (with an optional extra predicate).
///
/// A matching descendant brings its ancestor chain along for orientation.
/// Root trees are sorted case-insensitively, while every visible row inside a
/// tree stays in file order. This keeps indentation meaningful instead of
/// scattering children across an alphabetical flat list.
fn matching_indices(tasks: &[Task], filter: &Filter, extra: impl Fn(&Task) -> bool) -> Vec<usize> {
    let needle = (!filter.search.is_empty()).then_some(filter.search.as_str());
    let mut visible = vec![false; tasks.len()];
    for i in 0..tasks.len() {
        if !corefilter::passes_user_filter(&tasks[i], filter, needle) || !extra(&tasks[i]) {
            continue;
        }
        visible[i] = true;

        // Walk to the nearest shallower task repeatedly. This also behaves
        // sensibly for hand-edited files that skip an indentation level.
        let mut depth = tasks[i].depth;
        for ancestor in (0..i).rev() {
            if tasks[ancestor].depth < depth {
                visible[ancestor] = true;
                depth = tasks[ancestor].depth;
                if depth == 0 {
                    break;
                }
            }
        }
    }

    let mut trees: Vec<(usize, Vec<usize>)> = Vec::new();
    for (i, is_visible) in visible.iter().copied().enumerate() {
        if !is_visible {
            continue;
        }
        let root = root_ancestor(tasks, i);
        if let Some((_, rows)) = trees.iter_mut().find(|(candidate, _)| *candidate == root) {
            rows.push(i);
        } else {
            trees.push((root, vec![i]));
        }
    }
    trees.sort_by(|(a, _), (b, _)| {
        tasks[*a]
            .editable_raw()
            .to_lowercase()
            .cmp(&tasks[*b].editable_raw().to_lowercase())
            .then(a.cmp(b))
    });
    trees.into_iter().flat_map(|(_, rows)| rows).collect()
}

fn root_ancestor(tasks: &[Task], i: usize) -> usize {
    let mut root = i;
    let mut depth = tasks[i].depth;
    for ancestor in (0..i).rev() {
        if tasks[ancestor].depth < depth {
            root = ancestor;
            depth = tasks[ancestor].depth;
            if depth == 0 {
                break;
            }
        }
    }
    root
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
        println!("{:>width$} {}", i + 1, task_line(&tasks[i]));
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

fn cmd_list_contexts(store: &Store, json: bool) -> i32 {
    // Include completed lines and sort unique context names alphabetically,
    // matching the traditional todo.txt CLI behavior.
    use std::collections::BTreeSet;
    let mut set: BTreeSet<&str> = BTreeSet::new();
    for t in store.tasks() {
        for v in &t.contexts {
            set.insert(v.as_str());
        }
    }
    let names: Vec<String> = set.into_iter().map(|s| s.to_string()).collect();
    if json {
        println!(
            "{{\"ok\":true,\"action\":\"listcon\",\"tags\":{}}}",
            json::string_array(&names)
        );
    } else {
        for n in &names {
            println!("@{n}");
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
    fn filter_from_terms_splits_context_and_text() {
        let f = filter_from_terms(&argv(&["@home", "pay", "rent"]));
        assert_eq!(f.context.as_deref(), Some("home"));
        assert_eq!(f.search, "pay rent");
    }

    #[test]
    fn plus_words_are_plain_search_text() {
        let f = filter_from_terms(&argv(&["+launch"]));
        assert_eq!(f.context, None);
        assert_eq!(f.search, "+launch");
    }

    #[test]
    fn hierarchy_commands_are_recognized() {
        for command in ["subtask", "indent", "outdent"] {
            assert_eq!(
                find_subcommand(&argv(&[command, "1"])),
                Some(SubcommandPos { cmd: 0, path: None })
            );
        }
    }

    #[test]
    fn matching_descendant_includes_ancestors_and_preserves_tree_order() {
        let tasks = crate::todo::parse_file(
            "Zoo\n\talpha child\nAlpha\n\tneedle child\n\t\tneedle grandchild\nBeta\n",
        );
        let filter = filter_from_terms(&argv(&["needle"]));
        assert_eq!(matching_indices(&tasks, &filter, |_| true), vec![2, 3, 4]);

        // With no filter, root trees are alphabetic but children remain
        // directly below their own root in durable file order.
        assert_eq!(
            matching_indices(&tasks, &Filter::default(), |_| true),
            vec![2, 3, 4, 5, 0, 1]
        );
    }

    #[test]
    fn priority_listing_keeps_unprioritized_ancestor() {
        let tasks = crate::todo::parse_file("Parent\n\t(A) child\nOther\n");
        assert_eq!(
            matching_indices(&tasks, &Filter::default(), |task| task.priority.is_some()),
            vec![0, 1]
        );
    }

    #[test]
    fn human_task_line_restores_literal_tabs() {
        let task = &crate::todo::parse_file("\t\tchild @home\n")[0];
        assert_eq!(task_line(task), "\t\tchild @home");
    }

    #[test]
    fn subtask_command_inserts_after_subtree_and_inherits_context() {
        let mut store = crate::core::test_support::build_store(
            "Parent @Paul\n\tExisting child @Paul\nSibling @phone\n",
        );
        assert_eq!(
            cmd_subtask(&mut store, &argv(&["1", "New", "child"]), false),
            0
        );
        assert_eq!(
            store.tasks()[2].editable_raw(),
            "2026-05-06 New child @Paul"
        );
        assert_eq!(store.tasks()[2].depth, 1);
        assert_eq!(store.tasks()[3].raw, "Sibling @phone");
    }

    #[test]
    fn hierarchy_commands_move_the_whole_subtree() {
        let mut store =
            crate::core::test_support::build_store("Parent\nSibling\n\tSibling child\nLast\n");
        assert_eq!(
            cmd_hierarchy(&mut store, &argv(&["2"]), false, HierarchyOp::Indent),
            0
        );
        assert_eq!(store.tasks()[1].depth, 1);
        assert_eq!(store.tasks()[2].depth, 2);

        assert_eq!(
            cmd_hierarchy(&mut store, &argv(&["2"]), false, HierarchyOp::Outdent),
            0
        );
        assert_eq!(store.tasks()[1].editable_raw(), "Sibling");
        assert_eq!(store.tasks()[1].depth, 0);
        assert_eq!(store.tasks()[2].editable_raw(), "Sibling child");
        assert_eq!(store.tasks()[2].depth, 1);
    }
}
