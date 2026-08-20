use super::App;
use super::types::Sort;
use crate::core::filter::{self, ListDueBucket};

/// One entry per visible row, parallel to `visible_cache`. Renderers detect
/// group transitions by comparing successive entries; under `Sort::File` every
/// row is `None` so the renderer skips headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupKey {
    None,
    /// `Some('A'..='Z')` for a graded priority, `None` for unprioritized.
    ListPriority(Option<char>),
    ListDue(ListDueBucket),
}

impl App {
    /// Indices into the task list after filter + sort, in display order.
    /// Reads the cache populated by `recompute_visible`.
    pub fn visible_indices(&self) -> &[usize] {
        &self.visible_cache
    }

    /// Group key per row, parallel to `visible_indices()`.
    pub fn visible_groups(&self) -> &[GroupKey] {
        &self.visible_groups
    }

    /// Recompute the cached visible-index list and parallel group keys. Call
    /// after any mutation that affects filters, sorting, or tasks.
    pub fn recompute_visible(&mut self) {
        self.rebuild_list_cache();
    }

    fn rebuild_list_cache(&mut self) {
        let needle = (!self.filter.search.is_empty()).then_some(self.filter.search.as_str());
        let tasks = self.store.tasks();
        let today = self.store.today();

        // Rank live work first using the active sort. Recent completed work is
        // appended to the same tree assembly pass, so a completed ancestor is
        // never rendered once as context and again in a detached DONE bucket.
        let mut direct: Vec<usize> = (0..tasks.len())
            .filter(|&i| {
                !tasks[i].done
                    && filter::list_predicate(
                        &tasks[i],
                        false,
                        self.prefs.show_future,
                        today,
                        &self.filter,
                        needle,
                    )
            })
            .collect();

        filter::sort_by_prefs_with_week_start(
            &mut direct,
            tasks,
            self.prefs.sort,
            today,
            self.prefs.week_start,
        );
        if self.prefs.show_done {
            let mut done_direct: Vec<usize> = (0..tasks.len())
                .filter(|&i| {
                    filter::done_bucket_predicate(
                        &tasks[i],
                        self.prefs.show_done,
                        self.prefs.show_future,
                        today,
                        &self.filter,
                        needle,
                    )
                })
                .collect();
            done_direct.sort_by(|&a, &b| {
                tasks[b]
                    .done_date
                    .as_deref()
                    .unwrap_or("")
                    .cmp(tasks[a].done_date.as_deref().unwrap_or(""))
                    .then_with(|| a.cmp(&b))
            });
            direct.extend(done_direct);
        }

        let (idxs, groups) = tree_section(tasks, &direct, |best| {
            if tasks[best].done {
                return GroupKey::ListDue(ListDueBucket::Done);
            }
            match self.prefs.sort {
                Sort::File => GroupKey::None,
                Sort::Priority => GroupKey::ListPriority(tasks[best].priority),
                Sort::Due => GroupKey::ListDue(filter::due_bucket_with_week_start(
                    &tasks[best],
                    today,
                    self.prefs.week_start,
                )),
            }
        });

        self.visible_groups = groups;
        self.visible_cache = idxs;
    }

    pub fn cur_abs(&self) -> Option<usize> {
        self.visible_cache.get(self.cursor).copied()
    }

    pub fn clamp_cursor(&mut self) {
        let len = self.visible_cache.len();
        if len == 0 {
            self.cursor = 0;
        } else if self.cursor >= len {
            self.cursor = len - 1;
        }
    }

    /// Move the cursor to wherever `abs` lives in the current visible list.
    /// Falls back to clamping if `abs` was filtered out.
    pub(super) fn follow_cursor(&mut self, abs: usize) {
        if let Some(pos) = self.visible_cache.iter().position(|&i| i == abs) {
            self.cursor = pos;
        } else {
            self.clamp_cursor();
        }
    }
}

/// Assemble a filtered/sorted task tree. `ranked_direct` contains only tasks
/// that directly pass the active predicate in desired sort order. Ancestors
/// are added for orientation, then complete top-level blocks are ranked by
/// their best direct member. Within each block, sibling branches follow their
/// best direct descendant while every parent remains above its own subtree.
fn tree_section(
    tasks: &[crate::todo::Task],
    ranked_direct: &[usize],
    group_for_best: impl Fn(usize) -> GroupKey,
) -> (Vec<usize>, Vec<GroupKey>) {
    if tasks.is_empty() || ranked_direct.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let mut included = vec![false; tasks.len()];
    let mut direct = vec![false; tasks.len()];
    for &index in ranked_direct {
        if index >= tasks.len() {
            continue;
        }
        direct[index] = true;
        included[index] = true;
        let mut depth = tasks[index].depth;
        for ancestor in (0..index).rev() {
            if tasks[ancestor].depth < depth {
                included[ancestor] = true;
                depth = tasks[ancestor].depth;
                if depth == 0 {
                    break;
                }
            }
        }
    }

    let mut rank = vec![usize::MAX; tasks.len()];
    for (position, &index) in ranked_direct.iter().enumerate() {
        if index < rank.len() {
            rank[index] = position;
        }
    }

    // Rebuild the included forest, then let every branch inherit the rank of
    // its best directly matched descendant. Sorting sibling branches by that
    // inherited rank gives nested work the same urgency semantics as roots
    // without ever detaching grandchildren from their parent.
    let mut parents = vec![None; tasks.len()];
    let mut children = vec![Vec::<usize>::new(); tasks.len()];
    let mut stack = Vec::<usize>::new();
    for (index, task) in tasks.iter().enumerate() {
        while stack
            .last()
            .is_some_and(|parent| tasks[*parent].depth >= task.depth)
        {
            stack.pop();
        }
        if !included[index] {
            continue;
        }
        if let Some(parent) = stack.last().copied() {
            parents[index] = Some(parent);
            children[parent].push(index);
        }
        stack.push(index);
    }

    let mut subtree_rank = rank.clone();
    for index in (0..tasks.len()).rev() {
        if !included[index] {
            continue;
        }
        if let Some(parent) = parents[index] {
            subtree_rank[parent] = subtree_rank[parent].min(subtree_rank[index]);
        }
    }
    for siblings in &mut children {
        siblings.sort_by_key(|child| (subtree_rank[*child], *child));
    }

    let mut ranges = Vec::new();
    let mut start = 0usize;
    for (index, task) in tasks.iter().enumerate().skip(1) {
        if task.depth == 0 {
            ranges.push((start, index));
            start = index;
        }
    }
    ranges.push((start, tasks.len()));

    let mut blocks = Vec::new();
    for (start, end) in ranges {
        let Some(best) = (start..end)
            .filter(|&index| direct[index])
            .min_by_key(|&index| rank[index])
        else {
            continue;
        };
        blocks.push((rank[best], start, end, best));
    }
    blocks.sort_by_key(|&(best_rank, start, _, _)| (best_rank, start));

    let mut indices = Vec::new();
    let mut groups = Vec::new();
    for (_, start, end, best) in blocks {
        let group = group_for_best(best);
        let mut pending = vec![start];
        while let Some(index) = pending.pop() {
            if index >= end || !included[index] {
                continue;
            }
            indices.push(index);
            groups.push(group.clone());
            pending.extend(children[index].iter().rev().copied());
        }
    }
    (indices, groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::build_app;
    use crate::core::filter::ListDueBucket;

    #[test]
    fn search_matches_case_insensitive_contiguous_terms() {
        let mut app = build_app(
            "2026-05-01 Email Wu about demo\n\
             2026-05-01 work on follow up\n\
             2026-05-01 buy milk\n",
        );
        app.filter.search = "wu".into();
        app.recompute_visible();
        assert_eq!(app.visible_indices().len(), 1);
        assert_eq!(
            app.tasks()[app.visible_indices()[0]].raw,
            "2026-05-01 Email Wu about demo"
        );

        app.filter.search = "WU email".into();
        app.recompute_visible();
        assert_eq!(app.visible_indices().len(), 1);
        assert_eq!(
            app.tasks()[app.visible_indices()[0]].raw,
            "2026-05-01 Email Wu about demo"
        );
    }

    #[test]
    fn search_matches_body_not_dates() {
        let mut app = build_app("2026-05-01 buy milk\n2026-04-01 something else\n");
        app.filter.search = "2026".into();
        app.recompute_visible();
        assert_eq!(app.visible_indices().len(), 0);
    }

    #[test]
    fn visible_cache_updates_after_mutation() {
        let mut app = build_app("a\nb\nc\n");
        assert_eq!(app.visible_indices().len(), 3);
        app.draft_set("d".into());
        app.add_from_draft();
        assert_eq!(app.visible_indices().len(), 4);
    }

    #[test]
    fn list_groups_are_none_under_sort_file() {
        let mut app = build_app("(A) a\n(B) b\nc\n");
        app.prefs.sort = Sort::File;
        app.recompute_visible();
        let groups = app.visible_groups();
        assert_eq!(groups.len(), 3);
        for g in groups {
            assert!(matches!(g, GroupKey::None));
        }
    }

    #[test]
    fn list_groups_track_priority_under_sort_priority() {
        let mut app = build_app("(A) a\n(B) b\nc\n(A) a2\n");
        app.prefs.sort = Sort::Priority;
        app.recompute_visible();
        let groups = app.visible_groups();
        assert_eq!(groups.len(), 4);
        assert_eq!(groups[0], GroupKey::ListPriority(Some('A')));
        assert_eq!(groups[1], GroupKey::ListPriority(Some('A')));
        assert_eq!(groups[2], GroupKey::ListPriority(Some('B')));
        assert_eq!(groups[3], GroupKey::ListPriority(None));
    }

    #[test]
    fn list_groups_bucket_due_dates_under_sort_due() {
        let raw = "a due:2026-05-04\n\
                   b due:2026-05-06\n\
                   c due:2026-05-07\n\
                   d due:2026-05-08\n\
                   e due:2026-05-15\n\
                   f due:2026-05-25\n\
                   g\n\
                   (P) h due:2026-05-06\n\
                   (W) i due:2026-05-06\n";
        let mut app = build_app(raw);
        app.prefs.sort = Sort::Due;
        app.recompute_visible();
        let groups = app.visible_groups();
        assert_eq!(groups.len(), 9);
        assert_eq!(groups[0], GroupKey::ListDue(ListDueBucket::Overdue));
        assert_eq!(groups[1], GroupKey::ListDue(ListDueBucket::Today));
        assert_eq!(groups[2], GroupKey::ListDue(ListDueBucket::Tomorrow));
        assert_eq!(groups[3], GroupKey::ListDue(ListDueBucket::ThisWeek));
        assert_eq!(groups[4], GroupKey::ListDue(ListDueBucket::NextWeek));
        assert_eq!(groups[5], GroupKey::ListDue(ListDueBucket::Later));
        assert_eq!(groups[6], GroupKey::ListDue(ListDueBucket::NoDue));
        assert_eq!(groups[7], GroupKey::ListDue(ListDueBucket::Pending));
        assert_eq!(groups[8], GroupKey::ListDue(ListDueBucket::Waiting));
    }

    #[test]
    fn future_absolute_threshold_hidden_by_default() {
        let mut app = build_app("future task t:2030-01-01\nvisible task\n");
        assert_eq!(app.visible_indices().len(), 1);
        assert_eq!(app.tasks()[app.visible_indices()[0]].raw, "visible task");
        app.prefs.show_future = true;
        app.recompute_visible();
        assert_eq!(app.visible_indices().len(), 2);
    }

    #[test]
    fn relative_threshold_anchors_on_due() {
        let mut app = build_app("Pay rent due:2026-05-15 t:-3d\n");
        assert_eq!(app.visible_indices().len(), 0);
        app.prefs.show_future = true;
        app.recompute_visible();
        assert_eq!(app.visible_indices().len(), 1);
    }

    #[test]
    fn show_done_renders_each_recent_completed_task_once() {
        let raw = "x 2026-05-06 2026-05-01 done today due:2026-05-06\n\
                   x 2026-05-05 2026-05-01 done yesterday due:2026-05-05\n\
                   x 2026-05-03 2026-05-01 done no due\n\
                   x 2026-04-25 2026-04-01 old done today due:2026-05-06\n\
                   pending due:2026-05-05\n";
        let mut app = build_app(raw);
        app.prefs.sort = Sort::Due;
        app.prefs.show_done = true;
        app.recompute_visible();

        let visible = app
            .visible_indices()
            .iter()
            .map(|&i| app.tasks()[i].raw.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            visible,
            vec![
                "pending due:2026-05-05",
                "x 2026-05-06 2026-05-01 done today due:2026-05-06",
                "x 2026-05-05 2026-05-01 done yesterday due:2026-05-05",
                "x 2026-05-03 2026-05-01 done no due",
            ]
        );
        assert_eq!(
            app.visible_groups(),
            &[
                GroupKey::ListDue(ListDueBucket::Overdue),
                GroupKey::ListDue(ListDueBucket::Done),
                GroupKey::ListDue(ListDueBucket::Done),
                GroupKey::ListDue(ListDueBucket::Done),
            ]
        );

        app.prefs.show_done = false;
        app.recompute_visible();
        let visible = app
            .visible_indices()
            .iter()
            .map(|&i| app.tasks()[i].raw.as_str())
            .collect::<Vec<_>>();
        assert_eq!(visible, vec!["pending due:2026-05-05"]);
    }

    #[test]
    fn completed_parent_with_open_child_is_one_cohesive_active_tree() {
        let mut app = build_app(
            "x 2026-05-06 2026-05-01 completed parent\n\
             \topen child due:2026-05-06\n",
        );
        app.prefs.sort = Sort::Due;
        app.prefs.show_done = true;
        app.recompute_visible();

        assert_eq!(app.visible_indices(), &[0, 1]);
        assert_eq!(
            app.visible_groups(),
            &[
                GroupKey::ListDue(ListDueBucket::Today),
                GroupKey::ListDue(ListDueBucket::Today),
            ]
        );
    }

    #[test]
    fn child_search_reveals_ancestor_but_not_unmatched_sibling() {
        let mut app = build_app("Parent\n\tmatching child\n\tunrelated sibling\nOther root\n");
        app.prefs.sort = Sort::File;
        app.filter.search = "matching".into();
        app.recompute_visible();

        assert_eq!(app.visible_indices(), &[0, 1]);
    }

    #[test]
    fn descendant_priority_ranks_whole_tree_without_detaching_children() {
        let mut app = build_app("Low root\n\t(A) urgent child\n(B) other root\n");
        app.prefs.sort = Sort::Priority;
        app.recompute_visible();

        assert_eq!(app.visible_indices(), &[0, 1, 2]);
        assert_eq!(
            app.visible_groups(),
            &[
                GroupKey::ListPriority(Some('A')),
                GroupKey::ListPriority(Some('A')),
                GroupKey::ListPriority(Some('B')),
            ]
        );
    }

    #[test]
    fn nearest_deadline_buckets_the_whole_tree_in_either_direction() {
        let mut app = build_app(
            "Parent tomorrow due:2026-05-07\n\
             \tChild next week due:2026-05-15\n\
             Parent next week due:2026-05-15\n\
             \tChild tomorrow due:2026-05-07\n",
        );
        app.prefs.sort = Sort::Due;
        app.recompute_visible();

        assert_eq!(app.visible_indices(), &[0, 1, 2, 3]);
        assert_eq!(
            app.visible_groups(),
            &[
                GroupKey::ListDue(ListDueBucket::Tomorrow),
                GroupKey::ListDue(ListDueBucket::Tomorrow),
                GroupKey::ListDue(ListDueBucket::Tomorrow),
                GroupKey::ListDue(ListDueBucket::Tomorrow),
            ]
        );
    }

    #[test]
    fn due_sort_orders_sibling_subtrees_by_their_most_urgent_member() {
        let mut app = build_app(
            "Parent due:2026-05-30\n\
             \tLater branch due:2026-05-15\n\
             \t\tToday grandchild due:2026-05-06\n\
             \tTomorrow low due:2026-05-07\n\
             \t(A) Tomorrow high due:2026-05-07\n\
             \tThis week due:2026-05-08\n",
        );
        app.prefs.sort = Sort::Due;
        app.recompute_visible();

        let visible = app
            .visible_indices()
            .iter()
            .map(|&index| app.tasks()[index].raw.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            visible,
            vec![
                "Parent due:2026-05-30",
                "Later branch due:2026-05-15",
                "Today grandchild due:2026-05-06",
                "(A) Tomorrow high due:2026-05-07",
                "Tomorrow low due:2026-05-07",
                "This week due:2026-05-08",
            ]
        );
        assert!(
            app.visible_groups()
                .iter()
                .all(|group| *group == GroupKey::ListDue(ListDueBucket::Today))
        );
    }

    #[test]
    fn refresh_today_unhides_tasks_when_date_advances() {
        let mut app = build_app("future task t:2026-05-07\nvisible task\n");
        assert_eq!(app.visible_indices().len(), 1);
        let changed = app.refresh_today("2026-05-07".into());
        assert!(changed);
        assert_eq!(app.today(), "2026-05-07");
        assert_eq!(app.visible_indices().len(), 2);
    }

    #[test]
    fn refresh_today_is_noop_when_date_unchanged() {
        let mut app = build_app("a\n");
        let changed = app.refresh_today("2026-05-06".into());
        assert!(!changed);
        assert_eq!(app.today(), "2026-05-06");
    }
}
