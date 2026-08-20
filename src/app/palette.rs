//! Command palette catalog and filter. Maps every `Action` variant to a
//! human-readable label and its current keybinding, then filters by fuzzy
//! subsequence match against the label.
use super::types::Mode;
use crate::action::Action;
use crate::search::subseq_match_ci;

#[derive(Debug, Clone, Copy)]
pub struct PaletteEntry {
    pub label: &'static str,
    pub keys: &'static str,
    pub action: Action,
}

/// Every action that's meaningful to invoke from the palette. An empty `keys`
/// label means the action is palette-only unless the user binds it explicitly.
pub const ENTRIES: &[PaletteEntry] = &[
    PaletteEntry {
        label: "new task",
        keys: "n",
        action: Action::BeginAdd,
    },
    PaletteEntry {
        label: "edit current task",
        keys: "Enter",
        action: Action::BeginEdit,
    },
    PaletteEntry {
        label: "new sub-task",
        keys: "N",
        action: Action::BeginSubtask,
    },
    PaletteEntry {
        label: "move subtree beneath selected task",
        keys: "Tab",
        action: Action::IndentTask,
    },
    PaletteEntry {
        label: "outdent task subtree",
        keys: "Shift-Tab",
        action: Action::OutdentTask,
    },
    PaletteEntry {
        label: "toggle complete",
        keys: "x",
        action: Action::ToggleComplete,
    },
    PaletteEntry {
        label: "delete task",
        keys: "dd / Del",
        action: Action::Delete,
    },
    PaletteEntry {
        label: "cycle priority",
        keys: "p",
        action: Action::CyclePriority,
    },
    PaletteEntry {
        label: "toggle pending",
        keys: "P",
        action: Action::TogglePending,
    },
    PaletteEntry {
        label: "toggle waiting",
        keys: "W",
        action: Action::ToggleWaiting,
    },
    PaletteEntry {
        label: "add or remove context on current task",
        keys: "",
        action: Action::BeginPromptContext,
    },
    PaletteEntry {
        label: "copy line to clipboard",
        keys: "",
        action: Action::CopyLine,
    },
    PaletteEntry {
        label: "copy task text to clipboard",
        keys: "c",
        action: Action::CopyBody,
    },
    PaletteEntry {
        label: "undo",
        keys: "u",
        action: Action::Undo,
    },
    PaletteEntry {
        label: "cursor down",
        keys: "j / ↓",
        action: Action::CursorDown,
    },
    PaletteEntry {
        label: "cursor up",
        keys: "k / ↑",
        action: Action::CursorUp,
    },
    PaletteEntry {
        label: "jump to first task",
        keys: "",
        action: Action::CursorTop,
    },
    PaletteEntry {
        label: "jump to last task",
        keys: "",
        action: Action::CursorBottom,
    },
    PaletteEntry {
        label: "page down",
        keys: "",
        action: Action::HalfPageDown,
    },
    PaletteEntry {
        label: "page up",
        keys: "",
        action: Action::HalfPageUp,
    },
    PaletteEntry {
        label: "search tasks",
        keys: "/",
        action: Action::BeginSearch,
    },
    PaletteEntry {
        label: "filter by context",
        keys: "",
        action: Action::PickContext,
    },
    PaletteEntry {
        label: "pick saved filter",
        keys: "",
        action: Action::PickSavedFilter,
    },
    PaletteEntry {
        label: "save search as filter",
        keys: "",
        action: Action::SaveCurrentFilter,
    },
    PaletteEntry {
        label: "cycle sort",
        keys: "",
        action: Action::CycleSort,
    },
    PaletteEntry {
        label: "cycle week start",
        keys: "",
        action: Action::CycleWeekStart,
    },
    PaletteEntry {
        label: "multi-select tasks",
        keys: "",
        action: Action::ToggleVisual,
    },
    PaletteEntry {
        label: "toggle selected row",
        keys: "Space",
        action: Action::ToggleSelected,
    },
    PaletteEntry {
        label: "show recent completed tasks",
        keys: "",
        action: Action::ToggleShowDone,
    },
    PaletteEntry {
        label: "show future in list",
        keys: "",
        action: Action::ToggleShowFuture,
    },
    PaletteEntry {
        label: "toggle filter pane",
        keys: "[",
        action: Action::ToggleLeftPane,
    },
    PaletteEntry {
        label: "toggle detail pane",
        keys: "]",
        action: Action::ToggleRightPane,
    },
    PaletteEntry {
        label: "pick theme",
        keys: "",
        action: Action::OpenThemePicker,
    },
    PaletteEntry {
        label: "cycle theme",
        keys: "",
        action: Action::CycleTheme,
    },
    PaletteEntry {
        label: "cycle density",
        keys: "",
        action: Action::CycleDensity,
    },
    PaletteEntry {
        label: "toggle line numbers",
        keys: "",
        action: Action::ToggleLineNum,
    },
    PaletteEntry {
        label: "open help",
        keys: "?",
        action: Action::OpenHelp,
    },
    PaletteEntry {
        label: "open settings",
        keys: ",",
        action: Action::OpenSettings,
    },
    PaletteEntry {
        label: "open command palette",
        keys: ":",
        action: Action::OpenCommandPalette,
    },
    PaletteEntry {
        label: "open browser task workspace",
        keys: "s",
        action: Action::OpenShare,
    },
    PaletteEntry {
        label: "sync Google Calendar",
        keys: "",
        action: Action::SyncCalendar,
    },
    PaletteEntry {
        label: "sync tasks website",
        keys: "V",
        action: Action::SyncTasksSite,
    },
    PaletteEntry {
        label: "escape / clear",
        keys: "Esc",
        action: Action::EscapeStack,
    },
    PaletteEntry {
        label: "quit",
        keys: "q",
        action: Action::Quit,
    },
    PaletteEntry {
        label: "reschedule",
        keys: "r",
        action: Action::Reschedule,
    },
];

#[derive(Debug, Default, Clone)]
pub struct CommandPaletteState {
    /// Highlighted row in the *filtered* list. Reset to 0 whenever the user
    /// edits the search text so the highlight doesn't get stranded past the
    /// new result count.
    pub cursor: usize,
    /// Mode the user was in when they opened the palette. Restored on close
    /// so that opening the palette from Visual mode (with a selection) and
    /// cancelling — or running a visual-aware action like ToggleComplete —
    /// keeps the selection meaningful instead of silently dropping into
    /// Normal.
    prior_mode: Option<Mode>,
    /// Cached filter inputs and outputs. `refresh` recomputes only when the
    /// needle changes, so multiple call sites (Enter, Up/Down, render) can
    /// read `hits()` per frame without re-running the match each time.
    cached_needle: String,
    cached_hits: Vec<PaletteHit>,
}

impl CommandPaletteState {
    /// Snapshot the mode the palette is being opened from, reset the
    /// highlight, and seed the cache with the unfiltered list so the first
    /// frame doesn't have to fall through `refresh`.
    pub fn open(&mut self, prior: Mode) {
        self.cursor = 0;
        self.prior_mode = Some(prior);
        self.cached_needle.clear();
        self.cached_hits = filtered("");
    }

    /// Consume the snapshot taken in `open`. Defaults to `Normal` if the
    /// palette was somehow closed without a matching open — keeps the close
    /// path total instead of panicking.
    pub fn take_prior(&mut self) -> Mode {
        self.prior_mode.take().unwrap_or(Mode::Normal)
    }

    /// Read the snapshot without consuming it. Renderers use this to keep
    /// the underlying UI looking the same while the palette overlay is open.
    pub fn prior(&self) -> Option<Mode> {
        self.prior_mode
    }

    /// Currently visible hits, in rank order. Computed at most once per
    /// `refresh` call.
    pub fn hits(&self) -> &[PaletteHit] {
        &self.cached_hits
    }

    /// Recompute `hits` if `needle` differs from the cached needle and snap
    /// the highlight back to the top. Cheap no-op when the needle is the
    /// same (e.g., a cursor-move keystroke that doesn't change the draft).
    pub fn refresh(&mut self, needle: &str) {
        if self.cached_needle == needle {
            return;
        }
        self.cached_needle.clear();
        self.cached_needle.push_str(needle);
        self.cached_hits = filtered(needle);
        self.cursor = 0;
    }

    /// Move the highlight by `dir` rows with wrap-around. No-op when the
    /// filtered list is empty.
    pub fn step(&mut self, dir: i32) {
        let len = self.cached_hits.len();
        if len == 0 {
            return;
        }
        let cur = self.cursor.min(len - 1) as i32;
        let next = (cur + dir).rem_euclid(len as i32) as usize;
        self.cursor = next;
    }

    pub fn select(&mut self, idx: usize) {
        let len = self.cached_hits.len();
        if len == 0 {
            return;
        }
        self.cursor = idx.min(len - 1);
    }

    /// Action under the highlight, if any. Returns `None` when the filter
    /// produced no matches.
    pub fn current_action(&self) -> Option<Action> {
        let hit = self.cached_hits.get(self.cursor)?;
        ENTRIES.get(hit.entry_idx).map(|e| e.action)
    }
}

/// One filtered hit: the index into `ENTRIES`, plus the matched byte offsets
/// inside that entry's label (for highlighting).
#[derive(Debug, Clone)]
pub struct PaletteHit {
    pub entry_idx: usize,
    pub match_positions: Vec<usize>,
}

/// Filter `ENTRIES` against `needle`. Empty needle returns every entry in
/// declaration order. Non-empty needle returns only entries whose label
/// contains the needle as a case-insensitive subsequence, ranked by:
///   1. where the first match sits — byte 0 beats a word-boundary match beats
///      a mid-word match.
///   2. tightness of the run (smaller span first).
///   3. declaration order, via the stable sort.
pub fn filtered(needle: &str) -> Vec<PaletteHit> {
    if needle.is_empty() {
        return ENTRIES
            .iter()
            .enumerate()
            .map(|(i, _)| PaletteHit {
                entry_idx: i,
                match_positions: Vec::new(),
            })
            .collect();
    }
    let mut hits: Vec<((u8, usize), PaletteHit)> = ENTRIES
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            subseq_match_ci(e.label, needle).map(|positions| {
                let rank = rank_hit(e.label, &positions);
                (
                    rank,
                    PaletteHit {
                        entry_idx: i,
                        match_positions: positions,
                    },
                )
            })
        })
        .collect();
    // Stable sort preserves declaration order within a rank tier.
    hits.sort_by_key(|(rank, _)| *rank);
    hits.into_iter().map(|(_, h)| h).collect()
}

fn rank_hit(label: &str, positions: &[usize]) -> (u8, usize) {
    // `positions` is non-empty here: subseq_match_ci returns Some only for
    // a fully-matched needle, and the empty-needle case returns earlier.
    let first = positions[0];
    let last = positions[positions.len() - 1];
    let span = last - first;
    let start_tier = if first == 0 {
        0
    } else if is_word_boundary(label, first) {
        1
    } else {
        2
    };
    (start_tier, span)
}

/// True when `byte` is the start of a word: position 0, or the previous
/// char is non-alphanumeric (whitespace, punctuation, …). `byte` is assumed
/// to fall on a char boundary, which it does for every position returned by
/// `subseq_match_ci`.
fn is_word_boundary(s: &str, byte: usize) -> bool {
    if byte == 0 {
        return true;
    }
    s[..byte]
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_needle_returns_all_entries() {
        let hits = filtered("");
        assert_eq!(hits.len(), ENTRIES.len());
    }

    #[test]
    fn matches_subsequence_in_label() {
        let hits = filtered("filter");
        assert!(!hits.is_empty());
        // Every hit must contain the needle (case-insensitive) in order.
        for h in &hits {
            let label = ENTRIES[h.entry_idx].label.to_lowercase();
            let mut needle = "filter".chars();
            let mut cur = needle.next();
            for ch in label.chars() {
                if Some(ch) == cur {
                    cur = needle.next();
                }
            }
            assert!(
                cur.is_none(),
                "label {:?} should match 'filter'",
                ENTRIES[h.entry_idx].label
            );
        }
    }

    #[test]
    fn no_match_returns_empty() {
        assert!(filtered("zzzqqq").is_empty());
    }

    #[test]
    fn start_of_label_ranks_above_mid_label() {
        let hits = filtered("filter");
        let labels: Vec<&str> = hits.iter().map(|h| ENTRIES[h.entry_idx].label).collect();
        assert_eq!(labels.first().copied(), Some("filter by context"));
    }

    #[test]
    fn tighter_match_ranks_above_gappier_within_tier() {
        // Both labels start mid-word for needle "ye" (matches `y` then `e`).
        // "cycle theme":  y@2  e@5  → span 3
        // "cycle density": y@2 e@10 → span 8
        // Same start tier, so tightness decides.
        let hits = filtered("ye");
        let labels: Vec<&str> = hits.iter().map(|h| ENTRIES[h.entry_idx].label).collect();
        let theme = labels.iter().position(|&l| l == "cycle theme");
        let density = labels.iter().position(|&l| l == "cycle density");
        if let (Some(t), Some(d)) = (theme, density) {
            assert!(t < d, "tighter span should rank first within a tier");
        }
    }

    #[test]
    fn case_insensitive_match() {
        let upper = filtered("FILTER");
        let lower = filtered("filter");
        assert_eq!(upper.len(), lower.len());
        let upper_ids: Vec<usize> = upper.iter().map(|h| h.entry_idx).collect();
        let lower_ids: Vec<usize> = lower.iter().map(|h| h.entry_idx).collect();
        assert_eq!(upper_ids, lower_ids);
    }

    #[test]
    fn entries_cover_every_meaningful_action() {
        // Every user-facing Action variant must be reachable from the palette.
        let actions: Vec<Action> = ENTRIES.iter().map(|e| e.action).collect();
        let required = [
            Action::Quit,
            Action::CursorDown,
            Action::CursorUp,
            Action::CursorTop,
            Action::CursorBottom,
            Action::HalfPageDown,
            Action::HalfPageUp,
            Action::BeginAdd,
            Action::BeginSubtask,
            Action::BeginEdit,
            Action::IndentTask,
            Action::OutdentTask,
            Action::ToggleComplete,
            Action::Delete,
            Action::CyclePriority,
            Action::TogglePending,
            Action::ToggleWaiting,
            Action::BeginSearch,
            Action::OpenHelp,
            Action::OpenSettings,
            Action::OpenCommandPalette,
            Action::Undo,
            Action::ToggleVisual,
            Action::ToggleSelected,
            Action::PickContext,
            Action::PickSavedFilter,
            Action::SaveCurrentFilter,
            Action::CycleSort,
            Action::CycleWeekStart,
            Action::BeginPromptContext,
            Action::ToggleLeftPane,
            Action::ToggleRightPane,
            Action::CycleTheme,
            Action::CycleDensity,
            Action::ToggleLineNum,
            Action::ToggleShowDone,
            Action::ToggleShowFuture,
            Action::CopyLine,
            Action::CopyBody,
            Action::EscapeStack,
            Action::OpenShare,
            Action::OpenThemePicker,
            Action::SyncCalendar,
            Action::SyncTasksSite,
            Action::Reschedule,
        ];
        for a in required {
            assert!(actions.contains(&a), "missing palette entry for {a:?}");
        }
    }
}
