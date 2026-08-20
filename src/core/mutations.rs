use super::Store;
use super::outcome::{
    AddOutcome, BulkCompleteOutcome, BulkDeleteOutcome, CompleteOutcome, DeleteOutcome,
    EditOutcome, HierarchyOutcome, PriorityOutcome, Reconcile, StoreError, TagOutcome,
};
use crate::recurrence::{self, RecSpec};
use crate::todo::{self, TagError};

impl Store {
    /// Persist one ordinary live-task mutation, recording undo only after the
    /// write succeeds. A reported write failure must leave both the task list
    /// and undo history exactly as they were before the attempted mutation.
    fn persist_mutation(
        &mut self,
        previous_tasks: Vec<todo::Task>,
        touched: &[usize],
    ) -> Result<(), StoreError> {
        if !touched.is_empty() {
            let modified_date = self.today.clone();
            for &index in touched {
                let Some(task) = self.tasks.get_mut(index) else {
                    debug_assert!(false, "touched task index {index} is out of range");
                    continue;
                };
                let normalized =
                    match crate::inbox::ensure_recurrence_due(task.clone(), &modified_date) {
                        Ok(task) => task,
                        Err(error) => {
                            self.tasks = previous_tasks;
                            return Err(StoreError::Parse(error));
                        }
                    };
                *task = normalized;
                if let Err(error) = task.set_modified_date(&modified_date) {
                    self.tasks = previous_tasks;
                    return Err(StoreError::Parse(error));
                }
            }
        }
        match self.persist() {
            Ok(()) => {
                self.history.push(previous_tasks);
                Ok(())
            }
            Err(error) => {
                self.tasks = previous_tasks;
                Err(error)
            }
        }
    }

    pub fn toggle_complete(&mut self, abs: usize) -> CompleteOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return CompleteOutcome::Aborted(other),
        }
        let Some(t) = self.tasks.get(abs) else {
            return CompleteOutcome::OutOfRange;
        };
        let was_done = t.done;
        // Capture rec/due/raw of the pre-completion task — `mark_done` rewrites
        // `raw` (and strips priority), so the next-instance build must read
        // these before the mutation lands.
        let rec_spec = if was_done {
            None
        } else {
            t.rec.as_deref().and_then(recurrence::parse_rec_spec)
        };
        let raw_before = t.raw.clone();
        let due_before = t.due.clone();
        let depth_before = t.depth;
        let parent_before = task_parent(&self.tasks, abs);

        let previous_tasks = self.tasks.clone();
        let result = if was_done {
            self.tasks[abs].unmark_done()
        } else {
            self.tasks[abs].mark_done(&self.today)
        };
        match result {
            Ok(()) => {
                let spawned = rec_spec.and_then(|spec| {
                    let next_raw = build_next_instance(
                        &raw_before,
                        due_before.as_deref(),
                        &spec,
                        &self.today,
                    )?;
                    // A single occurrence yields at most one live successor.
                    let identity = recurrence_identity(&next_raw);
                    let already_live = self.tasks.iter().enumerate().any(|(i, t)| {
                        i != abs
                            && !t.done
                            && task_parent(&self.tasks, i) == parent_before
                            && recurrence_identity(&t.raw) == identity
                    });
                    if already_live {
                        return None;
                    }
                    let mut parsed = todo::parse_line(&next_raw).ok()?;
                    parsed.depth = depth_before;
                    let next = subtree_end(&self.tasks, abs);
                    self.tasks.insert(next, parsed);
                    Some(next)
                });
                let mut touched = vec![abs];
                touched.extend(spawned);
                if let Err(e) = self.persist_mutation(previous_tasks, &touched) {
                    return CompleteOutcome::Error(e);
                }
                match (was_done, spawned) {
                    (true, _) => CompleteOutcome::Uncompleted { abs },
                    (false, Some(next)) => CompleteOutcome::CompletedSpawned { abs, next },
                    (false, None) => CompleteOutcome::Completed { abs },
                }
            }
            Err(e) => {
                self.tasks = previous_tasks;
                CompleteOutcome::Error(StoreError::Parse(e))
            }
        }
    }

    pub fn cycle_priority(&mut self, abs: usize) -> PriorityOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return PriorityOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return PriorityOutcome::OutOfRange;
        }
        let previous_tasks = self.tasks.clone();
        match self.tasks[abs].cycle_priority() {
            Ok(priority) => match self.persist_mutation(previous_tasks, &[abs]) {
                Ok(()) => PriorityOutcome::Changed { abs, priority },
                Err(e) => PriorityOutcome::Error(e),
            },
            Err(e) => {
                self.tasks = previous_tasks;
                PriorityOutcome::Error(StoreError::Parse(e))
            }
        }
    }

    /// Set or clear a task's priority outright (CLI `pri` / `depri`).
    pub fn set_priority_at(&mut self, abs: usize, priority: Option<char>) -> PriorityOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return PriorityOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return PriorityOutcome::OutOfRange;
        }
        let previous_tasks = self.tasks.clone();
        match self.tasks[abs].set_priority(priority) {
            Ok(()) => match self.persist_mutation(previous_tasks, &[abs]) {
                Ok(()) => PriorityOutcome::Changed { abs, priority },
                Err(e) => PriorityOutcome::Error(e),
            },
            Err(e) => {
                self.tasks = previous_tasks;
                PriorityOutcome::Error(StoreError::Parse(e))
            }
        }
    }

    pub fn delete(&mut self, abs: usize) -> DeleteOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return DeleteOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return DeleteOutcome::OutOfRange;
        }
        let parent_depth = self.tasks[abs].depth;
        let previous_tasks = self.tasks.clone();
        self.tasks.remove(abs);
        // Removing a parent keeps its work visible: direct children take the
        // parent's place and every deeper descendant rises by one level.
        let mut cursor = abs;
        while let Some(task) = self.tasks.get_mut(cursor) {
            if task.depth <= parent_depth {
                break;
            }
            task.depth -= 1;
            cursor += 1;
        }
        let touched = (abs..cursor).collect::<Vec<_>>();
        match self.persist_mutation(previous_tasks, &touched) {
            Ok(()) => DeleteOutcome::Deleted { abs },
            Err(e) => DeleteOutcome::Error(e),
        }
    }

    /// Add a task from free text, running the full natural-language pipeline
    /// (`inbox::canonicalize_line`). Used by the CLI `add` command.
    pub fn add_line(&mut self, text: &str) -> AddOutcome {
        self.add_with(text, true)
    }

    /// Add a task from text that is already canonical todo.txt (no NL pass,
    /// just creation-date prefix + validation). Used by the TUI add-prompt's
    /// save path, where the draft was already rewritten to canonical form.
    pub fn add_finalized(&mut self, text: &str) -> AddOutcome {
        self.add_with(text, false)
    }

    /// Add a child directly after the parent's complete descendant block.
    /// This makes repeated child capture feel append-only within the local
    /// tree, regardless of the current display sort.
    pub fn add_finalized_subtask(&mut self, parent_abs: usize, text: &str) -> AddOutcome {
        self.add_subtask_with(parent_abs, text, false)
    }

    /// Natural-language counterpart used by the web/API capture path.
    pub fn add_subtask(&mut self, parent_abs: usize, text: &str) -> AddOutcome {
        self.add_subtask_with(parent_abs, text, true)
    }

    fn add_subtask_with(
        &mut self,
        parent_abs: usize,
        text: &str,
        natural_language: bool,
    ) -> AddOutcome {
        let text = text.trim();
        if text.is_empty() {
            return AddOutcome::Empty;
        }
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return AddOutcome::Aborted(other),
        }
        let Some(parent) = self.tasks.get(parent_abs) else {
            return AddOutcome::Error(StoreError::Parse(todo::ParseError::Empty));
        };
        let child_depth = parent.depth + 1;
        let inherited_contexts = parent.contexts.clone();
        let insert_at = subtree_end(&self.tasks, parent_abs);
        let parsed = if natural_language {
            match chrono::NaiveDate::parse_from_str(&self.today, "%Y-%m-%d") {
                Ok(today) => crate::inbox::canonicalize_line(text, today),
                Err(_) => crate::inbox::finalize_line(text, &self.today),
            }
        } else {
            crate::inbox::finalize_line(text, &self.today)
        };
        match parsed {
            Ok(mut task) => {
                // Parse first so prose such as "context Tanishq" becomes an
                // explicit child context and therefore suppresses inheritance.
                if task.contexts.is_empty() && !inherited_contexts.is_empty() {
                    let suffix = inherited_contexts
                        .iter()
                        .map(|context| format!("@{context}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let inherited_raw = format!("{} {suffix}", task.raw.trim_end());
                    task = match todo::parse_line(&inherited_raw) {
                        Ok(task) => task,
                        Err(error) => return AddOutcome::Error(StoreError::Parse(error)),
                    };
                }
                task.depth = child_depth;
                let previous_tasks = self.tasks.clone();
                self.tasks.insert(insert_at, task);
                match self.persist_mutation(previous_tasks, &[insert_at]) {
                    Ok(()) => AddOutcome::Added { abs: insert_at },
                    Err(error) => AddOutcome::Error(error),
                }
            }
            Err(error) => AddOutcome::Error(StoreError::Parse(error)),
        }
    }

    fn add_with(&mut self, text: &str, natural_language: bool) -> AddOutcome {
        let text = text.trim();
        if text.is_empty() {
            return AddOutcome::Empty;
        }
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return AddOutcome::Aborted(other),
        }
        let parsed = if natural_language {
            match chrono::NaiveDate::parse_from_str(&self.today, "%Y-%m-%d") {
                Ok(d) => crate::inbox::canonicalize_line(text, d),
                // Defensive fallback (only a test sets a bad today): skip NL.
                Err(_) => crate::inbox::finalize_line(text, &self.today),
            }
        } else {
            crate::inbox::finalize_line(text, &self.today)
        };
        match parsed {
            Ok(task) => {
                let previous_tasks = self.tasks.clone();
                self.tasks.push(task);
                let abs = self.tasks.len() - 1;
                match self.persist_mutation(previous_tasks, &[abs]) {
                    Ok(()) => AddOutcome::Added { abs },
                    Err(e) => AddOutcome::Error(e),
                }
            }
            Err(e) => AddOutcome::Error(StoreError::Parse(e)),
        }
    }

    /// Replace an entire task line (CLI `replace`, TUI edit save).
    pub fn edit_line(&mut self, abs: usize, text: &str) -> EditOutcome {
        let text = text.trim();
        if text.is_empty() {
            return EditOutcome::Empty;
        }
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return EditOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return EditOutcome::OutOfRange;
        }
        self.rewrite_raw(abs, text)
    }

    /// Save text from the TUI's direct editor. The popup intentionally omits
    /// durable creation/modification bookkeeping, so reconstruct the creation
    /// prefix before going through the ordinary date-aware rewrite path.
    pub fn edit_from_editor(&mut self, abs: usize, text: &str) -> EditOutcome {
        let notes = self
            .tasks
            .get(abs)
            .and_then(|task| task.notes.clone())
            .unwrap_or_default();
        self.edit_from_editor_with_notes(abs, text, &notes)
    }

    /// Save both fields from the TUI's Edit Task pop-up in one mutation.
    pub fn edit_from_editor_with_notes(
        &mut self,
        abs: usize,
        text: &str,
        notes: &str,
    ) -> EditOutcome {
        let text = text.trim();
        if text.is_empty() {
            return EditOutcome::Empty;
        }
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return EditOutcome::Aborted(other),
        }
        let Some(task) = self.tasks.get(abs) else {
            return EditOutcome::OutOfRange;
        };
        let restored = match task.restore_editor_raw(text) {
            Ok(restored) => restored,
            Err(error) => return EditOutcome::Error(StoreError::Parse(error)),
        };
        let mut restored = match todo::parse_line(&restored) {
            Ok(task) => task,
            Err(error) => return EditOutcome::Error(StoreError::Parse(error)),
        };
        if let Err(error) = restored.set_notes(notes) {
            return EditOutcome::Error(StoreError::Parse(error));
        }
        self.rewrite_raw(abs, &restored.raw)
    }

    /// Browser edits receive task text with internal notes hidden. Preserve
    /// the existing notes when replacing that visible text.
    pub fn edit_preserving_notes(&mut self, abs: usize, text: &str) -> EditOutcome {
        let text = text.trim();
        if text.is_empty() {
            return EditOutcome::Empty;
        }
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return EditOutcome::Aborted(other),
        }
        let Some(existing) = self.tasks.get(abs) else {
            return EditOutcome::OutOfRange;
        };
        let mut replacement = match todo::parse_line(text) {
            Ok(task) => task,
            Err(error) => return EditOutcome::Error(StoreError::Parse(error)),
        };
        if let Some(notes) = existing.notes.as_deref()
            && let Err(error) = replacement.set_notes(notes)
        {
            return EditOutcome::Error(StoreError::Parse(error));
        }
        self.rewrite_raw(abs, &replacement.raw)
    }

    /// Append text to the end of a task line (CLI `append`).
    pub fn append_at(&mut self, abs: usize, text: &str) -> EditOutcome {
        let text = text.trim();
        if text.is_empty() {
            return EditOutcome::Empty;
        }
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return EditOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return EditOutcome::OutOfRange;
        }
        let new_raw = format!("{} {}", self.tasks[abs].raw.trim_end(), text);
        self.rewrite_raw(abs, &new_raw)
    }

    /// Prepend text to the start of a task's body — after any leading
    /// priority/dates so the line stays well-formed (CLI `prepend`).
    pub fn prepend_at(&mut self, abs: usize, text: &str) -> EditOutcome {
        let text = text.trim();
        if text.is_empty() {
            return EditOutcome::Empty;
        }
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return EditOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return EditOutcome::OutOfRange;
        }
        let raw = &self.tasks[abs].raw;
        let body = todo::body_after_priority(raw);
        let prefix = &raw[..raw.len() - body.len()];
        let new_raw = if body.is_empty() {
            format!("{prefix}{text}")
        } else {
            format!("{prefix}{text} {body}")
        };
        self.rewrite_raw(abs, &new_raw)
    }

    /// Remove a single whitespace-delimited term from a task line (CLI
    /// `del N TERM`). Returns `TermNotFound` when the term isn't present.
    pub fn remove_term_at(&mut self, abs: usize, term: &str) -> EditOutcome {
        let term = term.trim();
        if term.is_empty() {
            return EditOutcome::Empty;
        }
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return EditOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return EditOutcome::OutOfRange;
        }
        let raw = &self.tasks[abs].raw;
        if !raw.split_whitespace().any(|t| t == term) {
            return EditOutcome::TermNotFound;
        }
        let new_raw = raw
            .split_whitespace()
            .filter(|t| *t != term)
            .collect::<Vec<_>>()
            .join(" ");
        self.rewrite_raw(abs, &new_raw)
    }

    /// Parse `new_raw`, snapshot for undo, replace the task at `abs`, persist.
    /// Caller is responsible for reconcile + bounds checks.
    fn rewrite_raw(&mut self, abs: usize, new_raw: &str) -> EditOutcome {
        match todo::parse_line(new_raw) {
            Ok(mut task) => {
                task.depth = self.tasks[abs].depth;
                let previous_tasks = self.tasks.clone();
                self.tasks[abs] = task;
                match self.persist_mutation(previous_tasks, &[abs]) {
                    Ok(()) => EditOutcome::Saved { abs },
                    Err(e) => EditOutcome::Error(e),
                }
            }
            Err(e) => EditOutcome::Error(StoreError::Parse(e)),
        }
    }

    /// Make the selected task a child of its previous sibling. The entire
    /// subtree moves as one unit so descendants never become detached.
    pub fn indent_subtree(&mut self, abs: usize) -> HierarchyOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return HierarchyOutcome::Aborted(other),
        }
        let Some(task) = self.tasks.get(abs) else {
            return HierarchyOutcome::OutOfRange;
        };
        let depth = task.depth;
        let mut previous_sibling = None;
        for idx in (0..abs).rev() {
            match self.tasks[idx].depth.cmp(&depth) {
                std::cmp::Ordering::Equal => {
                    previous_sibling = Some(idx);
                    break;
                }
                std::cmp::Ordering::Less => break,
                std::cmp::Ordering::Greater => {}
            }
        }
        let Some(parent_abs) = previous_sibling else {
            return HierarchyOutcome::Unchanged;
        };
        self.indent_subtree_under_reconciled(abs, parent_abs)
    }

    /// Indent under an explicitly chosen sibling while retaining the classic
    /// one-level constraint used by CLI and browser indent operations.
    pub fn indent_subtree_under(&mut self, abs: usize, parent_abs: usize) -> HierarchyOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return HierarchyOutcome::Aborted(other),
        }
        self.indent_subtree_under_reconciled(abs, parent_abs)
    }

    /// Move a task and its complete subtree beneath an explicitly selected
    /// parent, regardless of where either task currently lives in the tree.
    /// The moved root becomes a direct child and every descendant keeps its
    /// depth relative to that root.
    pub fn move_subtree_under(&mut self, abs: usize, parent_abs: usize) -> HierarchyOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return HierarchyOutcome::Aborted(other),
        }
        let (Some(task), Some(parent)) = (self.tasks.get(abs), self.tasks.get(parent_abs)) else {
            return HierarchyOutcome::OutOfRange;
        };
        let old_depth = task.depth;
        let new_depth = parent.depth.saturating_add(1);
        let end = subtree_end(&self.tasks, abs);
        if parent_abs == abs
            || (abs..end).contains(&parent_abs)
            || task_parent(&self.tasks, abs) == Some(parent_abs)
        {
            return HierarchyOutcome::Unchanged;
        }

        let parent_end = subtree_end(&self.tasks, parent_abs);
        let block_len = end - abs;
        let previous_tasks = self.tasks.clone();
        let mut block: Vec<todo::Task> = self.tasks.drain(abs..end).collect();
        if new_depth >= old_depth {
            let increase = new_depth - old_depth;
            for task in &mut block {
                task.depth = task.depth.saturating_add(increase);
            }
        } else {
            let decrease = old_depth - new_depth;
            for task in &mut block {
                task.depth = task.depth.saturating_sub(decrease);
            }
        }
        let insert_at = if parent_end > abs {
            parent_end - block_len
        } else {
            parent_end
        };
        self.tasks.splice(insert_at..insert_at, block);
        let touched = (insert_at..insert_at + block_len).collect::<Vec<_>>();
        match self.persist_mutation(previous_tasks, &touched) {
            Ok(()) => HierarchyOutcome::Changed {
                abs: insert_at,
                depth: new_depth,
            },
            Err(error) => HierarchyOutcome::Error(error),
        }
    }

    fn indent_subtree_under_reconciled(
        &mut self,
        abs: usize,
        parent_abs: usize,
    ) -> HierarchyOutcome {
        let (Some(task), Some(parent)) = (self.tasks.get(abs), self.tasks.get(parent_abs)) else {
            return HierarchyOutcome::OutOfRange;
        };
        let depth = task.depth;
        if parent.depth != depth
            || parent_abs == abs
            || task_parent(&self.tasks, abs) != task_parent(&self.tasks, parent_abs)
        {
            return HierarchyOutcome::Unchanged;
        }
        let end = subtree_end(&self.tasks, abs);
        if (abs..end).contains(&parent_abs) {
            return HierarchyOutcome::Unchanged;
        }
        let parent_end = subtree_end(&self.tasks, parent_abs);
        let block_len = end - abs;
        let previous_tasks = self.tasks.clone();
        let mut block: Vec<todo::Task> = self.tasks.drain(abs..end).collect();
        for task in &mut block {
            task.depth += 1;
        }
        let insert_at = if parent_end > abs {
            parent_end - block_len
        } else {
            parent_end
        };
        self.tasks.splice(insert_at..insert_at, block);
        let moved_abs = insert_at;
        let touched = (insert_at..insert_at + block_len).collect::<Vec<_>>();
        match self.persist_mutation(previous_tasks, &touched) {
            Ok(()) => HierarchyOutcome::Changed {
                abs: moved_abs,
                depth: depth + 1,
            },
            Err(error) => HierarchyOutcome::Error(error),
        }
    }

    /// Promote the selected task and its complete subtree by one level.
    pub fn outdent_subtree(&mut self, abs: usize) -> HierarchyOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return HierarchyOutcome::Aborted(other),
        }
        let Some(task) = self.tasks.get(abs) else {
            return HierarchyOutcome::OutOfRange;
        };
        if task.depth == 0 {
            return HierarchyOutcome::Unchanged;
        }
        let depth = task.depth;
        let end = subtree_end(&self.tasks, abs);
        let parent_abs = (0..abs)
            .rev()
            .find(|&idx| self.tasks[idx].depth + 1 == depth);
        let parent_end = parent_abs.map(|idx| subtree_end(&self.tasks, idx));
        let block_len = end - abs;
        let previous_tasks = self.tasks.clone();
        let mut block: Vec<todo::Task> = self.tasks.drain(abs..end).collect();
        for task in &mut block {
            task.depth -= 1;
        }
        // Put the promoted block after everything that remains under its
        // former parent. This prevents following siblings from accidentally
        // becoming children of the newly outdented task.
        let insert_at = parent_end
            .map(|parent_end| parent_end - block_len)
            .unwrap_or(abs.min(self.tasks.len()));
        self.tasks.splice(insert_at..insert_at, block);
        let touched = (insert_at..insert_at + block_len).collect::<Vec<_>>();
        match self.persist_mutation(previous_tasks, &touched) {
            Ok(()) => HierarchyOutcome::Changed {
                abs: insert_at,
                depth: depth - 1,
            },
            Err(error) => HierarchyOutcome::Error(error),
        }
    }

    pub fn toggle_context(&mut self, abs: usize, name: &str) -> TagOutcome {
        let name = name.trim();
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return TagOutcome::Aborted(other),
        }
        if abs >= self.tasks.len() {
            return TagOutcome::OutOfRange;
        }
        let has = self.tasks[abs].contexts.iter().any(|c| c == name);
        let mut task = self.tasks[abs].clone();
        let result = if has {
            task.remove_context(name).map(|_| ())
        } else {
            task.add_context(name).map(|_| ())
        };
        match result {
            Ok(()) => {
                let previous_tasks = self.tasks.clone();
                self.tasks[abs] = task;
                if let Err(e) = self.persist_mutation(previous_tasks, &[abs]) {
                    return TagOutcome::Error(e);
                }
                if has {
                    TagOutcome::Removed {
                        abs,
                        name: name.to_string(),
                    }
                } else {
                    TagOutcome::Added {
                        abs,
                        name: name.to_string(),
                    }
                }
            }
            Err(TagError::Invalid) => TagOutcome::InvalidName,
            Err(TagError::Parse(e)) => TagOutcome::Error(StoreError::Parse(e)),
        }
    }

    /// Bulk-complete the given task indices, spawning recurring successors.
    /// Indices that are out of range or already done are skipped.
    pub fn complete_many(&mut self, indices: &[usize]) -> BulkCompleteOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return BulkCompleteOutcome::Aborted(other),
        }
        let to_complete: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| i < self.tasks.len() && !self.tasks[i].done)
            .collect();
        if to_complete.is_empty() {
            return BulkCompleteOutcome::NothingToComplete;
        }
        let previous_tasks = self.tasks.clone();
        let modified_date = self.today.clone();
        // Pass 1: complete in place, collecting spawn lines by original index.
        let mut spawns: Vec<(usize, usize, Option<usize>, todo::Task)> = Vec::new();
        for abs in to_complete.iter().copied() {
            let t = &self.tasks[abs];
            let raw = t.raw.clone();
            let due = t.due.clone();
            let depth = t.depth;
            let parent = task_parent(&self.tasks, abs);
            let rec_spec = t.rec.as_deref().and_then(recurrence::parse_rec_spec);
            let created = t.created_date.clone().unwrap_or_else(|| self.today.clone());
            let body = todo::body_after_priority(&raw).to_string();
            let new_raw = format!("x {} {} {}", self.today, created, body);
            if let Ok(mut parsed) = todo::parse_line(&new_raw) {
                parsed.depth = depth;
                if let Err(error) = parsed.set_modified_date(&modified_date) {
                    self.tasks = previous_tasks;
                    return BulkCompleteOutcome::Error(StoreError::Parse(error));
                }
                self.tasks[abs] = parsed;
            }
            if let Some(spec) = rec_spec
                && let Some(next_raw) =
                    build_next_instance(&raw, due.as_deref(), &spec, &self.today)
                && let Ok(mut next) = todo::parse_line(&next_raw)
            {
                next.depth = depth;
                if let Err(error) = next.set_modified_date(&modified_date) {
                    self.tasks = previous_tasks;
                    return BulkCompleteOutcome::Error(StoreError::Parse(error));
                }
                let identity = recurrence_identity(&next.raw);
                let already_live = self.tasks.iter().enumerate().any(|(index, task)| {
                    index != abs
                        && !task.done
                        && task_parent(&self.tasks, index) == parent
                        && recurrence_identity(&task.raw) == identity
                });
                let already_planned = spawns.iter().any(|(_, _, planned_parent, planned)| {
                    *planned_parent == parent && recurrence_identity(&planned.raw) == identity
                });
                if !already_live && !already_planned {
                    spawns.push((subtree_end(&self.tasks, abs), depth, parent, next));
                }
            }
        }
        // Pass 2: insert at subtree ends from right to left. A recurring parent
        // and its last recurring descendant share an insertion point; process
        // shallower sources first so the later descendant insertion lands
        // before the parent's successor and remains in its original branch.
        // This also makes bulk completion independent of HashSet iteration.
        spawns.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
        let spawned = spawns.len();
        for (insert_at, _, _, parsed) in spawns {
            self.tasks.insert(insert_at, parsed);
        }
        let completed = to_complete.len();
        match self.persist_mutation(previous_tasks, &[]) {
            Ok(()) => BulkCompleteOutcome::Done { completed, spawned },
            Err(e) => BulkCompleteOutcome::Error(e),
        }
    }

    /// Bulk-delete the given task indices.
    pub fn delete_many(&mut self, indices: &[usize]) -> BulkDeleteOutcome {
        match self.reconcile() {
            Reconcile::Unchanged => {}
            other => return BulkDeleteOutcome::Aborted(other),
        }
        let selected: std::collections::HashSet<usize> = indices
            .iter()
            .copied()
            .filter(|&i| i < self.tasks.len())
            .collect();
        if selected.is_empty() {
            return BulkDeleteOutcome::Nothing;
        }
        let previous_tasks = self.tasks.clone();
        let modified_date = self.today.clone();
        let deleted = selected.len();
        let mut ancestors: Vec<(usize, bool)> = Vec::new();
        let mut kept = Vec::with_capacity(self.tasks.len() - deleted);
        let mut stamp_error = None;
        for (index, task) in self.tasks.iter().enumerate() {
            while ancestors
                .last()
                .is_some_and(|(depth, _)| *depth >= task.depth)
            {
                ancestors.pop();
            }
            let promoted_by = ancestors
                .iter()
                .filter(|(_, ancestor_selected)| *ancestor_selected)
                .count();
            let is_selected = selected.contains(&index);
            if !is_selected {
                let mut task = task.clone();
                task.depth = task.depth.saturating_sub(promoted_by);
                if promoted_by > 0
                    && let Err(error) = task.set_modified_date(&modified_date)
                {
                    stamp_error = Some(error);
                    break;
                }
                kept.push(task);
            }
            ancestors.push((task.depth, is_selected));
        }
        if let Some(error) = stamp_error {
            self.tasks = previous_tasks;
            return BulkDeleteOutcome::Error(StoreError::Parse(error));
        }
        self.tasks = kept;
        match self.persist_mutation(previous_tasks, &[]) {
            Ok(()) => BulkDeleteOutcome::Done { deleted },
            Err(e) => BulkDeleteOutcome::Error(e),
        }
    }
}

/// Exclusive end index of the subtree rooted at `abs`.
fn subtree_end(tasks: &[todo::Task], abs: usize) -> usize {
    let Some(root) = tasks.get(abs) else {
        return abs;
    };
    let mut end = abs + 1;
    while end < tasks.len() && tasks[end].depth > root.depth {
        end += 1;
    }
    end
}

fn task_parent(tasks: &[todo::Task], abs: usize) -> Option<usize> {
    let depth = tasks.get(abs)?.depth;
    if depth == 0 {
        return None;
    }
    (0..abs)
        .rev()
        .find(|&index| tasks[index].depth + 1 == depth)
}

/// Identity of a recurring task for duplicate-spawn detection: the body with
/// per-occurrence `due:`, `uid:`, and internal `modified:` tokens removed and
/// whitespace normalized.
fn recurrence_identity(raw: &str) -> String {
    todo::body_after_priority(raw)
        .split_whitespace()
        .filter(|token| {
            !token.split_once(':').is_some_and(|(key, value)| {
                matches!(key, "due" | "uid" | "modified") && !value.is_empty()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Build the raw line for the next occurrence of a recurring task.
///
/// Inputs are the pre-completion `raw`, the pre-completion `due:` value
/// (strict-mode anchor), the parsed `RecSpec`, and `today`. Strict mode anchors
/// on the previous due date when present and parseable, else today + interval.
/// Date overflow returns `None` so the caller skips spawning.
fn build_next_instance(
    raw: &str,
    due: Option<&str>,
    spec: &RecSpec,
    today: &str,
) -> Option<String> {
    use chrono::NaiveDate;
    let today_date = NaiveDate::parse_from_str(today, "%Y-%m-%d").ok()?;
    let anchor = if spec.strict {
        due.and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
            .unwrap_or(today_date)
    } else {
        today_date
    };
    let next_due = recurrence::advance(anchor, spec)?;
    let next_due_str = next_due.format("%Y-%m-%d").to_string();

    let parsed = todo::parse_line(raw).ok()?;
    let parent_had_uid = parsed.uid.is_some();
    let body = todo::body_after_priority(raw);

    // Substitute the first `due:` with the new value, drop later `due:` dups.
    let mut out_tokens: Vec<String> = Vec::new();
    let mut due_seen = false;
    for tok in body.split_whitespace() {
        // A recurrence is a distinct task. Never let the child inherit the
        // parent's stable identity; append a freshly generated UID below.
        if tok
            .split_once(':')
            .is_some_and(|(key, value)| matches!(key, "uid" | "modified") && !value.is_empty())
        {
            continue;
        }
        if let Some(rest) = tok.strip_prefix("due:")
            && !rest.is_empty()
        {
            if !due_seen {
                out_tokens.push(format!("due:{next_due_str}"));
                due_seen = true;
            }
            continue;
        }
        out_tokens.push(tok.to_string());
    }
    if !due_seen {
        out_tokens.push(format!("due:{next_due_str}"));
    }
    if parent_had_uid {
        // Entropy failure must not suppress the recurring occurrence; an
        // identity-less child is safer than reusing the parent's identity.
        if let Ok(uid) = todo::generate_uid() {
            out_tokens.push(format!("uid:{uid}"));
        }
    }

    let prefix = match parsed.priority {
        Some(p) => format!("({p}) {today} "),
        None => format!("{today} "),
    };
    Some(format!("{prefix}{}", out_tokens.join(" ")))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::core::outcome::CompleteOutcome;
    use crate::core::test_support::build_store;

    fn editable_tree(tasks: &[todo::Task]) -> String {
        tasks
            .iter()
            .map(|task| format!("{}{}\n", "\t".repeat(task.depth), task.editable_raw()))
            .collect()
    }

    #[test]
    fn toggle_complete_marks_pending_task_done() {
        let mut store = build_store("a\n");
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::Completed { .. }
        ));
        assert!(store.tasks()[0].done);
    }

    #[test]
    fn toggle_complete_undoes_done_task() {
        let mut store = build_store("x 2026-05-05 2026-05-01 finish report\n");
        assert!(store.tasks()[0].done);
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::Uncompleted { .. }
        ));
        assert!(!store.tasks()[0].done);
        assert_eq!(store.tasks()[0].editable_raw(), "2026-05-01 finish report");
    }

    #[test]
    fn toggle_complete_spawns_next_for_strict_monthly() {
        let mut store = build_store("(A) 2026-04-15 Pay rent due:2026-04-15 rec:+1m\n");
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::CompletedSpawned { .. }
        ));
        assert_eq!(store.tasks().len(), 2);
        assert!(store.tasks()[0].done);
        assert!(!store.tasks()[1].done);
        assert_eq!(store.tasks()[1].due.as_deref(), Some("2026-05-15"));
        assert_eq!(store.tasks()[1].rec.as_deref(), Some("+1m"));
        assert_eq!(store.tasks()[1].priority, Some('A'));
    }

    #[test]
    fn toggle_complete_spawns_next_for_normal_weekly_no_due() {
        let mut store = build_store("Water plants rec:1w\n");
        store.set_today("2026-05-09".to_string());
        store.toggle_complete(0);
        assert_eq!(store.tasks().len(), 2);
        assert_eq!(store.tasks()[1].due.as_deref(), Some("2026-05-16"));
        assert_eq!(store.tasks()[1].rec.as_deref(), Some("1w"));
    }

    #[test]
    fn recurring_successor_gets_a_distinct_uid() {
        let mut store = build_store("Water plants uid:parent123 rec:1w\n");
        store.set_today("2026-05-09".to_string());
        store.toggle_complete(0);
        assert_eq!(store.tasks()[0].uid.as_deref(), Some("parent123"));
        let child_uid = store.tasks()[1]
            .uid
            .as_deref()
            .expect("recurring successor should have a uid");
        assert_ne!(child_uid, "parent123");
        assert!(todo::is_valid_uid(child_uid));
    }

    #[test]
    fn toggle_complete_clamps_month_end() {
        let mut store = build_store("Pay bill due:2026-01-31 rec:+1m\n");
        store.set_today("2026-01-31".to_string());
        store.toggle_complete(0);
        assert_eq!(store.tasks()[1].due.as_deref(), Some("2026-02-28"));
    }

    #[test]
    fn toggle_complete_no_rec_does_not_spawn() {
        let mut store = build_store("a\n");
        store.toggle_complete(0);
        assert_eq!(store.tasks().len(), 1);
    }

    #[test]
    fn toggle_complete_invalid_rec_completes_without_spawn() {
        let mut store = build_store("a rec:bogus\n");
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::Completed { .. }
        ));
        assert_eq!(store.tasks().len(), 1);
        assert!(store.tasks()[0].done);
    }

    #[test]
    fn toggle_complete_strict_with_bad_due_falls_back_to_today() {
        let mut store = build_store("Stretch due:tomorrow rec:+2d\n");
        store.set_today("2026-05-09".to_string());
        store.toggle_complete(0);
        assert_eq!(store.tasks().len(), 2);
        assert_eq!(store.tasks()[1].due.as_deref(), Some("2026-05-11"));
    }

    #[test]
    fn toggle_complete_undo_rolls_back_completion_and_spawn() {
        let mut store = build_store("Do thing due:2026-05-15 rec:+1w\n");
        store.toggle_complete(0);
        assert_eq!(store.tasks().len(), 2);
        store.undo();
        assert_eq!(store.tasks().len(), 1);
        assert!(!store.tasks()[0].done);
    }

    #[test]
    fn toggle_complete_does_not_respawn_when_live_successor_exists() {
        let mut store = build_store("Water plants due:2026-05-15 rec:1d\n");
        store.set_today("2026-05-15".to_string());
        store.toggle_complete(0);
        assert_eq!(store.tasks().len(), 2);
        store.toggle_complete(0);
        assert_eq!(store.tasks().len(), 2);
        assert!(!store.tasks()[0].done);
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::Completed { .. }
        ));
        assert_eq!(store.tasks().len(), 2);
    }

    #[test]
    fn toggle_complete_drops_duplicate_due_tokens_in_spawn() {
        let mut store = build_store("Bug due:2026-05-15 due:2026-09-09 rec:+1d\n");
        store.toggle_complete(0);
        let next_raw = &store.tasks()[1].raw;
        assert_eq!(next_raw.matches("due:").count(), 1);
        assert!(next_raw.contains("due:2026-05-16"));
    }

    #[test]
    fn add_line_runs_natural_language() {
        let mut store = build_store("");
        assert!(matches!(
            store.add_line("Buy milk tomorrow"),
            AddOutcome::Added { .. }
        ));
        assert_eq!(store.tasks().len(), 1);
        assert!(store.tasks()[0].raw.contains("Buy milk"));
        // build_store today = 2026-05-06.
        assert_eq!(store.tasks()[0].due.as_deref(), Some("2026-05-07"));
    }

    #[test]
    fn add_finalized_does_not_reinterpret_prose() {
        let mut store = build_store("");
        store.add_finalized("Buy milk tomorrow");
        assert_eq!(store.tasks().len(), 1);
        // No NL pass: "tomorrow" stays literal, no due assigned.
        assert!(store.tasks()[0].due.is_none());
    }

    #[test]
    fn newly_created_tasks_infer_modified_without_redundant_token() {
        let mut store = build_store("");
        assert!(matches!(
            store.add_finalized("Draft report"),
            AddOutcome::Added { .. }
        ));
        let task = &store.tasks()[0];
        assert_eq!(task.created_date.as_deref(), Some("2026-05-06"));
        assert!(task.modified_date.is_none());
        assert_eq!(task.inferred_modified_date(), Some("2026-05-06"));
        assert_eq!(task.editable_raw(), "2026-05-06 Draft report");
        assert!(!task.raw.contains("modified:"));
    }

    #[test]
    fn new_and_edited_recurring_tasks_without_due_start_today() {
        let mut store = build_store("");
        assert!(matches!(
            store.add_finalized("Exercise rec:1b"),
            AddOutcome::Added { .. }
        ));
        let created = &store.tasks()[0];
        assert_eq!(created.due.as_deref(), Some("2026-05-06"));
        assert!(created.raw.contains("due:2026-05-06 rec:1b"));

        let mut store = build_store("2026-05-01 Stretch\n");
        assert!(matches!(
            store.edit_line(0, "2026-05-01 Stretch rec:+1b"),
            EditOutcome::Saved { .. }
        ));
        assert_eq!(store.tasks()[0].due.as_deref(), Some("2026-05-06"));
        assert!(store.tasks()[0].raw.contains("due:2026-05-06 rec:+1b"));
    }

    #[test]
    fn same_day_edits_stay_implicit_and_later_day_edits_add_one_compact_date() {
        let mut store = build_store("2026-05-06 Draft report\n");
        assert!(matches!(
            store.set_priority_at(0, Some('A')),
            PriorityOutcome::Changed { .. }
        ));
        assert_eq!(
            store.tasks()[0].inferred_modified_date(),
            Some("2026-05-06")
        );
        assert!(!store.tasks()[0].raw.contains("modified:"));

        store.set_today("2026-05-07".to_string());
        assert!(matches!(
            store.set_priority_at(0, Some('B')),
            PriorityOutcome::Changed { .. }
        ));
        let task = &store.tasks()[0];
        assert_eq!(task.modified_date.as_deref(), Some("2026-05-07"));
        assert_eq!(task.raw.matches("modified:").count(), 1);
        assert!(task.raw.ends_with("modified:2026-05-07"));
    }

    #[test]
    fn first_managed_edit_stamps_a_legacy_task_and_later_mutations_refresh_it() {
        let mut store = build_store("2026-05-01 Draft report\n");
        assert!(store.tasks()[0].modified_date.is_none());
        assert!(matches!(
            store.edit_line(0, "2026-05-01 Revised report"),
            EditOutcome::Saved { .. }
        ));
        assert_eq!(
            store.tasks()[0].modified_date.as_deref(),
            Some("2026-05-06")
        );
        assert!(store.tasks()[0].raw.ends_with("modified:2026-05-06"));

        store.tasks[0].set_modified_date("2000-01-01").unwrap();
        store.persist().unwrap();
        assert!(matches!(
            store.set_priority_at(0, Some('A')),
            PriorityOutcome::Changed { .. }
        ));
        assert_ne!(
            store.tasks()[0].modified_date.as_deref(),
            Some("2000-01-01")
        );
    }

    #[test]
    fn editor_save_preserves_hidden_creation_date_and_refreshes_modified() {
        let mut store = build_store("(A) 2026-05-01 Draft report modified:2000-01-01\n");
        assert_eq!(
            store.task_editor_raw(0).as_deref(),
            Some("(A) Draft report")
        );
        assert!(matches!(
            store.edit_from_editor(0, "(B) Revised report"),
            EditOutcome::Saved { .. }
        ));
        let task = &store.tasks()[0];
        assert_eq!(task.created_date.as_deref(), Some("2026-05-01"));
        assert_eq!(task.priority, Some('B'));
        assert_eq!(task.editor_raw(), "(B) Revised report");
        assert_ne!(task.modified_date.as_deref(), Some("2000-01-01"));
        assert_eq!(task.modified_date.as_deref(), Some("2026-05-06"));
    }

    #[test]
    fn editor_saves_clears_and_browser_preserves_inline_notes() {
        let mut store = build_store("2026-05-01 Draft report @Paul\n");
        assert!(matches!(
            store.edit_from_editor_with_notes(
                0,
                "Revised report @Paul",
                "Confirm owner before Friday"
            ),
            EditOutcome::Saved { .. }
        ));
        assert_eq!(
            store.tasks()[0].notes.as_deref(),
            Some("Confirm owner before Friday")
        );
        assert!(
            store.tasks()[0]
                .raw
                .contains(r#"notes:"Confirm owner before Friday""#)
        );

        let browser_text = store.tasks()[0].editable_raw();
        assert!(matches!(
            store.edit_preserving_notes(0, &browser_text.replace("Revised", "Final")),
            EditOutcome::Saved { .. }
        ));
        assert_eq!(
            store.tasks()[0].notes.as_deref(),
            Some("Confirm owner before Friday")
        );

        assert!(matches!(
            store.edit_from_editor_with_notes(0, "Final report @Paul", ""),
            EditOutcome::Saved { .. }
        ));
        assert!(store.tasks()[0].notes.is_none());
        assert!(!store.tasks()[0].raw.contains("notes:"));
    }

    #[test]
    fn completion_and_recurring_successor_infer_same_day_modification() {
        let mut store =
            build_store("2026-05-01 Water plants due:2026-05-15 rec:1d modified:2000-01-01\n");
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::CompletedSpawned { .. }
        ));
        for task in store.tasks() {
            assert!(task.modified_date.is_none());
            assert_eq!(task.inferred_modified_date(), Some("2026-05-06"));
            assert!(!task.raw.contains("modified:"));
        }
    }

    #[test]
    fn set_priority_and_depri() {
        let mut store = build_store("buy milk\n");
        assert!(matches!(
            store.set_priority_at(0, Some('A')),
            PriorityOutcome::Changed {
                priority: Some('A'),
                ..
            }
        ));
        assert_eq!(store.tasks()[0].priority, Some('A'));
        store.set_priority_at(0, None);
        assert_eq!(store.tasks()[0].priority, None);
    }

    #[test]
    fn append_and_prepend_and_replace() {
        let mut store = build_store("(A) 2026-05-01 do thing\n");
        store.append_at(0, "+work");
        assert!(store.tasks()[0].editable_raw().ends_with("+work"));
        store.prepend_at(0, "URGENT");
        // Prepend lands after the priority + creation date.
        assert!(store.tasks()[0].raw.starts_with("(A) 2026-05-01 URGENT"));
        store.edit_line(0, "completely new");
        assert_eq!(store.tasks()[0].editable_raw(), "completely new");
    }

    #[test]
    fn remove_term_removes_token_or_reports_missing() {
        let mut store = build_store("call mom +family @phone\n");
        assert!(matches!(
            store.remove_term_at(0, "+family"),
            EditOutcome::Saved { .. }
        ));
        assert!(!store.tasks()[0].raw.contains("+family"));
        assert!(matches!(
            store.remove_term_at(0, "+nope"),
            EditOutcome::TermNotFound
        ));
    }

    #[test]
    fn complete_many_marks_and_spawns() {
        let mut store = build_store("a\nPay rent due:2026-04-15 rec:+1m\nb\nWater plants rec:1w\n");
        store.set_today("2026-05-09".to_string());
        let out = store.complete_many(&[1, 3]);
        assert!(matches!(
            out,
            BulkCompleteOutcome::Done {
                completed: 2,
                spawned: 2
            }
        ));
        assert_eq!(store.tasks().len(), 6);
        assert!(store.tasks()[1].done);
        assert_eq!(store.tasks()[2].due.as_deref(), Some("2026-05-15"));
        assert_eq!(store.tasks()[3].raw, "b");
        assert!(store.tasks()[4].done);
        assert_eq!(store.tasks()[5].due.as_deref(), Some("2026-05-16"));
    }

    #[test]
    fn complete_many_places_nested_recurring_successors_deterministically() {
        let raw = "Recurring parent rec:1d\n\
                   \tRecurring child rec:1d\n";
        let mut child_first = build_store(raw);
        let mut parent_first = build_store(raw);

        assert!(matches!(
            child_first.complete_many(&[1, 0]),
            BulkCompleteOutcome::Done {
                completed: 2,
                spawned: 2
            }
        ));
        assert!(matches!(
            parent_first.complete_many(&[0, 1]),
            BulkCompleteOutcome::Done {
                completed: 2,
                spawned: 2
            }
        ));

        assert_eq!(
            editable_tree(child_first.tasks()),
            editable_tree(parent_first.tasks())
        );
        let shape = child_first
            .tasks()
            .iter()
            .map(|task| (task.depth, task.done, task.raw.contains("Recurring child")))
            .collect::<Vec<_>>();
        assert_eq!(
            shape,
            vec![
                (0, true, false),
                (1, true, true),
                (1, false, true),
                (0, false, false),
            ]
        );
    }

    #[test]
    fn complete_many_skips_already_done() {
        let mut store = build_store("a\nx 2026-05-05 2026-05-01 b\nc\n");
        store.complete_many(&[0, 1, 2]);
        assert!(store.tasks()[0].done);
        assert_eq!(store.tasks()[1].done_date.as_deref(), Some("2026-05-05"));
        assert!(store.tasks()[2].done);
    }

    #[test]
    fn delete_many_removes_all() {
        let mut store = build_store("a\nb\nc\nd\n");
        assert!(matches!(
            store.delete_many(&[1, 3]),
            BulkDeleteOutcome::Done { deleted: 2 }
        ));
        assert_eq!(store.tasks().len(), 2);
        assert_eq!(store.tasks()[0].raw, "a");
        assert_eq!(store.tasks()[1].raw, "c");
    }

    #[test]
    fn add_subtask_appends_after_descendants_and_inherits_only_contexts() {
        let mut store = build_store(
            "Parent +legacy @Paul @Sophont\n\
             \tExisting child @Other\n\
             Next\n",
        );

        let outcome = store.add_finalized_subtask(0, "New child");
        assert!(matches!(outcome, AddOutcome::Added { abs: 2 }));
        let child = &store.tasks()[2];
        assert_eq!(child.depth, 1);
        assert_eq!(child.contexts, vec!["Paul", "Sophont"]);
        assert!(!child.raw.contains("+legacy"));
        assert_eq!(store.tasks()[3].raw, "Next");
    }

    #[test]
    fn add_subtask_explicit_context_suppresses_inheritance() {
        let mut store = build_store("Parent @Paul @Sophont\n");
        let outcome = store.add_finalized_subtask(0, "Child @Personal");
        assert!(matches!(outcome, AddOutcome::Added { abs: 1 }));
        assert_eq!(store.tasks()[1].contexts, vec!["Personal"]);
    }

    #[test]
    fn natural_language_child_context_is_parsed_before_inheritance() {
        let mut store = build_store("Parent @Paul\n");
        let outcome = store.add_subtask(0, "Buy milk tomorrow in context Tanishq");
        assert!(matches!(outcome, AddOutcome::Added { abs: 1 }));
        assert_eq!(store.tasks()[1].contexts, vec!["Tanishq"]);
        assert!(!store.tasks()[1].raw.contains("@Paul"));
    }

    #[test]
    fn indent_moves_complete_subtree_after_explicit_visible_sibling() {
        let mut store = build_store("Moving\n\tMoving child\nMiddle\nTarget\n\tTarget child\n");
        let outcome = store.indent_subtree_under(0, 3);
        assert!(matches!(
            outcome,
            HierarchyOutcome::Changed { abs: 3, depth: 1 }
        ));
        let shape: Vec<(String, usize)> = store
            .tasks()
            .iter()
            .map(|task| (task.editable_raw(), task.depth))
            .collect();
        assert_eq!(
            shape,
            vec![
                ("Middle".to_string(), 0),
                ("Target".to_string(), 0),
                ("Target child".to_string(), 1),
                ("Moving".to_string(), 1),
                ("Moving child".to_string(), 2),
            ]
        );
    }

    #[test]
    fn indent_rejects_same_depth_task_from_another_parent() {
        let mut store = build_store("First parent\n\tFirst child\nSecond parent\n\tSecond child\n");
        assert!(matches!(
            store.indent_subtree_under(3, 1),
            HierarchyOutcome::Unchanged
        ));
        assert_eq!(store.tasks()[3].depth, 1);
    }

    #[test]
    fn move_subtree_accepts_an_arbitrary_nested_parent_and_keeps_its_children() {
        let mut store = build_store(
            "Moving\n\
             \tMoving child\n\
             Destination\n\
             \tNested target\n\
             Next\n",
        );

        let outcome = store.move_subtree_under(0, 3);

        assert!(matches!(
            outcome,
            HierarchyOutcome::Changed { abs: 2, depth: 2 }
        ));
        let shape = store
            .tasks()
            .iter()
            .map(|task| (task.editable_raw(), task.depth))
            .collect::<Vec<_>>();
        assert_eq!(
            shape,
            vec![
                ("Destination".to_string(), 0),
                ("Nested target".to_string(), 1),
                ("Moving".to_string(), 2),
                ("Moving child".to_string(), 3),
                ("Next".to_string(), 0),
            ]
        );
    }

    #[test]
    fn move_subtree_can_cross_branches_and_reduce_depth() {
        let mut store = build_store(
            "Destination\n\
             Old parent\n\
             \tMiddle\n\
             \t\tMoving\n\
             \t\t\tMoving child\n\
             Next\n",
        );
        let before = todo::serialize(store.tasks());

        let outcome = store.move_subtree_under(3, 0);

        assert!(matches!(
            outcome,
            HierarchyOutcome::Changed { abs: 1, depth: 1 }
        ));
        let shape = store
            .tasks()
            .iter()
            .map(|task| (task.editable_raw(), task.depth))
            .collect::<Vec<_>>();
        assert_eq!(
            shape,
            vec![
                ("Destination".to_string(), 0),
                ("Moving".to_string(), 1),
                ("Moving child".to_string(), 2),
                ("Old parent".to_string(), 0),
                ("Middle".to_string(), 1),
                ("Next".to_string(), 0),
            ]
        );
        assert!(matches!(store.undo(), crate::core::UndoOutcome::Undone));
        assert_eq!(todo::serialize(store.tasks()), before);
    }

    #[test]
    fn move_subtree_rejects_its_own_descendant_without_writing() {
        let mut store = build_store("Moving\n\tChild\nOther\n");
        let before = todo::serialize(store.tasks());

        assert!(matches!(
            store.move_subtree_under(0, 1),
            HierarchyOutcome::Unchanged
        ));
        assert_eq!(todo::serialize(store.tasks()), before);
    }

    #[test]
    fn outdent_places_promoted_subtree_after_former_siblings() {
        let mut store = build_store(
            "Parent\n\
             \tFirst\n\
             \t\tGrandchild\n\
             \tSecond\n\
             Next\n",
        );
        let outcome = store.outdent_subtree(1);
        assert!(matches!(
            outcome,
            HierarchyOutcome::Changed { abs: 2, depth: 0 }
        ));
        let shape: Vec<(String, usize)> = store
            .tasks()
            .iter()
            .map(|task| (task.editable_raw(), task.depth))
            .collect();
        assert_eq!(
            shape,
            vec![
                ("Parent".to_string(), 0),
                ("Second".to_string(), 1),
                ("First".to_string(), 0),
                ("Grandchild".to_string(), 1),
                ("Next".to_string(), 0),
            ]
        );
    }

    #[test]
    fn deleting_parent_promotes_descendants_one_level() {
        let mut store = build_store("Parent\n\tChild\n\t\tGrandchild\nNext\n");
        assert!(matches!(store.delete(0), DeleteOutcome::Deleted { .. }));
        let depths: Vec<usize> = store.tasks().iter().map(|task| task.depth).collect();
        assert_eq!(depths, vec![0, 1, 0]);
    }

    #[test]
    fn bulk_delete_promotes_once_for_each_deleted_ancestor() {
        let mut store = build_store("Parent\n\tChild\n\t\tGrandchild\nNext\n");
        assert!(matches!(
            store.delete_many(&[0, 1]),
            BulkDeleteOutcome::Done { deleted: 2 }
        ));
        assert_eq!(store.tasks()[0].editable_raw(), "Grandchild");
        assert_eq!(store.tasks()[0].depth, 0);
        assert_eq!(store.tasks()[1].raw, "Next");
    }

    #[test]
    fn recurring_successor_is_inserted_after_the_completed_subtree() {
        let mut store = build_store("Parent rec:1w\n\tOpen child\nNext\n");
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::CompletedSpawned { next: 2, .. }
        ));
        assert_eq!(store.tasks()[0].depth, 0);
        assert_eq!(store.tasks()[1].raw, "Open child");
        assert_eq!(store.tasks()[1].depth, 1);
        assert!(!store.tasks()[2].done);
        assert_eq!(store.tasks()[2].depth, 0);
        assert_eq!(store.tasks()[3].raw, "Next");
    }

    #[test]
    fn identical_recurring_children_in_different_branches_each_spawn() {
        let mut store = build_store(
            "First parent\n\
             \tChild rec:1w\n\
             Second parent\n\
             \tChild rec:1w\n",
        );
        assert!(matches!(
            store.toggle_complete(1),
            CompleteOutcome::CompletedSpawned { .. }
        ));
        // The first successor shifts the second branch's child from 3 to 4.
        assert!(matches!(
            store.toggle_complete(4),
            CompleteOutcome::CompletedSpawned { .. }
        ));
        let live_children = store
            .tasks()
            .iter()
            .filter(|task| !task.done && task.raw.contains("Child rec:1w"))
            .count();
        assert_eq!(live_children, 2);
    }

    #[test]
    fn recurrence_duplicate_identity_ignores_uid() {
        let mut store = build_store(
            "Child rec:1w uid:original\n\
             2026-05-06 Child rec:1w due:2026-05-13 uid:existing\n",
        );
        assert!(matches!(
            store.toggle_complete(0),
            CompleteOutcome::Completed { .. }
        ));
        assert_eq!(store.tasks().len(), 2);
    }

    #[test]
    fn failed_write_rolls_back_tasks_and_does_not_leak_into_later_write() {
        let mut store = build_store("Existing\n");
        assert!(matches!(
            store.cycle_priority(0),
            PriorityOutcome::Changed { .. }
        ));
        let before_tasks = todo::serialize(store.tasks());
        let before_disk = std::fs::read_to_string(&store.file_path).unwrap();
        let before_history = store.history.len();

        // `write_atomic` writes this sibling first. Making it a directory lets
        // reconcile read todo.txt normally, then deterministically fails the
        // write itself on every platform.
        let blocker = store.file_path.with_extension("tmp");
        std::fs::create_dir(&blocker).unwrap();
        assert!(matches!(
            store.add_finalized("Must not leak"),
            AddOutcome::Error(StoreError::Write(_))
        ));
        assert_eq!(todo::serialize(store.tasks()), before_tasks);
        assert_eq!(store.history.len(), before_history);
        assert_eq!(store.last_disk, before_disk);
        assert_eq!(
            std::fs::read_to_string(&store.file_path).unwrap(),
            before_disk
        );

        std::fs::remove_dir(&blocker).unwrap();
        assert!(matches!(
            store.add_finalized("Committed later"),
            AddOutcome::Added { .. }
        ));
        let final_disk = std::fs::read_to_string(&store.file_path).unwrap();
        assert!(final_disk.contains("Committed later"));
        assert!(!final_disk.contains("Must not leak"));
    }

    #[test]
    fn failed_recurring_bulk_write_rolls_back_completion_and_spawns() {
        let raw = "Parent rec:1d\n\tChild rec:1d\n";
        let mut store = build_store(raw);
        let blocker = store.file_path.with_extension("tmp");
        std::fs::create_dir(&blocker).unwrap();

        assert!(matches!(
            store.complete_many(&[0, 1]),
            BulkCompleteOutcome::Error(StoreError::Write(_))
        ));
        assert_eq!(todo::serialize(store.tasks()), raw);
        assert!(store.history.is_empty());
        assert_eq!(store.last_disk, raw);
        assert_eq!(std::fs::read_to_string(&store.file_path).unwrap(), raw);

        std::fs::remove_dir(&blocker).unwrap();
    }

    #[test]
    fn failed_write_preserves_full_undo_history() {
        let mut store = build_store("Task\n");
        for _ in 0..crate::app::UNDO_LIMIT.saturating_sub(1) {
            assert!(matches!(
                store.cycle_priority(0),
                PriorityOutcome::Changed { .. }
            ));
        }
        let expected_after_undo = store.tasks()[0].priority;
        assert!(matches!(
            store.cycle_priority(0),
            PriorityOutcome::Changed { .. }
        ));
        assert_eq!(store.history.len(), crate::app::UNDO_LIMIT);

        let before_tasks = todo::serialize(store.tasks());
        let blocker = store.file_path.with_extension("tmp");
        std::fs::create_dir(&blocker).unwrap();
        assert!(matches!(
            store.delete(0),
            DeleteOutcome::Error(StoreError::Write(_))
        ));
        assert_eq!(todo::serialize(store.tasks()), before_tasks);
        assert_eq!(store.history.len(), crate::app::UNDO_LIMIT);

        std::fs::remove_dir(&blocker).unwrap();
        assert!(matches!(store.undo(), crate::core::UndoOutcome::Undone));
        assert_eq!(store.tasks()[0].priority, expected_after_undo);
    }
}
