//! App-level mutation wrappers. Each resolves the cursor to an absolute task
//! index, delegates to the headless [`Store`](crate::core::Store), then maps the
//! returned outcome to a flash message and refreshes the visible cache/cursor.
//! All task logic (recurrence, persistence, reconciliation) lives in the store.

use super::types::{AddOutcome, EditField, Mode};
use super::{App, DEFAULT_NEW_TASK_CONTEXT, has_context_token};
use crate::core::AddOutcome as CoreAdd;
use crate::core::{
    CompleteOutcome, DeleteOutcome, EditOutcome, HierarchyOutcome, PriorityOutcome, TagOutcome,
    UndoOutcome,
};
use crate::nl;

impl App {
    pub fn toggle_complete(&mut self, abs: usize) {
        match self.store.toggle_complete(abs) {
            CompleteOutcome::Completed { abs } => {
                self.flash("completed");
                self.after_mutation(abs);
            }
            CompleteOutcome::CompletedSpawned { next, .. } => {
                self.flash("completed +next");
                self.after_structural_mutation(Some(next));
            }
            CompleteOutcome::Uncompleted { abs } => {
                self.flash("reopened");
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

    pub fn toggle_pending(&mut self, abs: usize) {
        let pending = self
            .store
            .tasks()
            .get(abs)
            .is_some_and(|task| task.priority == Some('P'));
        let next = (!pending).then_some('P');
        match self.store.set_priority_at(abs, next) {
            PriorityOutcome::Changed { abs, .. } => {
                self.flash(if pending {
                    "pending cleared"
                } else {
                    "pending"
                });
                self.after_mutation(abs);
            }
            PriorityOutcome::Aborted(reason) => self.handle_reconcile_abort(reason),
            PriorityOutcome::OutOfRange => {}
            PriorityOutcome::Error(error) => self.flash(format!("priority failed: {error}")),
        }
    }

    pub fn toggle_waiting(&mut self, abs: usize) {
        let waiting = self
            .store
            .tasks()
            .get(abs)
            .is_some_and(|task| task.priority == Some('W'));
        let next = (!waiting).then_some('W');
        match self.store.set_priority_at(abs, next) {
            PriorityOutcome::Changed { abs, .. } => {
                self.flash(if waiting {
                    "waiting cleared"
                } else {
                    "waiting"
                });
                self.after_mutation(abs);
            }
            PriorityOutcome::Aborted(reason) => self.handle_reconcile_abort(reason),
            PriorityOutcome::OutOfRange => {}
            PriorityOutcome::Error(error) => self.flash(format!("priority failed: {error}")),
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
        let promoted_children = self
            .store
            .tasks()
            .get(abs)
            .zip(self.store.tasks().get(abs + 1))
            .is_some_and(|(task, next)| next.depth > task.depth);
        match self.store.delete(abs) {
            DeleteOutcome::Deleted { .. } => {
                self.flash(if promoted_children {
                    "deleted; subtasks promoted"
                } else {
                    "deleted"
                });
                self.after_structural_mutation(None);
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
            let canonical = self.with_new_task_contexts(nl::format_as_todo_txt(&parsed));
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

        let text = self.with_new_task_contexts(text);
        let mut task = match crate::todo::parse_line(&text) {
            Ok(task) => task,
            Err(error) => {
                self.flash(format!("invalid: {error}"));
                return AddOutcome::Invalid;
            }
        };
        if let Err(error) = task.set_notes(self.edit_notes.text()) {
            self.flash(format!("invalid: {error}"));
            return AddOutcome::Invalid;
        }
        if self.add_already_done
            && let Err(error) = task.mark_done(self.store.today())
        {
            self.flash(format!("invalid: {error}"));
            return AddOutcome::Invalid;
        }
        let text = task.raw;
        let parent = self.draft_parent;
        let outcome = match parent {
            Some(parent_abs) => self.store.add_finalized_subtask(parent_abs, &text),
            None => self.store.add_finalized(&text),
        };
        match outcome {
            CoreAdd::Added { abs } => {
                self.draft_parent = None;
                let was_done = self.add_already_done;
                self.add_already_done = false;
                self.after_new_task(abs);
                self.flash(if parent.is_some() && was_done {
                    "completed sub-task added"
                } else if parent.is_some() {
                    "sub-task added"
                } else if was_done {
                    "completed task added"
                } else {
                    "added"
                });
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
        let notes = self.edit_notes.text().to_string();
        match self.store.edit_from_editor_with_notes(idx, &text, &notes) {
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

    /// Open both direct-edit fields for one task. The Notes caret starts at
    /// the end just like the task caret, while Task remains the initial focus.
    pub fn begin_task_edit(&mut self, abs: usize) -> bool {
        let Some(task) = self.store.tasks().get(abs) else {
            return false;
        };
        let text = task.editor_raw();
        let notes = task.notes.clone().unwrap_or_default();
        self.selection.enter_edit(abs);
        self.draft.set(text);
        self.edit_notes.set(notes);
        self.edit_field = EditField::Task;
        self.draft_parent = None;
        true
    }

    pub fn finish_task_edit(&mut self) {
        self.selection.exit_edit();
        self.edit_notes.clear();
        self.edit_field = EditField::Task;
        self.add_already_done = false;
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

    /// Prepare the ordinary add editor.
    pub fn begin_root_draft(&mut self) {
        self.draft_parent = None;
        self.edit_notes.clear();
        self.edit_field = EditField::Task;
        self.add_already_done = false;
        self.draft_clear();
    }

    /// Prepare a child editor for `parent_abs`. Contexts are inherited when
    /// the draft is saved, so the text field stays uncluttered while typing.
    pub fn begin_subtask_draft(&mut self, parent_abs: usize) {
        self.draft_parent = Some(parent_abs);
        self.edit_notes.clear();
        self.edit_field = EditField::Task;
        self.add_already_done = false;
        self.draft_clear();
    }

    pub fn cancel_task_draft(&mut self) {
        self.draft_parent = None;
        self.edit_notes.clear();
        self.edit_field = EditField::Task;
        self.add_already_done = false;
        self.draft_clear();
    }

    pub fn add_already_done(&self) -> bool {
        self.add_already_done
    }

    pub fn toggle_add_already_done(&mut self) {
        if self.selection.editing().is_none() {
            self.add_already_done = !self.add_already_done;
            self.edit_field = EditField::AlreadyDone;
        }
    }

    pub fn draft_parent(&self) -> Option<usize> {
        self.draft_parent
    }

    /// Arm a subtree move. The next task chosen by click or keyboard becomes
    /// the new parent; keeping the source separate from the cursor lets the
    /// user travel anywhere in the visible list before confirming.
    pub fn indent_task(&mut self, abs: usize) {
        if self.store.tasks().get(abs).is_none() {
            return;
        }
        self.pending_nest = Some(abs);
        self.mode = Mode::Normal;
        self.clear_visual_selection();
        self.clear_flash();
    }

    pub fn pending_nest_source(&self) -> Option<usize> {
        self.pending_nest
    }

    pub fn cancel_pending_nest(&mut self) {
        if self.pending_nest.take().is_some() {
            self.flash("move canceled");
        }
    }

    /// Finish the armed move beneath `parent_abs`. Invalid self/descendant
    /// targets leave the chooser armed so a stray click is easy to recover
    /// from; selecting the existing direct parent simply closes it.
    pub fn nest_pending_under(&mut self, parent_abs: usize) {
        let Some(abs) = self.pending_nest else {
            return;
        };
        if self.store.tasks().get(abs).is_none() {
            self.pending_nest = None;
            self.flash("task list changed — move canceled");
            return;
        }
        if self.store.tasks().get(parent_abs).is_none() {
            self.flash("choose a task as the parent");
            return;
        }
        let end = subtree_end(self.store.tasks(), abs);
        if parent_abs == abs {
            self.flash("choose a different task as the parent");
            return;
        }
        if (abs..end).contains(&parent_abs) {
            self.flash("a task cannot be nested under its own sub-task");
            return;
        }
        if task_parent(self.store.tasks(), abs) == Some(parent_abs) {
            self.pending_nest = None;
            self.flash("already nested under that task");
            return;
        }
        let outcome = self.store.move_subtree_under(abs, parent_abs);
        match outcome {
            HierarchyOutcome::Changed { abs, .. } => {
                self.pending_nest = None;
                self.flash("moved under selected task");
                self.after_structural_mutation(Some(abs));
            }
            HierarchyOutcome::Unchanged => self.flash("choose another parent task"),
            HierarchyOutcome::OutOfRange => {
                self.pending_nest = None;
                self.flash("task list changed — move canceled");
            }
            HierarchyOutcome::Aborted(reason) => {
                self.pending_nest = None;
                self.handle_reconcile_abort(reason);
            }
            HierarchyOutcome::Error(error) => {
                self.pending_nest = None;
                self.flash(format!("move failed: {error}"));
            }
        }
    }

    pub fn outdent_task(&mut self, abs: usize) {
        let outcome = self.store.outdent_subtree(abs);
        self.apply_hierarchy_outcome(outcome, "outdented", "already at root");
    }

    fn apply_hierarchy_outcome(
        &mut self,
        outcome: HierarchyOutcome,
        message: &str,
        unchanged: &str,
    ) {
        match outcome {
            HierarchyOutcome::Changed { abs, .. } => {
                self.flash(message);
                self.after_structural_mutation(Some(abs));
            }
            HierarchyOutcome::Unchanged => self.flash(unchanged),
            HierarchyOutcome::OutOfRange => {}
            HierarchyOutcome::Aborted(reason) => self.handle_reconcile_abort(reason),
            HierarchyOutcome::Error(error) => self.flash(format!("move failed: {error}")),
        }
    }

    fn with_new_task_contexts(&self, mut text: String) -> String {
        if has_context_token(&text) {
            return text;
        }
        let inherited = self
            .draft_parent
            .and_then(|parent| self.store.tasks().get(parent))
            .map(|task| task.contexts.as_slice());
        match inherited {
            Some(contexts) if !contexts.is_empty() => {
                for context in contexts {
                    let token = format!("@{context}");
                    text.push(' ');
                    text.push_str(&token);
                }
                text
            }
            _ => with_default_context(text),
        }
    }

    pub fn undo(&mut self) {
        match self.store.undo() {
            UndoOutcome::Undone => {
                self.flash("undo");
                self.after_structural_mutation(None);
            }
            UndoOutcome::Nothing => {}
            UndoOutcome::Aborted(r) => self.handle_reconcile_abort(r),
            UndoOutcome::Error(e) => self.flash(format!("write failed: {e}")),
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

fn task_parent(tasks: &[crate::todo::Task], abs: usize) -> Option<usize> {
    let depth = tasks.get(abs)?.depth;
    if depth == 0 {
        return None;
    }
    (0..abs)
        .rev()
        .find(|&index| tasks[index].depth + 1 == depth)
}

fn subtree_end(tasks: &[crate::todo::Task], abs: usize) -> usize {
    let Some(root) = tasks.get(abs) else {
        return abs;
    };
    let mut end = abs + 1;
    while end < tasks.len() && tasks[end].depth > root.depth {
        end += 1;
    }
    end
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use crate::app::test_support::{build_app, test_path};
    use crate::app::{Mode, Sort};

    #[test]
    fn open_file_rebinds_path_body_and_resets_cursor() {
        let mut app = build_app("old one\nold two\nold three\n");
        app.cursor = 2;
        let new_path = test_path();
        app.open_file(new_path.clone(), "fresh task\n".into());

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
    fn pending_toggle_sets_and_clears_the_dedicated_priority() {
        let mut app = build_app("Draft report @Paul\n");

        app.toggle_pending(0);
        assert_eq!(app.tasks()[0].priority, Some('P'));
        assert_eq!(app.tasks()[0].editable_raw(), "(P) Draft report @Paul");
        assert_eq!(app.flash_active(), Some("pending"));

        app.toggle_pending(0);
        assert_eq!(app.tasks()[0].priority, None);
        assert_eq!(app.tasks()[0].editable_raw(), "Draft report @Paul");
        assert_eq!(app.flash_active(), Some("pending cleared"));
    }

    #[test]
    fn waiting_toggle_sets_and_clears_the_dedicated_priority() {
        let mut app = build_app("Ask Alice for the dataset @Paul\n");

        app.toggle_waiting(0);
        assert_eq!(app.tasks()[0].priority, Some('W'));
        assert_eq!(
            app.tasks()[0].editable_raw(),
            "(W) Ask Alice for the dataset @Paul"
        );
        assert_eq!(app.flash_active(), Some("waiting"));

        app.toggle_waiting(0);
        assert_eq!(app.tasks()[0].priority, None);
        assert_eq!(
            app.tasks()[0].editable_raw(),
            "Ask Alice for the dataset @Paul"
        );
        assert_eq!(app.flash_active(), Some("waiting cleared"));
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
    fn direct_editor_loads_and_saves_separate_notes_field() {
        let mut app =
            build_app(r#"2026-05-01 Draft report @Paul notes:"Confirm with Mayo before sending""#);
        assert!(app.begin_task_edit(0));
        assert_eq!(app.draft.text(), "Draft report @Paul");
        assert_eq!(app.edit_notes().text(), "Confirm with Mayo before sending");
        assert_eq!(app.edit_field(), crate::app::EditField::Task);

        app.edit_toggle_field();
        app.input_insert_char('!');
        app.save_edit();
        assert_eq!(
            app.tasks()[0].notes.as_deref(),
            Some("Confirm with Mayo before sending!")
        );
        assert!(!app.tasks()[0].editable_raw().contains("Confirm with Mayo"));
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
            "Pay rent It's part of project home @bank due:2026-06-01 rec:+1m t:-3d"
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
        assert!(app.tasks()[0].editable_raw().ends_with("Buy milk @Paul"));
        assert_eq!(app.tasks()[0].contexts, vec!["Paul"]);
        assert_eq!(app.flash_active(), Some("added"));
    }

    #[test]
    fn add_from_draft_saves_optional_notes_and_already_completed_state() {
        let mut app = build_app("");
        app.begin_root_draft();
        app.draft_set("Retrospective follow-up @Personal".into());
        app.edit_set_field(crate::app::EditField::Notes);
        for character in "Completed before I captured it".chars() {
            app.input_insert_char(character);
        }
        app.toggle_add_already_done();

        assert_eq!(app.add_from_draft(), crate::app::AddOutcome::Saved);

        let task = &app.tasks()[0];
        assert!(task.done);
        assert_eq!(task.done_date.as_deref(), Some("2026-05-06"));
        assert_eq!(task.created_date.as_deref(), Some("2026-05-06"));
        assert_eq!(
            task.notes.as_deref(),
            Some("Completed before I captured it")
        );
        assert!(task.raw.starts_with("x 2026-05-06 2026-05-06 "));
        assert!(
            task.raw
                .contains(r#"notes:"Completed before I captured it""#)
        );
        assert_eq!(app.cur_abs(), Some(0));
        assert_eq!(app.flash_active(), Some("completed task added"));
    }

    #[test]
    fn adding_a_hidden_task_clears_filters_and_reveals_done_and_future_rows() {
        let mut app = build_app("Existing @Paul\n");
        app.set_context_filter(Some("Paul".into()));
        app.set_search("Existing".into());
        app.prefs.show_done = false;
        app.prefs.show_future = false;
        app.begin_root_draft();
        app.draft_set("Captured elsewhere @Tanishq t:2026-06-01".into());
        app.toggle_add_already_done();

        assert_eq!(app.add_from_draft(), crate::app::AddOutcome::Saved);

        assert!(!app.filter().has_any());
        assert!(app.prefs.show_done);
        assert!(app.prefs.show_future);
        let abs = app.cur_abs().expect("new task should be selected");
        assert!(app.tasks()[abs].raw.contains("Captured elsewhere"));
        assert!(app.tasks()[abs].done);
    }

    #[test]
    fn context_only_fallback_preserves_unrelated_visibility_preferences() {
        let mut app = build_app("Existing @Paul\n");
        app.set_context_filter(Some("Paul".into()));
        app.prefs.show_done = false;
        app.prefs.show_future = false;
        app.begin_root_draft();
        app.draft_set("Visible after fallback @Tanishq".into());

        assert_eq!(app.add_from_draft(), crate::app::AddOutcome::Saved);

        assert!(!app.filter().has_any());
        assert!(!app.prefs.show_done);
        assert!(!app.prefs.show_future);
        let abs = app.cur_abs().expect("new task should be selected");
        assert!(app.tasks()[abs].raw.contains("Visible after fallback"));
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
        assert_eq!(
            app.tasks()[0].editable_raw(),
            "(W) 2026-05-06 waiting for Alice @Paul"
        );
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

    #[test]
    fn subtask_draft_flow_inherits_parent_contexts() {
        let mut app = build_app("Parent @Paul @Sophont\nNext\n");
        app.begin_subtask_draft(0);
        app.draft_set("Child".into());
        assert_eq!(app.add_from_draft(), crate::app::AddOutcome::Saved);
        assert_eq!(app.tasks()[1].depth, 1);
        assert_eq!(app.tasks()[1].contexts, vec!["Paul", "Sophont"]);
        assert_eq!(app.tasks()[2].raw, "Next");
    }

    #[test]
    fn subtask_insert_clears_visual_indices_shifted_by_the_child() {
        let mut app = build_app("Parent @Paul\nSelected sibling\n");
        app.selection.toggle(1);
        app.mode = Mode::Visual;
        app.begin_subtask_draft(0);
        app.draft_set("New child".into());

        assert_eq!(app.add_from_draft(), crate::app::AddOutcome::Saved);

        assert_eq!(app.tasks()[1].editable_raw(), "2026-05-06 New child @Paul");
        assert_eq!(app.tasks()[2].raw, "Selected sibling");
        assert!(app.selection.is_empty());
        assert_eq!(app.mode, Mode::Visual);
    }

    #[test]
    fn tab_arms_an_explicit_parent_choice_without_moving_early() {
        let mut app = build_app("(B) First\n(A) Target\n(C) Moving\n");
        app.prefs.sort = Sort::Priority;
        app.recompute_visible();
        assert_eq!(app.visible_indices(), &[1, 0, 2]);

        app.indent_task(2);

        assert_eq!(app.pending_nest_source(), Some(2));
        assert_eq!(app.tasks()[2].depth, 0);
        assert_eq!(app.flash_active(), None);

        app.nest_pending_under(1);

        assert_eq!(app.tasks()[0].raw, "(B) First");
        assert_eq!(app.tasks()[1].raw, "(A) Target");
        assert_eq!(app.tasks()[2].editable_raw(), "(C) Moving");
        assert_eq!(app.tasks()[2].depth, 1);
        assert_eq!(app.pending_nest_source(), None);
    }

    #[test]
    fn choosing_a_parent_exits_visual_and_clears_stale_indices() {
        let mut app = build_app("(B) First\n(A) Selected target\n(C) Moving\n");
        app.prefs.sort = Sort::Priority;
        app.recompute_visible();
        app.selection.toggle(1);
        app.mode = Mode::Visual;

        app.indent_task(2);

        assert!(app.selection.is_empty());
        assert_eq!(app.mode, Mode::Normal);
        app.nest_pending_under(1);
        assert_eq!(app.tasks()[1].raw, "(A) Selected target");
        assert_eq!(app.tasks()[2].editable_raw(), "(C) Moving");
        assert_eq!(app.tasks()[2].depth, 1);
    }

    #[test]
    fn invalid_self_or_descendant_parent_keeps_the_choice_armed() {
        let mut app = build_app("Moving\n\tMoving child\nOther\n");

        app.indent_task(0);
        app.nest_pending_under(0);
        assert_eq!(app.pending_nest_source(), Some(0));
        assert_eq!(
            app.flash_active(),
            Some("choose a different task as the parent")
        );

        app.nest_pending_under(1);
        assert_eq!(app.pending_nest_source(), Some(0));
        assert_eq!(
            app.flash_active(),
            Some("a task cannot be nested under its own sub-task")
        );
        assert_eq!(app.tasks()[0].depth, 0);
        assert_eq!(app.tasks()[1].depth, 1);
    }

    #[test]
    fn chosen_parent_can_live_in_another_branch_and_at_another_depth() {
        let mut app = build_app(
            "First parent\n\
             \t(A) First child\n\
             Second parent\n\
             \t(B) Second child\n",
        );
        app.prefs.sort = Sort::Priority;
        app.recompute_visible();
        app.indent_task(3);
        app.nest_pending_under(1);

        let shape = app
            .tasks()
            .iter()
            .map(|task| (task.editable_raw(), task.depth))
            .collect::<Vec<_>>();
        assert_eq!(
            shape,
            vec![
                ("First parent".to_string(), 0),
                ("(A) First child".to_string(), 1),
                ("(B) Second child".to_string(), 2),
                ("Second parent".to_string(), 0),
            ]
        );
    }

    #[test]
    fn delete_parent_explains_that_children_are_promoted() {
        let mut app = build_app("Parent\n\tChild\nSibling\n");

        app.delete(0);

        assert_eq!(app.tasks()[0].editable_raw(), "Child");
        assert_eq!(app.tasks()[0].depth, 0);
        assert_eq!(app.flash_active(), Some("deleted; subtasks promoted"));
    }

    #[test]
    fn delete_and_undo_each_clear_visual_indices() {
        let mut app = build_app("First\nSecond\nSelected third\n");
        app.selection.toggle(2);
        app.mode = Mode::Visual;

        app.delete(0);

        assert_eq!(app.tasks()[1].raw, "Selected third");
        assert!(app.selection.is_empty());

        app.selection.toggle(1);
        app.undo();

        assert_eq!(app.tasks()[2].raw, "Selected third");
        assert!(app.selection.is_empty());
    }
}
