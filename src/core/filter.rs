//! Pure filtering, sorting, and grouping helpers over `[Task]`.
//!
//! These take plain data (`&Task` / `&[Task]` + `Filter`/`Sort` + flags) and
//! return decisions or orderings. They hold no view state, so both the TUI's
//! `recompute_visible` (which owns the visible-index cache) and the CLI's
//! `list`/`listpri`/`listproj`/`listcon` commands reuse them.

use std::cmp::Ordering;

use chrono::{Datelike, Days, NaiveDate};

use crate::app::{Filter, Sort};
use crate::search::subseq_match_ci;
use crate::threshold;
use crate::todo::{self, Task};

/// Which canonical bucket a List-view row belongs to when the active sort is
/// `Sort::Due`. `NoDue` covers tasks with no `due:` tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ListDueBucket {
    Overdue,
    Today,
    ThisWeek,
    NextWeek,
    Later,
    NoDue,
    Waiting,
}

impl ListDueBucket {
    pub fn label(self) -> &'static str {
        match self {
            ListDueBucket::Overdue => "OVERDUE",
            ListDueBucket::Today => "TODAY",
            ListDueBucket::ThisWeek => "THIS WEEK",
            ListDueBucket::NextWeek => "NEXT WEEK",
            ListDueBucket::Later => "LATER",
            ListDueBucket::NoDue => "NO DUE DATE",
            ListDueBucket::Waiting => "WAITING",
        }
    }
}

pub fn get_week_cutoff(today: &str) -> Option<(String, String)> {
    let today = NaiveDate::parse_from_str(today, "%Y-%m-%d").ok()?;
    let weekday = today.weekday();

    let days_since_sunday = weekday.num_days_from_sunday();
    let days_til_saturday = 6 - days_since_sunday;

    let this_saturday = today.checked_add_days(Days::new(days_til_saturday as u64))?;
    let next_saturday = today.checked_add_days(Days::new((days_til_saturday + 7) as u64))?;

    Some((this_saturday.to_string(), next_saturday.to_string()))
}

/// If the date cannot be parsed we assign to Later
pub fn due_bucket(task: &Task, today: &str) -> ListDueBucket {
    if task.priority == Some('W') {
        return ListDueBucket::Waiting;
    }

    match task.due.as_deref() {
        None => ListDueBucket::NoDue,
        Some(d) => {
            let Some((this_week, next_week)) = get_week_cutoff(today) else {
                return ListDueBucket::Later;
            };

            match d.cmp(today) {
                Ordering::Less => ListDueBucket::Overdue,
                Ordering::Equal => ListDueBucket::Today,
                Ordering::Greater if d <= this_week.as_str() => ListDueBucket::ThisWeek,
                Ordering::Greater if d <= next_week.as_str() => ListDueBucket::NextWeek,
                Ordering::Greater => ListDueBucket::Later,
            }
        }
    }
}

pub fn sort_by_prefs(idxs: &mut [usize], tasks: &[Task], sort: Sort, today: &str) {
    match sort {
        Sort::Priority => idxs.sort_by(cmp_priority(tasks)),
        Sort::Due => idxs.sort_by(cmp_due(tasks, today)),
        Sort::File => { /* preserve order */ }
    }
}

/// Project / context / search predicate, shared by every view that honors
/// user filters. `needle` matches as a case-insensitive subsequence of the
/// task body — chars must appear in order, gaps allowed.
pub fn passes_user_filter(t: &Task, filter: &Filter, needle: Option<&str>) -> bool {
    if let Some(p) = &filter.project
        && !t.projects.iter().any(|x| x == p)
    {
        return false;
    }
    if let Some(c) = &filter.context
        && !t.contexts.iter().any(|x| x == c)
    {
        return false;
    }
    if let Some(needle) = needle {
        let body = todo::body_after_priority(&t.raw);
        if subseq_match_ci(body, needle).is_none() {
            return false;
        }
    }
    true
}

pub fn list_predicate(
    t: &Task,
    show_done: bool,
    show_future: bool,
    today: &str,
    filter: &Filter,
    needle: Option<&str>,
) -> bool {
    if t.done && !show_done {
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
        Some('W') => 1001,
        Some(c) if c.is_ascii_uppercase() => 10 + u16::from(c as u8 - b'A'),
        Some(_) => 200,
        None => 1000,
    }
}

/// Sort by due bucket, then priority inside that bucket, then due-date.
fn cmp_due<'a>(tasks: &'a [Task], today: &'a str) -> impl Fn(&usize, &usize) -> Ordering + 'a {
    |&a, &b| {
        let ta = &tasks[a];
        let tb = &tasks[b];
        due_bucket(ta, today)
            .cmp(&due_bucket(tb, today))
            .then_with(|| priority_sort_key(ta.priority).cmp(&priority_sort_key(tb.priority)))
            .then_with(|| {
                ta.due
                    .as_deref()
                    .unwrap_or("z")
                    .cmp(tb.due.as_deref().unwrap_or("z"))
            })
    }
}

/// Order projects/contexts the same way the filter sidebar does:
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
        let raw = "(A) 2026-05-01 a +work +health\n2026-05-01 b +work\n2026-05-01 c +health\n";
        let tasks = crate::todo::parse_file(raw);
        let projects = unique_values(&tasks, |t| &t.projects);
        assert_eq!(projects, vec!["health".to_string(), "work".to_string()]);
    }

    #[test]
    fn priority_sort_orders_numbers_before_letters_and_none_last() {
        let raw = "(9) p9\nplain\n(W) waiting\n(2) p2 due:2026-05-03\n(1) p1\n(A) pa\n(2) p2 earlier due:2026-05-01\n";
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
                   plain this week due:2026-05-07\n\
                   (1) priority this week due:2026-05-08\n\
                   plain no due\n\
                   (2) priority no due\n\
                   (W) waiting today due:2026-05-06\n";
        let tasks = crate::todo::parse_file(raw);
        let mut idxs: Vec<usize> = (0..tasks.len()).collect();
        idxs.sort_by(cmp_due(&tasks, "2026-05-06"));
        let ordered: Vec<&str> = idxs.iter().map(|&i| tasks[i].raw.as_str()).collect();
        assert_eq!(
            ordered,
            vec![
                "(9) priority overdue due:2026-05-01",
                "plain overdue due:2026-05-04",
                "(A) priority today due:2026-05-06",
                "plain today due:2026-05-06",
                "(1) priority this week due:2026-05-08",
                "plain this week due:2026-05-07",
                "(2) priority no due",
                "plain no due",
                "(W) waiting today due:2026-05-06",
            ]
        );
    }
}
