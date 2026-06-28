//! Calendar scheduling helpers for due-dated tasks.
//!
//! This module is deliberately pure: it computes where tuxedo-owned task
//! events should land, but does not talk to Google Calendar. Private iCal
//! feeds are read-only conflict sources; creating/updating real Google events
//! needs a writable Calendar API/CalDAV layer above this planner.

use std::cmp::{max, min};

use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};

use crate::core::filter::priority_sort_key;
use crate::todo::{self, Task};

pub const DAY_START_MINUTES: u32 = 6 * 60 + 30;
pub const DAY_END_MINUTES: u32 = 22 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusyInterval {
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
}

impl BusyInterval {
    pub fn new(start: NaiveDateTime, end: NaiveDateTime) -> Option<Self> {
        (start < end).then_some(Self { start, end })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedEvent {
    pub task_index: usize,
    pub title: String,
    pub due: NaiveDate,
    pub duration_minutes: u32,
    pub start: Option<NaiveDateTime>,
    pub end: Option<NaiveDateTime>,
}

/// Plan numeric-priority task events on their `due:` date inside the 6:30
/// AM-10:00 PM PT scheduling window. Existing busy intervals and earlier planned
/// task events are treated as conflicts. If a task does not fit, it is returned
/// with no slot so callers can surface the miss instead of silently dropping it.
pub fn plan_due_tasks(tasks: &[Task], busy: &[BusyInterval]) -> Vec<PlannedEvent> {
    plan_due_tasks_inner(tasks, busy, None)
}

pub fn plan_due_tasks_after(
    tasks: &[Task],
    busy: &[BusyInterval],
    not_before: NaiveDateTime,
) -> Vec<PlannedEvent> {
    plan_due_tasks_inner(tasks, busy, Some(ceil_to_minute(not_before)))
}

fn plan_due_tasks_inner(
    tasks: &[Task],
    busy: &[BusyInterval],
    not_before: Option<NaiveDateTime>,
) -> Vec<PlannedEvent> {
    let mut due_tasks: Vec<(usize, NaiveDate)> = tasks
        .iter()
        .enumerate()
        .filter_map(|(idx, task)| {
            if task.done {
                return None;
            }
            if !has_numeric_priority(task) {
                return None;
            }
            let due = task.due.as_deref()?;
            let due = NaiveDate::parse_from_str(due, "%Y-%m-%d").ok()?;
            Some((idx, due))
        })
        .collect();

    due_tasks.sort_by(|&(ai, ad), &(bi, bd)| {
        ad.cmp(&bd)
            .then_with(|| {
                priority_sort_key(tasks[ai].priority).cmp(&priority_sort_key(tasks[bi].priority))
            })
            .then_with(|| ai.cmp(&bi))
    });

    let mut planned_busy = Vec::new();
    let mut out = Vec::with_capacity(due_tasks.len());
    for (task_index, due) in due_tasks {
        let task = &tasks[task_index];
        let duration_minutes = task.length_minutes();
        let mut day_busy = busy_for_date(due, busy);
        day_busy.extend(busy_for_date(due, &planned_busy));
        day_busy.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| a.end.cmp(&b.end)));

        let slot = find_slot(due, duration_minutes, not_before, &day_busy);
        if let Some((start, end)) = slot {
            planned_busy.push(BusyInterval { start, end });
        }

        out.push(PlannedEvent {
            task_index,
            title: todo::body_only(&task.raw),
            due,
            duration_minutes,
            start: slot.map(|(start, _)| start),
            end: slot.map(|(_, end)| end),
        });
    }
    out
}

fn has_numeric_priority(task: &Task) -> bool {
    matches!(task.priority, Some('1'..='9'))
}

fn busy_for_date(date: NaiveDate, busy: &[BusyInterval]) -> Vec<BusyInterval> {
    busy.iter()
        .filter_map(|interval| clamp_to_day(date, *interval))
        .collect()
}

fn clamp_to_day(date: NaiveDate, interval: BusyInterval) -> Option<BusyInterval> {
    let start = max(interval.start, at_minutes(date, DAY_START_MINUTES));
    let end = min(interval.end, at_minutes(date, DAY_END_MINUTES));
    BusyInterval::new(start, end)
}

fn find_slot(
    date: NaiveDate,
    duration_minutes: u32,
    not_before: Option<NaiveDateTime>,
    busy: &[BusyInterval],
) -> Option<(NaiveDateTime, NaiveDateTime)> {
    if duration_minutes == 0 {
        return None;
    }

    let duration = Duration::minutes(i64::from(duration_minutes));
    let day_start = at_minutes(date, DAY_START_MINUTES);
    let day_end = at_minutes(date, DAY_END_MINUTES);
    let min_start = min_start_for_date(date, day_start, not_before)?;
    if min_start + duration > day_end {
        return None;
    }

    let mut candidate = min_start;
    for interval in busy {
        if interval.end <= candidate {
            continue;
        }
        let candidate_end = candidate + duration;
        if candidate_end <= interval.start {
            return Some((candidate, candidate_end));
        }
        candidate = max(candidate, interval.end);
        if candidate + duration > day_end {
            return None;
        }
    }

    let end = candidate + duration;
    (end <= day_end).then_some((candidate, end))
}

fn min_start_for_date(
    date: NaiveDate,
    day_start: NaiveDateTime,
    not_before: Option<NaiveDateTime>,
) -> Option<NaiveDateTime> {
    let Some(not_before) = not_before else {
        return Some(day_start);
    };
    if date < not_before.date() {
        return None;
    }
    if date == not_before.date() {
        return Some(max(day_start, not_before));
    }
    Some(day_start)
}

fn ceil_to_minute(dt: NaiveDateTime) -> NaiveDateTime {
    let truncated = dt
        .with_second(0)
        .and_then(|dt| dt.with_nanosecond(0))
        .unwrap_or(dt);
    if truncated == dt {
        dt
    } else {
        truncated
            .checked_add_signed(Duration::minutes(1))
            .unwrap_or(dt)
    }
}

fn at_minutes(date: NaiveDate, minutes: u32) -> NaiveDateTime {
    let hour = minutes / 60;
    let minute = minutes % 60;
    match NaiveTime::from_hms_opt(hour, minute, 0) {
        Some(time) => date.and_time(time),
        None => panic!("invalid time constant"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn dt(date: &str, time: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(&format!("{date} {time}"), "%Y-%m-%d %H:%M").unwrap()
    }

    fn dt_s(date: &str, time: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(&format!("{date} {time}"), "%Y-%m-%d %H:%M:%S").unwrap()
    }

    #[test]
    fn plans_numeric_priority_due_tasks_by_priority_in_first_open_slots() {
        let tasks = todo::parse_file(
            "(2) lower due:2026-06-24 l:30m\n\
             plain due:2026-06-24 l:30m\n\
             (1) higher due:2026-06-24 l:15m\n\
             (A) letter due:2026-06-24 l:30m\n\
             (W) waiting due:2026-06-24 l:30m\n\
             no due l:1h\n",
        );
        let busy =
            [BusyInterval::new(dt("2026-06-24", "06:30"), dt("2026-06-24", "07:00")).unwrap()];

        let plan = plan_due_tasks(&tasks, &busy);

        assert_eq!(
            plan.iter().map(|p| p.task_index).collect::<Vec<_>>(),
            vec![2, 0]
        );
        assert_eq!(plan[0].duration_minutes, 15);
        assert_eq!(plan[0].start, Some(dt("2026-06-24", "07:00")));
        assert_eq!(plan[0].end, Some(dt("2026-06-24", "07:15")));
        assert_eq!(plan[1].start, Some(dt("2026-06-24", "07:15")));
    }

    #[test]
    fn missing_or_bad_length_defaults_to_thirty_minutes() {
        let tasks = todo::parse_file(
            "(1) missing due:2026-06-24\n\
             (2) bad due:2026-06-24 l:tomorrow\n",
        );

        let plan = plan_due_tasks(&tasks, &[]);

        assert_eq!(plan[0].duration_minutes, 30);
        assert_eq!(plan[1].duration_minutes, 30);
    }

    #[test]
    fn compound_length_controls_event_duration() {
        let tasks = todo::parse_file(
            "(6) lunch-yui-style roasted tomato sourdough due:2026-06-28 l:1h15m\n",
        );

        let plan = plan_due_tasks(&tasks, &[]);

        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].duration_minutes, 75);
        assert_eq!(
            plan[0].end.unwrap() - plan[0].start.unwrap(),
            Duration::minutes(75)
        );
    }

    #[test]
    fn full_day_returns_unscheduled_event() {
        let tasks = todo::parse_file("(1) cannot fit due:2026-06-24 l:1h\n");
        let busy =
            [BusyInterval::new(dt("2026-06-24", "06:30"), dt("2026-06-24", "22:00")).unwrap()];

        let plan = plan_due_tasks(&tasks, &busy);

        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].due, d("2026-06-24"));
        assert_eq!(plan[0].start, None);
        assert_eq!(plan[0].end, None);
    }

    #[test]
    fn evening_slots_are_inside_the_scheduling_window() {
        let tasks = todo::parse_file("(1) evening due:2026-06-24 l:1h\n");
        let busy =
            [BusyInterval::new(dt("2026-06-24", "06:30"), dt("2026-06-24", "18:00")).unwrap()];

        let plan = plan_due_tasks(&tasks, &busy);

        assert_eq!(plan[0].start, Some(dt("2026-06-24", "18:00")));
        assert_eq!(plan[0].end, Some(dt("2026-06-24", "19:00")));
    }

    #[test]
    fn plan_after_never_uses_past_or_partial_past_slots() {
        let tasks = todo::parse_file(
            "(1) stale due:2026-06-23 l:30m\n\
             (2) today due:2026-06-24 l:30m\n\
             (3) tomorrow due:2026-06-25 l:30m\n",
        );

        let plan = plan_due_tasks_after(&tasks, &[], dt_s("2026-06-24", "10:12:30"));

        assert_eq!(plan[0].due, d("2026-06-23"));
        assert_eq!(plan[0].start, None);
        assert_eq!(plan[0].end, None);
        assert_eq!(plan[1].start, Some(dt("2026-06-24", "10:13")));
        assert_eq!(plan[1].end, Some(dt("2026-06-24", "10:43")));
        assert_eq!(plan[2].start, Some(dt("2026-06-25", "06:30")));
        assert_eq!(plan[2].end, Some(dt("2026-06-25", "07:00")));
    }
}
