# todo.txt quick guide

Each nonblank UTF-8 line is one task.

## Row formats

Open task:

```text
[TABS][PRIORITY] CREATION_DATE TASK [CONTEXTS] [OPTIONS]
```

Completed task:

```text
[TABS]x COMPLETION_DATE CREATION_DATE TASK [CONTEXTS] [OPTIONS]
```

## [TABS]

- No leading Tab: main task.
- One leading Tab: subtask.
- Two or more leading Tabs: deeper levels of subtasks.

Use literal Tab characters, not spaces.

## [PRIORITY]

Use one priority or omit it:

- `(A)` to `(Z)`: letter priority, with `(A)` highest.
- `(P)`: pending.
- `(W)`: waiting.

The priority must come before the creation date.

## CREATION_DATE

Write the date the task was created as `YYYY-MM-DD`. All tasks must have a creation date.

## COMPLETION_DATE

Completed tasks begin with lowercase `x`, followed by the completion date and original creation date:

```text
x 2026-08-23 2026-08-20 Review pathology results @Tanishq
```

Do not keep the priority on a completed task.

## TASK

Write a short, clear task name on one line. If the task name would exceed 80 characters, shorten it and move supporting details into `notes:`.

## [CONTEXTS]

Always use at least one `@name` label; this designates who is responsible for completing the task.

```text
2026-08-20 Review pathology results @Tanishq @Hassan @Paul
```

Use `@Tanishq` for tasks involving Tanishq. Context names cannot contain spaces, `+`, `@`, or `:`.

## [OPTIONS]

All options are optional. Use lowercase keys and no more than one of each option per task.

### Due date

`due:YYYY-MM-DD`

Due dates are necessary to ensure that tasks are completed in a timely manner; even if an exact due date is not decided upon it's still useful to set a due date so that the task isn't lost in the sea of tasks.

### Estimated length

You can optionally add how long you think the task will take. `l:30m`, `l:1h`, or a compound value such as `l:1h15m`.

### Machine-managed values

`uid:...`, `modified:...`, and `sync:...` may already be present. Preserve them. When duplicating a task, remove its `uid:` so the copy gets a new identity.

## Adding notes to a task

`notes:"one-line detail"`

Keep the task name action-oriented and easy to scan. Use `notes:` for background, rationale, links, requirements, or other supporting detail.

As a rule, if the task name exceeds 80 characters, shorten the name and place the remaining detail in notes:

```text
(2) 2026-08-20 Review pathology results @Tanishq due:2026-08-25 l:1h notes:"Compare both runs and record the important failure cases"
```

Notes must stay on the same physical line. Inside notes, write a quote as `\"` and a backslash as `\\`.

## Creating subtasks with Tabs

You can place subtasks underneath a relevant main task. Start each subtask with one literal Tab. Add another Tab for each deeper level:

```text
2026-08-20 Prepare benchmark @Tanishq
	2026-08-20 Check input data @Tanishq
	2026-08-20 Run evaluation @Tanishq
		2026-08-20 Inspect failed cases @Tanishq
```

## Safe editing rules

- Keep every task on one physical line.
- Use explicit ISO dates. Words such as `tomorrow` are ordinary task text.
- Preserve existing machine-managed values.
- Do not invent new `key:value` options.
- Only revise existing tasks if strictly necessary, as unnecessary changes may lead to confusion for collaborators working on todo.txt.
