//! Headless core: the durable task store, its persistence/I-O, and all task
//! mutations. Carries no view, input, or presentation state — operations return
//! structured [`outcome`] values rather than user-facing strings. Both the TUI
//! (`App` wraps a `Store`) and the CLI (`cmd`) drive this type.

use std::path::{Path, PathBuf};

use crate::todo::{self, Task};

mod external;
mod history;
mod mutations;
mod persist;

pub mod filter;
pub mod outcome;

#[cfg(test)]
pub(crate) mod test_support;

pub use history::History;
pub use outcome::{
    AddOutcome, BulkCompleteOutcome, BulkDeleteOutcome, CompleteOutcome, DeleteOutcome,
    DrainReport, EditOutcome, HierarchyOutcome, PriorityOutcome, Reconcile, StoreError, TagOutcome,
    UndoOutcome,
};

/// The durable task store. Owns the live task list, undo history, and on-disk
/// reconciliation snapshots.
pub struct Store {
    pub(crate) tasks: Vec<Task>,
    pub(crate) history: History,
    pub(crate) file_path: PathBuf,
    /// Snapshot of the file body the last time we read or wrote it; used by
    /// `reconcile` to detect external edits.
    pub(crate) last_disk: String,
    /// Optional second live-task file. When configured, tasks carrying the
    /// `@Personal` context are persisted here and every other task remains in
    /// `file_path`. The in-memory list stays merged for all callers.
    pub(crate) personal_file: Option<PersonalFile>,
    pub(crate) today: String,
}

pub(crate) struct PersonalFile {
    pub(crate) path: PathBuf,
    pub(crate) last_disk: String,
}

impl Store {
    /// Construct a single-file store.
    pub fn new(file_path: PathBuf, body: String, today: String) -> Self {
        Self::assemble(file_path, body, today)
    }

    /// Construct a merged two-file store for the TUI. `body` is the ordinary
    /// todo file and `personal_body` is the dedicated `@Personal` file.
    pub fn new_with_personal(
        file_path: PathBuf,
        personal_path: PathBuf,
        body: String,
        personal_body: String,
        today: String,
    ) -> Self {
        Self::assemble_with_personal(file_path, personal_path, body, personal_body, today)
    }

    /// Construct a single-file store for the one-shot CLI.
    pub fn open_sync(file_path: PathBuf, body: String, today: String) -> Self {
        Self::assemble(file_path, body, today)
    }

    /// Synchronous counterpart to [`Store::new_with_personal`].
    pub fn open_sync_with_personal(
        file_path: PathBuf,
        personal_path: PathBuf,
        body: String,
        personal_body: String,
        today: String,
    ) -> Self {
        Self::assemble_with_personal(file_path, personal_path, body, personal_body, today)
    }

    fn assemble(file_path: PathBuf, body: String, today: String) -> Self {
        let tasks = todo::parse_file(&body);
        Self {
            tasks,
            history: History::default(),
            file_path,
            last_disk: body,
            personal_file: None,
            today,
        }
    }

    fn assemble_with_personal(
        file_path: PathBuf,
        personal_path: PathBuf,
        body: String,
        personal_body: String,
        today: String,
    ) -> Self {
        let mut tasks = todo::parse_file(&body);
        tasks.extend(todo::parse_file(&personal_body));
        Self {
            tasks,
            history: History::default(),
            file_path,
            last_disk: body,
            personal_file: Some(PersonalFile {
                path: personal_path,
                last_disk: personal_body,
            }),
            today,
        }
    }

    pub fn tasks(&self) -> &[Task] {
        &self.tasks
    }

    pub fn today(&self) -> &str {
        &self.today
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    pub fn personal_file_path(&self) -> Option<&Path> {
        self.personal_file.as_ref().map(|file| file.path.as_path())
    }

    /// Cloned `raw` for the task at `abs`, or `None` if out of range.
    pub fn task_raw(&self, abs: usize) -> Option<String> {
        self.tasks.get(abs).map(|t| t.raw.clone())
    }

    /// Direct-edit text with durable internal bookkeeping removed. Saving the
    /// edit stamps and restores the metadata through the normal mutation path.
    pub fn task_editable_raw(&self, abs: usize) -> Option<String> {
        self.tasks.get(abs).map(Task::editable_raw)
    }

    /// Direct-edit draft text with creation and internal modification dates
    /// hidden. The save path reattaches the preserved creation date.
    pub fn task_editor_raw(&self, abs: usize) -> Option<String> {
        self.tasks.get(abs).map(Task::editor_raw)
    }

    /// Update the cached "today". Returns `true` iff the value changed, so the
    /// caller knows to recompute any date-dependent view state.
    pub fn set_today(&mut self, today: String) -> bool {
        if self.today == today {
            return false;
        }
        self.today = today;
        true
    }
}
