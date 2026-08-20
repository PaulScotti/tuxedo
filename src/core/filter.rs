//! Pure filtering, sorting, and grouping helpers over `[Task]`.
//!
//! These take plain data (`&Task` / `&[Task]` + `Filter`/`Sort` + flags) and
//! return decisions or orderings. They hold no view state, so both the TUI's
//! `recompute_visible` (which owns the visible-index cache) and the CLI's
//! `list`/`listpri`/`listcon` commands reuse them.

use std::cmp::Ordering;

use chrono::{Datelike, Days, NaiveDate};

use crate::app::{ContextGroup, Filter, Sort, WeekStart};
use crate::search::task_match_ci;
use crate::threshold;
use crate::todo::{self, Task};

/// Which canonical bucket a List-view row belongs to when the active sort is
/// `Sort::Due`. `NoDue` covers tasks with no `due:` tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ListDueBucket {
    Overdue,
    Today,
    Tomorrow,
    ThisWeek,
    NextWeek,
    Later,
    NoDue,
    Pending,
    Waiting,
    Done,
}

impl ListDueBucket {
    pub fn label(self) -> &'static str {
        match self {
            ListDueBucket::Overdue => "OVERDUE",
            ListDueBucket::Today => "TODAY",
            ListDueBucket::Tomorrow => "TOMORROW",
            ListDueBucket::ThisWeek => "THIS WEEK",
            ListDueBucket::NextWeek => "NEXT WEEK",
            ListDueBucket::Later => "LATER",
            ListDueBucket::NoDue => "NO DUE DATE",
            ListDueBucket::Pending => "PENDING",
            ListDueBucket::Waiting => "WAITING",
            ListDueBucket::Done => "DONE",
        }
    }
}

pub fn get_week_cutoff(today: &str) -> Option<(String, String)> {
    get_week_cutoff_from(today, WeekStart::Sunday)
}

pub fn get_week_cutoff_from(today: &str, week_start: WeekStart) -> Option<(String, String)> {
    let today = NaiveDate::parse_from_str(today, "%Y-%m-%d").ok()?;
    let weekday = today.weekday();

    let days_since_start = match week_start {
        WeekStart::Sunday => weekday.num_days_from_sunday(),
        WeekStart::Monday => weekday.num_days_from_monday(),
    };
    let days_until_end = 6 - days_since_start;

    let this_week_end = today.checked_add_days(Days::new(days_until_end as u64))?;
    let next_week_end = today.checked_add_days(Days::new((days_until_end + 7) as u64))?;

    Some((this_week_end.to_string(), next_week_end.to_string()))
}

/// If the date cannot be parsed we assign to Later
pub fn due_bucket(task: &Task, today: &str) -> ListDueBucket {
    due_bucket_with_week_start(task, today, WeekStart::Sunday)
}

pub fn due_bucket_with_week_start(
    task: &Task,
    today: &str,
    week_start: WeekStart,
) -> ListDueBucket {
    if task.priority == Some('P') {
        return ListDueBucket::Pending;
    }
    if task.priority == Some('W') {
        return ListDueBucket::Waiting;
    }

    match task.due.as_deref() {
        None => ListDueBucket::NoDue,
        Some(d) => {
            let Some((this_week, next_week)) = get_week_cutoff_from(today, week_start) else {
                return ListDueBucket::Later;
            };
            let Some(tomorrow) = NaiveDate::parse_from_str(today, "%Y-%m-%d")
                .ok()
                .and_then(|date| date.checked_add_days(Days::new(1)))
                .map(|date| date.to_string())
            else {
                return ListDueBucket::Later;
            };

            match d.cmp(today) {
                Ordering::Less => ListDueBucket::Overdue,
                Ordering::Equal => ListDueBucket::Today,
                Ordering::Greater if d == tomorrow => ListDueBucket::Tomorrow,
                Ordering::Greater if d <= this_week.as_str() => ListDueBucket::ThisWeek,
                Ordering::Greater if d <= next_week.as_str() => ListDueBucket::NextWeek,
                Ordering::Greater => ListDueBucket::Later,
            }
        }
    }
}

pub fn sort_by_prefs(idxs: &mut [usize], tasks: &[Task], sort: Sort, today: &str) {
    sort_by_prefs_with_week_start(idxs, tasks, sort, today, WeekStart::Sunday);
}

pub fn sort_by_prefs_with_week_start(
    idxs: &mut [usize],
    tasks: &[Task],
    sort: Sort,
    today: &str,
    week_start: WeekStart,
) {
    match sort {
        Sort::Priority => idxs.sort_by(cmp_priority(tasks)),
        Sort::Due => idxs.sort_by(cmp_due(tasks, today, week_start)),
        Sort::File => { /* preserve order */ }
    }
}

/// Context / combo / search predicate shared by every filtered view.
pub fn passes_user_filter(t: &Task, filter: &Filter, needle: Option<&str>) -> bool {
    if let Some(c) = &filter.context
        && !t.contexts.iter().any(|x| x == c)
    {
        return false;
    }
    if let Some(g) = filter.context_group
        && !context_group_matches(t, g)
    {
        return false;
    }
    if let Some(needle) = needle {
        let body = todo::without_internal_metadata(todo::body_after_priority(&t.raw));
        if task_match_ci(&body, needle).is_none() {
            return false;
        }
    }
    true
}

pub fn context_group_matches(t: &Task, group: ContextGroup) -> bool {
    let has = |needle: &str| t.contexts.iter().any(|c| context_eq(c, needle));
    match group {
        ContextGroup::Work => !has("Personal") && !has("JournalClub") && !has("Reading"),
        ContextGroup::PaulPersonal => has("Paul") || has("Personal"),
        ContextGroup::Employees => {
            !t.contexts.is_empty() && !has("Paul") && !has("Personal") && !has("Tanishq")
        }
        ContextGroup::CSuite => has("Paul") || has("Tanishq"),
        ContextGroup::NoContext => t.contexts.is_empty(),
    }
}

fn context_eq(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

pub fn list_predicate(
    t: &Task,
    show_done: bool,
    show_future: bool,
    today: &str,
    filter: &Filter,
    needle: Option<&str>,
) -> bool {
    if t.done {
        if !show_done || !done_is_recent(t, today) {
            return false;
        }
        if due_bucket(t, today) != ListDueBucket::Today {
            return false;
        }
    }
    if !show_future && is_future_threshold(t, today) {
        return false;
    }
    passes_user_filter(t, filter, needle)
}

/// Completed tasks stay in the normal list/export for ten days after their
/// completion date. Unknown or malformed done dates remain visible rather than
/// disappearing silently.
pub fn done_is_recent(t: &Task, today: &str) -> bool {
    if !t.done {
        return false;
    }
    let Some(done) = t.done_date.as_deref() else {
        return true;
    };
    let Ok(today) = NaiveDate::parse_from_str(today, "%Y-%m-%d") else {
        return true;
    };
    let Ok(done) = NaiveDate::parse_from_str(done, "%Y-%m-%d") else {
        return true;
    };
    let Some(cutoff) = today.checked_sub_days(Days::new(10)) else {
        return true;
    };
    done >= cutoff
}

pub fn done_bucket_predicate(
    t: &Task,
    show_done: bool,
    show_future: bool,
    today: &str,
    filter: &Filter,
    needle: Option<&str>,
) -> bool {
    if !show_done || !done_is_recent(t, today) {
        return false;
    }
    if !show_future && is_future_threshold(t, today) {
        return false;
    }
    passes_user_filter(t, filter, needle)
}

/// True when the task carries a `t:` value that resolves to a date strictly
/// after `today`. Malformed values, missing anchors for relative offsets,
/// and arithmetic overflow all leave the task visible — better to surface a
/// task the user might miss than to hide it because of a bad threshold.
pub fn is_future_threshold(t: &Task, today: &str) -> bool {
    let Some(raw) = t.threshold.as_deref() else {
        return false;
    };
    let Some(spec) = threshold::parse_threshold(raw) else {
        return false;
    };
    let Some(date) = threshold::resolve(&spec, t.due.as_deref(), t.created_date.as_deref()) else {
        return false;
    };
    date.format("%Y-%m-%d").to_string().as_str() > today
}

/// Sort by priority asc (None last), tie-broken by due-date asc.
fn cmp_priority(tasks: &[Task]) -> impl Fn(&usize, &usize) -> Ordering + '_ {
    |&a, &b| {
        let ta = &tasks[a];
        let tb = &tasks[b];
        let pa = priority_sort_key(ta.priority);
        let pb = priority_sort_key(tb.priority);
        pa.cmp(&pb).then_with(|| {
            ta.due
                .as_deref()
                .unwrap_or("z")
                .cmp(tb.due.as_deref().unwrap_or("z"))
        })
    }
}

pub(crate) fn priority_sort_key(priority: Option<char>) -> u16 {
    match priority {
        Some(c @ '1'..='9') => u16::from(c as u8 - b'1'),
        Some('P') => 1001,
        Some('W') => 1002,
        Some(c) if c.is_ascii_uppercase() => 10 + u16::from(c as u8 - b'A'),
        Some(_) => 200,
        None => 1000,
    }
}

/// Sort by due bucket, then priority inside that bucket, then due-date.
fn cmp_due<'a>(
    tasks: &'a [Task],
    today: &'a str,
    week_start: WeekStart,
) -> impl Fn(&usize, &usize) -> Ordering + 'a {
    move |&a, &b| {
        let ta = &tasks[a];
        let tb = &tasks[b];
        due_bucket_with_week_start(ta, today, week_start)
            .cmp(&due_bucket_with_week_start(tb, today, week_start))
            .then_with(|| priority_sort_key(ta.priority).cmp(&priority_sort_key(tb.priority)))
            .then_with(|| {
                ta.due
                    .as_deref()
                    .unwrap_or("z")
                    .cmp(tb.due.as_deref().unwrap_or("z"))
            })
    }
}

/// Order contexts the same way the filter sidebar does:
/// count descending, then name ascending. Used by both the picker and
/// the sidebar so j/k advances visibly down the list.
pub fn ordered_unique<F>(tasks: &[Task], pick: F) -> Vec<(String, usize)>
where
    F: Fn(&Task) -> &Vec<String>,
{
    use std::collections::BTreeMap;
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for t in tasks.iter().filter(|t| !t.done) {
        for v in pick(t) {
            *counts.entry(v.clone()).or_insert(0) += 1;
        }
    }
    let mut out: Vec<(String, usize)> = counts.into_iter().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

pub fn unique_values<F>(tasks: &[Task], pick: F) -> Vec<String>
where
    F: Fn(&Task) -> &Vec<String>,
{
    ordered_unique(tasks, pick)
        .into_iter()
        .map(|(n, _)| n)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_values_dedups_and_sorts() {
        let raw = "(A) 2026-05-01 a @work @health\n2026-05-01 b @work\n2026-05-01 c @health\n";
        let tasks = crate::todo::parse_file(raw);
        let contexts = unique_values(&tasks, |t| &t.contexts);
        assert_eq!(contexts, vec!["health".to_string(), "work".to_string()]);
    }

    #[test]
    fn search_never_matches_internal_modified_metadata() {
        let task =
            crate::todo::parse_line("2026-05-01 Draft report modified:2026-07-20T21:30:00.000Z")
                .expect("valid task");
        assert!(passes_user_filter(
            &task,
            &Filter::default(),
            Some("Draft report")
        ));
        assert!(!passes_user_filter(
            &task,
            &Filter::default(),
            Some("21:30")
        ));
    }

    #[test]
    fn priority_sort_orders_numbers_before_letters_and_none_last() {
        let raw = "(9) p9\nplain\n(P) pending\n(W) waiting\n(2) p2 due:2026-05-03\n(1) p1\n(A) pa\n(2) p2 earlier due:2026-05-01\n";
        let tasks = crate::todo::parse_file(raw);
        let mut idxs: Vec<usize> = (0..tasks.len()).collect();
        idxs.sort_by(cmp_priority(&tasks));
        let ordered: Vec<&str> = idxs.iter().map(|&i| tasks[i].raw.as_str()).collect();
        assert_eq!(
            ordered,
            vec![
                "(1) p1",
                "(2) p2 earlier due:2026-05-01",
                "(2) p2 due:2026-05-03",
                "(9) p9",
                "(A) pa",
                "plain",
                "(P) pending",
                "(W) waiting",
            ]
        );
    }

    #[test]
    fn due_sort_orders_priority_within_due_buckets() {
        let raw = "plain overdue due:2026-05-04\n\
                   (9) priority overdue due:2026-05-01\n\
                   plain today due:2026-05-06\n\
                   (A) priority today due:2026-05-06\n\
                   plain tomorrow due:2026-05-07\n\
                   (1) priority this week due:2026-05-08\n\
                   plain no due\n\
                   (2) priority no due\n\
                   (P) pending today due:2026-05-06\n\
                   (W) waiting today due:2026-05-06\n";
        let tasks = crate::todo::parse_file(raw);
        let mut idxs: Vec<usize> = (0..tasks.len()).collect();
        idxs.sort_by(cmp_due(&tasks, "2026-05-06", WeekStart::Sunday));
        let ordered: Vec<&str> = idxs.iter().map(|&i| tasks[i].raw.as_str()).collect();
        assert_eq!(
            ordered,
            vec![
                "(9) priority overdue due:2026-05-01",
                "plain overdue due:2026-05-04",
                "(A) priority today due:2026-05-06",
                "plain today due:2026-05-06",
                "plain tomorrow due:2026-05-07",
                "(1) priority this week due:2026-05-08",
                "(2) priority no due",
                "plain no due",
                "(P) pending today due:2026-05-06",
                "(W) waiting today due:2026-05-06",
            ]
        );
    }

    #[test]
    fn week_cutoff_respects_configured_start() {
        assert_eq!(
            get_week_cutoff_from("2026-06-18", WeekStart::Sunday),
            Some(("2026-06-20".into(), "2026-06-27".into()))
        );
        assert_eq!(
            get_week_cutoff_from("2026-06-18", WeekStart::Monday),
            Some(("2026-06-21".into(), "2026-06-28".into()))
        );
    }

    #[test]
    fn tomorrow_stays_distinct_across_a_week_boundary() {
        let task = crate::todo::parse_line("Sunday task due:2026-06-21")
            .expect("static task should parse");
        assert_eq!(
            due_bucket_with_week_start(&task, "2026-06-20", WeekStart::Sunday),
            ListDueBucket::Tomorrow
        );
        assert_eq!(
            due_bucket_with_week_start(&task, "2026-06-20", WeekStart::Monday),
            ListDueBucket::Tomorrow
        );
    }

    #[test]
    fn list_predicate_only_shows_recent_done_tasks_due_today() {
        let tasks = crate::todo::parse_file(
            "x 2026-05-06 2026-05-01 done today due:2026-05-06\n\
             x 2026-05-06 2026-05-01 done overdue due:2026-05-05\n\
             x 2026-05-06 2026-05-01 done later due:2026-05-07\n\
             x 2026-05-06 2026-05-01 done no due\n\
             x 2026-04-25 2026-04-01 old done today due:2026-05-06\n\
             pending overdue due:2026-05-05\n",
        );
        let filter = Filter::default();

        assert!(list_predicate(
            &tasks[0],
            true,
            false,
            "2026-05-06",
            &filter,
            None
        ));
        for task in &tasks[1..5] {
            assert!(!list_predicate(
                task,
                true,
                false,
                "2026-05-06",
                &filter,
                None
            ));
        }
        assert!(!list_predicate(
            &tasks[0],
            false,
            false,
            "2026-05-06",
            &filter,
            None
        ));
        assert!(list_predicate(
            &tasks[5],
            false,
            false,
            "2026-05-06",
            &filter,
            None
        ));
    }

    #[test]
    fn done_bucket_predicate_shows_recent_completed_tasks() {
        let tasks = crate::todo::parse_file(
            "x 2026-05-06 2026-05-01 done today due:2026-05-06\n\
             x 2026-05-03 2026-05-01 done no due\n\
             x 2026-04-25 2026-04-01 old done due:2026-05-06\n\
             pending due:2026-05-06\n",
        );
        let filter = Filter::default();

        assert!(done_bucket_predicate(
            &tasks[0],
            true,
            false,
            "2026-05-06",
            &filter,
            None
        ));
        assert!(done_bucket_predicate(
            &tasks[1],
            true,
            false,
            "2026-05-06",
            &filter,
            None
        ));
        assert!(!done_bucket_predicate(
            &tasks[2],
            true,
            false,
            "2026-05-06",
            &filter,
            None
        ));
        assert!(!done_bucket_predicate(
            &tasks[3],
            true,
            false,
            "2026-05-06",
            &filter,
            None
        ));
    }

    #[test]
    fn context_groups_match_expected_context_sets() {
        let tasks = crate::todo::parse_file(
            "paul @Paul\n\
             personal @Personal\n\
             tanishq @Tanishq\n\
             employee @Benjamin\n\
             mixed employee excluded @Benjamin @Paul\n\
             no context\n\
             journal @JournalClub\n\
             reading @Reading\n\
             mixed reading @Paul @Reading\n\
             lowercase journal @journalclub\n\
             lowercase reading @reading\n",
        );

        assert!(context_group_matches(&tasks[0], ContextGroup::Work));
        assert!(!context_group_matches(&tasks[1], ContextGroup::Work));
        assert!(context_group_matches(&tasks[2], ContextGroup::Work));
        assert!(context_group_matches(&tasks[3], ContextGroup::Work));
        assert!(context_group_matches(&tasks[5], ContextGroup::Work));
        assert!(!context_group_matches(&tasks[6], ContextGroup::Work));
        assert!(!context_group_matches(&tasks[7], ContextGroup::Work));
        assert!(!context_group_matches(&tasks[8], ContextGroup::Work));
        assert!(!context_group_matches(&tasks[9], ContextGroup::Work));
        assert!(!context_group_matches(&tasks[10], ContextGroup::Work));

        assert!(context_group_matches(&tasks[0], ContextGroup::PaulPersonal));
        assert!(context_group_matches(&tasks[1], ContextGroup::PaulPersonal));
        assert!(!context_group_matches(
            &tasks[2],
            ContextGroup::PaulPersonal
        ));

        assert!(context_group_matches(&tasks[3], ContextGroup::Employees));
        assert!(!context_group_matches(&tasks[4], ContextGroup::Employees));
        assert!(!context_group_matches(&tasks[5], ContextGroup::Employees));

        assert!(context_group_matches(&tasks[0], ContextGroup::CSuite));
        assert!(context_group_matches(&tasks[2], ContextGroup::CSuite));
        assert!(!context_group_matches(&tasks[3], ContextGroup::CSuite));

        assert!(context_group_matches(&tasks[5], ContextGroup::NoContext));
        assert!(!context_group_matches(&tasks[0], ContextGroup::NoContext));
    }
}
