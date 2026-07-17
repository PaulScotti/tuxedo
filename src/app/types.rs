use std::cell::Cell;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

pub const LEADER_WINDOW: Duration = Duration::from_millis(600);
pub const FLASH_TTL: Duration = Duration::from_millis(1400);
pub const UNDO_LIMIT: usize = 50;
pub const AUTOCOMPLETE_CAP: usize = 8;

/// Outcome of `add_from_draft`. The Enter handler in `main.rs` uses this to
/// decide whether to exit Insert mode: `Parsed` means the NL pre-pass
/// rewrote the buffer but did not save, so the user should stay in Insert
/// to review/edit before pressing Enter a second time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddOutcome {
    Saved,
    Parsed,
    Empty,
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Insert,
    Search,
    Visual,
    Help,
    Settings,
    PromptProject,    // text input → add project on current task
    PromptContext,    // text input → add/remove context on current task
    PickProject,      // j/k cycles through projects to filter by
    PickContext,      // j/k cycles through contexts to filter by
    PickSavedFilter,  // j/k cycles through saved searches to apply
    PromptSaveFilter, // text input → name the current search and save it
    CommandPalette,
    /// QR + URL overlay for the in-TUI capture server. Any key
    /// dismisses; press `s` again to re-open without rebinding (the
    /// server stays running once started).
    Share,
    /// Theme picker dialog — j/k to preview themes, Enter to accept,
    /// Esc to revert.
    PickTheme,
    /// Full-screen project Big Picture + dependency timeline. The underlying
    /// task view/filter remain intact so closing returns to the same list.
    ProjectDashboard,
    /// One-line editor for a project goal, target date, or timeline node.
    ProjectEdit,
    /// First-run welcome prompt, shown when `tuxedo` is launched with no
    /// target and no `./todo.txt` exists. `c` creates `./todo.txt`, `s`
    /// opens the bundled sample, `q`/`Esc` quits without creating anything.
    Welcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectEditTarget {
    Goal,
    Start,
    Target,
    NodeTitle(String),
    NodeStart(String),
    NodeEnd(String),
    NewNode,
}

#[derive(Debug, Clone)]
pub struct ProjectDashboardState {
    pub project: Option<String>,
    pub cursor: usize,
    pub scroll: Cell<u16>,
    pub edit_target: Option<ProjectEditTarget>,
}

impl Default for ProjectDashboardState {
    fn default() -> Self {
        Self {
            project: None,
            cursor: 0,
            scroll: Cell::new(0),
            edit_target: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    List,
    Archive,
}

impl View {
    /// Stable slot index for keying per-view state arrays. Don't reorder the
    /// `View` variants without updating this together.
    pub fn idx(self) -> usize {
        match self {
            View::List => 0,
            View::Archive => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    Priority,
    Due,
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WeekStart {
    #[default]
    Sunday,
    Monday,
}

impl WeekStart {
    pub fn as_str(self) -> &'static str {
        match self {
            WeekStart::Sunday => "sunday",
            WeekStart::Monday => "monday",
        }
    }
}

impl fmt::Display for WeekStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for WeekStart {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "sunday" => Ok(WeekStart::Sunday),
            "monday" => Ok(WeekStart::Monday),
            _ => Err(()),
        }
    }
}

impl Sort {
    pub fn as_str(self) -> &'static str {
        match self {
            Sort::Priority => "priority",
            Sort::Due => "due",
            Sort::File => "file",
        }
    }
}

impl fmt::Display for Sort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Sort {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "priority" => Ok(Sort::Priority),
            "due" => Ok(Sort::Due),
            "file" => Ok(Sort::File),
            _ => Err(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Density {
    Compact,
    Comfortable,
    Cozy,
}

impl Density {
    pub fn as_str(self) -> &'static str {
        match self {
            Density::Compact => "compact",
            Density::Comfortable => "comfortable",
            Density::Cozy => "cozy",
        }
    }
}

impl fmt::Display for Density {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Density {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "compact" => Ok(Density::Compact),
            "comfortable" => Ok(Density::Comfortable),
            "cozy" => Ok(Density::Cozy),
            _ => Err(()),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub project: Option<String>,
    pub context: Option<String>,
    pub context_group: Option<ContextGroup>,
    pub search: String,
}

impl Filter {
    /// True when at least one of project / context / search is non-empty.
    pub fn has_any(&self) -> bool {
        self.project.is_some()
            || self.context.is_some()
            || self.context_group.is_some()
            || !self.search.is_empty()
    }

    /// Drop every filter component back to its empty state.
    pub fn clear(&mut self) {
        self.project = None;
        self.context = None;
        self.context_group = None;
        self.search.clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextGroup {
    PaulPersonal,
    Employees,
    CSuite,
    NoContext,
}

impl ContextGroup {
    pub fn all() -> &'static [Self] {
        &[
            Self::PaulPersonal,
            Self::Employees,
            Self::CSuite,
            Self::NoContext,
        ]
    }

    pub fn public_site() -> &'static [Self] {
        &[Self::Employees, Self::CSuite, Self::NoContext]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PaulPersonal => "Paul+Personal",
            Self::Employees => "Employees",
            Self::CSuite => "C-Suite",
            Self::NoContext => "No Context",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::PaulPersonal => "paul-personal",
            Self::Employees => "employees",
            Self::CSuite => "c-suite",
            Self::NoContext => "no-context",
        }
    }
}

/// A user-named saved search. `query` is a `/` task-search string
/// (case-insensitive contiguous term match on the task body), recalled via the
/// `ff` picker and persisted as a `filter.<name> = <query>` line in the config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedFilter {
    pub name: String,
    pub query: String,
}
