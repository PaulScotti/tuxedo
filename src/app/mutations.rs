//! App-level mutation wrappers. Each resolves the cursor to an absolute task
//! index, delegates to the headless [`Store`](crate::core::Store), then maps the
//! returned outcome to a flash message and refreshes the visible cache/cursor.
//! All task logic (recurrence, persistence, reconciliation) lives in the store.

use super::App;
use super::types::{AddOutcome, View};
use crate::core::AddOutcome as CoreAdd;
use crate::core::{
    ArchiveDeleteOutcome, ArchiveOutcome, CompleteOutcome, DeleteOutcome, EditOutcome,
    PriorityOutcome, TagOutcome, UnarchiveOutcome, UndoOutcome,
};
use crate::nl;
use crate::note;

const DEFAULT_NEW_TASK_CONTEXT: &str = "@Paul";

impl App {
    pub fn toggle_complete(&mut self, abs: usize) {
        match self.store.toggle_complete(abs) {
            CompleteOutcome::Completed { abs } => {
                self.flash("completed");
                self.after_mutation(abs);
            }
            CompleteOutcome::CompletedSpawned { next, .. } => {
                self.flash("completed +next");
                self.after_mutation(next);
            }
            CompleteOutcome::Uncompleted { abs } => {
                self.flash("uncompleted");
                self.after_mutation(abs);
            }
            CompleteOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            CompleteOutcome::OutOfRange => {}
            CompleteOutcome::Error(e) => self.flash(format!("complete failed: {e}")),
        }
    }

    pub fn cycle_priority(&mut self, abs: usize) {
        match self.store.cycle_priority(abs) {
            PriorityOutcome::Changed { abs, .. } => self.after_mutation(abs),
            PriorityOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            PriorityOutcome::OutOfRange => {}
            PriorityOutcome::Error(e) => self.flash(format!("priority failed: {e}")),
        }
    }

    pub fn set_priority(&mut self, abs: usize, priority: char) {
        match self.store.set_priority_at(abs, Some(priority)) {
            PriorityOutcome::Changed { abs, .. } => self.after_mutation(abs),
            PriorityOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            PriorityOutcome::OutOfRange => {}
            PriorityOutcome::Error(e) => self.flash(format!("priority failed: {e}")),
        }
    }

    pub fn clear_priority(&mut self, abs: usize) {
        match self.store.set_priority_at(abs, None) {
            PriorityOutcome::Changed { abs, .. } => self.after_mutation(abs),
            PriorityOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            PriorityOutcome::OutOfRange => {}
            PriorityOutcome::Error(e) => self.flash(format!("priority failed: {e}")),
        }
    }

    pub fn delete(&mut self, abs: usize) {
        match self.store.delete(abs) {
            DeleteOutcome::Deleted { .. } => {
                self.flash("deleted");
                self.recompute_visible();
                self.clamp_cursor();
            }
            DeleteOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            DeleteOutcome::OutOfRange => {}
            DeleteOutcome::Error(e) => self.flash(format!("write failed: {e}")),
        }
    }

    pub fn add_from_draft(&mut self) -> AddOutcome {
        let text = self.draft.text().trim().to_string();
        if text.is_empty() {
            return AddOutcome::Empty;
        }

        // Natural-language pre-pass. If the buffer reads like prose and the
        // parser extracted anything structured, rewrite the draft to canonical
        // todo.txt and bail before saving — the user's *next* Enter saves the
        // now-canonical form through the store.
        if nl::looks_like_natural_language(&text)
            && let Ok(today) = chrono::NaiveDate::parse_from_str(self.store.today(), "%Y-%m-%d")
            && let Some(parsed) = nl::try_parse(&text, today)
        {
            let canonical = with_default_context(nl::format_as_todo_txt(&parsed));
            if canonical != text {
                let body_was_filled = !parsed.body.trim().is_empty();
                self.draft_set(canonical);
                if body_was_filled {
                    self.flash("parsed natural language; press Enter to save");
                } else {
                    self.flash("parsed; please edit the body, then Enter to save");
                }
                return AddOutcome::Parsed;
            }
        }

        let text = with_default_context(text);
        match self.store.add_finalized(&text) {
            CoreAdd::Added { abs } => {
                let ai_project = self.start_ai_project_for(abs);
                self.after_mutation(abs);
                match ai_project {
                    Ok(true) => self.flash("added; AI categorizing project..."),
                    Ok(false) => self.flash("added"),
                    Err(error) => self.flash(error),
                }
                AddOutcome::Saved
            }
            CoreAdd::Empty => AddOutcome::Empty,
            CoreAdd::Aborted(r) => {
                self.handle_reconcile_abort(r);
                AddOutcome::Invalid
            }
            CoreAdd::Error(e) => {
                self.flash(format!("invalid: {e}"));
                AddOutcome::Invalid
            }
        }
    }

    pub fn save_edit(&mut self) {
        let Some(idx) = self.selection.editing() else {
            return;
        };
        let text = self.draft.text().to_string();
        match self.store.edit_line(idx, &text) {
            EditOutcome::Saved { abs } => {
                self.flash("saved");
                self.after_mutation(abs);
            }
            // Empty draft / vanished index: quiet no-op, as before.
            EditOutcome::Empty | EditOutcome::OutOfRange | EditOutcome::TermNotFound => {}
            EditOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            EditOutcome::Error(e) => self.flash(format!("invalid: {e}")),
        }
    }

    pub fn add_project_to_current(&mut self, name: &str) {
        let Some(abs) = self.cur_abs() else {
            return;
        };
        match self.store.add_project(abs, name) {
            TagOutcome::Added { abs, name } => {
                self.flash(format!("+{name}"));
                self.after_mutation(abs);
            }
            TagOutcome::Removed { .. } | TagOutcome::Unchanged | TagOutcome::OutOfRange => {}
            TagOutcome::InvalidName => self.flash("invalid project name"),
            TagOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            TagOutcome::Error(e) => self.flash(format!("invalid: {e}")),
        }
    }

    pub fn toggle_context_on_current(&mut self, name: &str) {
        let Some(abs) = self.cur_abs() else {
            return;
        };
        match self.store.toggle_context(abs, name) {
            TagOutcome::Added { abs, name } => {
                self.flash(format!("@{name}"));
                self.after_mutation(abs);
            }
            TagOutcome::Removed { abs, name } => {
                self.flash(format!("removed @{name}"));
                self.after_mutation(abs);
            }
            TagOutcome::Unchanged | TagOutcome::OutOfRange => {}
            TagOutcome::InvalidName => self.flash("invalid context name"),
            TagOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            TagOutcome::Error(e) => self.flash(format!("invalid: {e}")),
        }
    }

    pub fn open_note_for_current(&mut self) {
        self.open_note_for_current_with_create(false);
    }

    pub fn create_or_open_note_for_current(&mut self) {
        self.open_note_for_current_with_create(true);
    }

    fn open_note_for_current_with_create(&mut self, create: bool) {
        let Some(task) = self.cur_task().cloned() else {
            return;
        };
        let target = match note::target_for_task(&task, self.notes_dir()) {
            Ok(target) => target,
            Err(error) => {
                self.flash(format!("note unavailable: {error}"));
                return;
            }
        };

        match note::safe_existing_path(self.notes_dir(), &target) {
            Ok(path) => {
                self.queue_editor_path(path);
                return;
            }
            Err(error) if error.is_not_found() => {}
            Err(error) => {
                self.flash(format!("note unavailable: {error}"));
                return;
            }
        }

        if !create {
            self.flash(if target.existed_in_task {
                "note missing; press O to create"
            } else {
                "no note; press O to create"
            });
            return;
        }
        if !target.existed_in_task && matches!(self.view(), View::Archive) {
            self.flash("archived task has no note");
            return;
        }

        let contents = note::note_template(&task);
        let created_path = match note::create_note_file(self.notes_dir(), &target, &contents) {
            Ok(path) => path,
            Err(error) => {
                self.flash(format!("note create failed: {error}"));
                return;
            }
        };

        if !target.existed_in_task {
            let Some(abs) = self.cur_task_index_in_tasks() else {
                let _ = std::fs::remove_file(&created_path);
                return;
            };
            let token = match note::token_for_rel(&target.rel) {
                Ok(token) => token,
                Err(error) => {
                    let _ = std::fs::remove_file(&created_path);
                    self.flash(format!("note link failed: {error}"));
                    return;
                }
            };
            match self.store.append_at(abs, &token) {
                EditOutcome::Saved { abs } => self.after_mutation(abs),
                EditOutcome::Aborted(reason) => {
                    let _ = std::fs::remove_file(&created_path);
                    self.handle_reconcile_abort(reason);
                    return;
                }
                EditOutcome::Error(error) => {
                    let _ = std::fs::remove_file(&created_path);
                    self.flash(format!("note link failed: {error}"));
                    return;
                }
                EditOutcome::Empty | EditOutcome::OutOfRange | EditOutcome::TermNotFound => {
                    let _ = std::fs::remove_file(&created_path);
                    return;
                }
            }
        }
        self.queue_editor_path(created_path);
    }

    pub fn undo(&mut self) {
        match self.store.undo() {
            UndoOutcome::Undone => {
                self.flash("undo");
                self.recompute_visible();
                self.clamp_cursor();
            }
            UndoOutcome::Nothing => {}
            UndoOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            UndoOutcome::Error(e) => self.flash(format!("write failed: {e}")),
        }
    }

    pub fn archive_completed(&mut self) {
        match self.store.archive_completed() {
            ArchiveOutcome::Archived { count } => {
                self.flash(format!("archived {count}"));
                self.recompute_visible();
                self.clamp_cursor();
            }
            ArchiveOutcome::Nothing => self.flash("nothing to archive"),
            ArchiveOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            ArchiveOutcome::Error(e) => self.flash(format!("archive failed: {e}")),
        }
    }

    /// Move an archived task back into the live list. `archive_idx` indexes
    /// `archive().tasks()` (the cursor source in Archive view).
    pub fn unarchive(&mut self, archive_idx: usize) {
        match self.store.unarchive(archive_idx) {
            UnarchiveOutcome::Unarchived => {
                self.flash("unarchived");
                self.recompute_visible();
                self.clamp_cursor();
            }
            UnarchiveOutcome::OutOfRange => {}
            UnarchiveOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            UnarchiveOutcome::DoneReloaded => {
                self.flash("done.txt changed on disk — reloaded");
                self.recompute_visible();
                self.clamp_cursor();
            }
            UnarchiveOutcome::Error(e) => self.flash(format!("unarchive failed: {e}")),
        }
    }

    /// Permanently remove an archived task from `done.txt`.
    pub fn archive_delete(&mut self, archive_idx: usize) {
        match self.store.archive_delete(archive_idx) {
            ArchiveDeleteOutcome::Deleted => {
                self.flash("deleted from archive");
                self.recompute_visible();
                self.clamp_cursor();
            }
            ArchiveDeleteOutcome::OutOfRange => {}
            ArchiveDeleteOutcome::DoneReloaded => {
                self.flash("done.txt changed on disk — reloaded");
                self.recompute_visible();
                self.clamp_cursor();
            }
            ArchiveDeleteOutcome::Error(e) => self.flash(format!("delete failed: {e}")),
        }
    }
}

fn with_default_context(text: String) -> String {
    if has_context_token(&text) {
        text
    } else {
        format!("{text} {DEFAULT_NEW_TASK_CONTEXT}")
    }
}

fn has_context_token(text: &str) -> bool {
    crate::todo::tokens(text).into_iter().any(|token| {
        token
            .raw
            .strip_prefix('@')
            .is_some_and(|ctx| !ctx.is_empty())
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use crate::app::test_support::{build_app, test_path};
    use crate::config::Config;

    fn build_app_with_config(raw: &str, config: Config) -> crate::app::App {
        let path = test_path();
        std::fs::write(&path, raw).expect("seed app-test todo file");
        crate::app::App::new(path, raw.to_string(), "2026-05-06".into(), config)
    }

    #[test]
    fn open_file_rebinds_path_body_and_resets_cursor() {
        let mut app = build_app("old one\nold two\nold three\n");
        app.cursor = 2;
        let new_path = test_path();
        let done = new_path.parent().expect("temp parent").join("done.txt");

        app.open_file(new_path.clone(), done, "fresh task\n".into());

        assert_eq!(
            app.file_path, new_path,
            "file_path must point at the new file"
        );
        assert_eq!(app.tasks().len(), 1, "tasks must reflect the new body");
        assert_eq!(app.tasks()[0].raw, "fresh task");
        assert_eq!(
            app.visible_indices().len(),
            1,
            "visible cache must be recomputed"
        );
        assert_eq!(app.cursor, 0, "cursor must reset for the new file");
    }

    #[test]
    fn add_project_rejects_whitespace_in_name() {
        let mut app = build_app("a +health\n");
        app.add_project_to_current("two words");
        assert_eq!(app.tasks()[0].projects, vec!["health"]);
        assert_eq!(app.tasks()[0].raw, "a +health");
        assert_eq!(app.flash_active(), Some("invalid project name"));
    }

    #[test]
    fn add_project_accepts_dashes_underscores_unicode() {
        let mut app = build_app("a\n");
        app.add_project_to_current("life-admin_2026");
        assert_eq!(app.tasks()[0].projects, vec!["life-admin_2026"]);
        app.add_project_to_current("café");
        assert_eq!(app.tasks()[0].projects, vec!["life-admin_2026", "café"]);
    }

    #[test]
    fn toggle_complete_flashes_completed_then_spawned() {
        let mut app = build_app("a\n");
        app.toggle_complete(0);
        assert!(app.tasks()[0].done);
        assert_eq!(app.flash_active(), Some("completed"));

        let mut app = build_app("(A) 2026-04-15 Pay rent due:2026-04-15 rec:+1m\n");
        app.toggle_complete(0);
        assert_eq!(app.tasks().len(), 2);
        assert_eq!(app.flash_active(), Some("completed +next"));
    }

    #[test]
    fn toggle_context_rejects_whitespace_in_name() {
        let mut app = build_app("a @home\n");
        app.toggle_context_on_current("two words");
        assert_eq!(app.tasks()[0].contexts, vec!["home"]);
        assert_eq!(app.tasks()[0].raw, "a @home");
        assert_eq!(app.flash_active(), Some("invalid context name"));
    }

    #[test]
    fn create_note_writes_then_links_and_queues_editor() {
        let notes = test_path().with_extension("notes");
        let mut app = build_app_with_config(
            "Write PR summary +work @desk\n",
            Config {
                notes_dir: Some(notes.to_string_lossy().into_owned()),
                ..Config::default()
            },
        );
        app.create_or_open_note_for_current();
        let linked = app.tasks()[0].notes.first().expect("note token").clone();
        let path = notes.join(linked);
        assert!(path.is_file());
        assert_eq!(
            app.take_pending_editor_path(),
            Some(path.canonicalize().unwrap())
        );
        assert!(
            std::fs::read_to_string(path)
                .unwrap()
                .starts_with("# Write PR summary\n")
        );
        let _ = std::fs::remove_dir_all(notes);
    }

    #[test]
    fn note_traversal_is_rejected_without_mutating_task() {
        let notes = test_path().with_extension("notes");
        let raw = r#"Task note:"../outside.md""#;
        let mut app = build_app_with_config(
            raw,
            Config {
                notes_dir: Some(notes.to_string_lossy().into_owned()),
                ..Config::default()
            },
        );
        app.create_or_open_note_for_current();
        assert_eq!(app.tasks()[0].raw, raw);
        assert!(app.take_pending_editor_path().is_none());
        assert!(
            app.flash_active()
                .is_some_and(|message| message.contains("parent traversal"))
        );
        assert!(!notes.exists());
    }

    #[test]
    fn opens_existing_quoted_multiword_note() {
        let notes = test_path().with_extension("notes");
        let path = notes.join("projects/Work Brief.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "# Existing\n").unwrap();
        let mut app = build_app_with_config(
            r#"Task note:"projects/Work Brief.md""#,
            Config {
                notes_dir: Some(notes.to_string_lossy().into_owned()),
                ..Config::default()
            },
        );
        app.open_note_for_current();
        assert_eq!(
            app.take_pending_editor_path(),
            Some(path.canonicalize().unwrap())
        );
        let _ = std::fs::remove_dir_all(notes);
    }

    #[test]
    fn add_from_draft_rewrites_nl_prose_into_canonical_draft() {
        let mut app = build_app("");
        app.draft_set(
            "Pay rent monthly on the first of the month, show the todo 3 days before the due date. \
             It's part of project home and context bank"
                .into(),
        );
        let outcome = app.add_from_draft();
        assert_eq!(outcome, crate::app::AddOutcome::Parsed);
        assert_eq!(app.tasks().len(), 0);
        assert_eq!(
            app.draft.text(),
            "Pay rent +home @bank due:2026-06-01 rec:+1m t:-3d"
        );
        assert_eq!(
            app.flash_active(),
            Some("parsed natural language; press Enter to save")
        );
    }

    #[test]
    fn add_from_draft_second_call_saves_canonical_form() {
        let mut app = build_app("");
        app.draft_set("Buy milk tomorrow".into());
        assert_eq!(app.add_from_draft(), crate::app::AddOutcome::Parsed);
        assert_eq!(app.tasks().len(), 0);
        assert_eq!(app.draft.text(), "Buy milk due:2026-05-07 @Paul");
        let outcome = app.add_from_draft();
        assert_eq!(outcome, crate::app::AddOutcome::Saved);
        assert_eq!(app.tasks().len(), 1);
        assert!(app.tasks()[0].raw.contains("Buy milk"));
        assert_eq!(app.tasks()[0].due.as_deref(), Some("2026-05-07"));
        assert_eq!(app.tasks()[0].contexts, vec!["Paul"]);
    }

    #[test]
    fn add_from_draft_plain_words_save_on_first_enter() {
        let mut app = build_app("");
        app.draft_set("Buy milk".into());
        let outcome = app.add_from_draft();
        assert_eq!(outcome, crate::app::AddOutcome::Saved);
        assert_eq!(app.tasks().len(), 1);
        assert!(app.tasks()[0].raw.ends_with("Buy milk @Paul"));
        assert_eq!(app.tasks()[0].contexts, vec!["Paul"]);
        assert_eq!(app.flash_active(), Some("added"));
    }

    #[test]
    fn add_from_draft_waiting_defaults_to_w_priority() {
        let mut app = build_app("");
        app.draft_set("waiting for Alice".into());
        let outcome = app.add_from_draft();
        assert_eq!(outcome, crate::app::AddOutcome::Saved);
        assert_eq!(app.tasks().len(), 1);
        assert_eq!(app.tasks()[0].priority, Some('W'));
        assert_eq!(app.tasks()[0].contexts, vec!["Paul"]);
        assert_eq!(app.tasks()[0].raw, "(W) 2026-05-06 waiting for Alice @Paul");
    }

    #[test]
    fn add_from_draft_keeps_explicit_context() {
        let mut app = build_app("");
        app.draft_set("Buy milk @errands".into());
        let outcome = app.add_from_draft();
        assert_eq!(outcome, crate::app::AddOutcome::Saved);
        assert_eq!(app.tasks().len(), 1);
        assert_eq!(app.tasks()[0].contexts, vec!["errands"]);
        assert!(!app.tasks()[0].raw.contains("@Paul"));
    }
}
