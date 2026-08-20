# tuxedo

A fast, task-first [todo.txt](https://github.com/todotxt/todo.txt) manager for
the terminal, browser, and shell. Tuxedo keeps the durable format readable,
adds literal-tab sub-tasks, and writes every change atomically.

```sh
brew install tuxedo
tuxedo ~/todo.txt
```

[![CI](https://github.com/webstonehq/tuxedo/actions/workflows/ci.yml/badge.svg)](https://github.com/webstonehq/tuxedo/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/webstonehq/tuxedo?logo=github)](https://github.com/webstonehq/tuxedo/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](#license)

![tuxedo task tree](docs/screenshots/list.svg)

## The model

Each task is still one line of plain text. A literal leading tab makes a task
a child of the nearest preceding shallower task:

```text
(A) 2026-07-18 Prepare board update @Paul due:2026-07-22
	2026-07-18 Refresh operating metrics @Paul
	2026-07-18 Tighten the product narrative @Paul
		2026-07-18 Check final numbers with finance @Paul
2026-07-18 Schedule dentist @phone
```

Only tabs at the beginning of a line are structural. Leading spaces remain
ordinary text. Tuxedo never adds hidden parent identifiers. When a task changes
on a later date, it persists a compact `modified:YYYY-MM-DD` token; same-day
changes are inferred from the creation or completion date and add no redundant
characters. That bookkeeping stays out of task rows, editing, search, clipboard
text, browser views, and the static website.

Sub-tasks behave like normal tasks: they can have priorities, contexts, dates,
recurrence, notes, and their own children. Moving a task moves its entire
subtree. A newly captured sub-task is placed after the parent's descendants
and inherits the parent's contexts when none are supplied. Deleting a parent
promotes its descendants one level so work does not disappear.

`@word` is a Context. `+word` has no special meaning and is kept as ordinary
task text.

## TUI

Run `tuxedo` for the default file or pass a file explicitly:

```sh
tuxedo
tuxedo ~/todo.txt
tuxedo ~/todo.txt ~/personal_todo.txt
tuxedo --sample
```

Passing a second file keeps tasks tagged `@Personal` in that file while the
TUI presents both files as one list. New tasks and edits are routed by their
current tag, so adding `@Personal` moves a task to the personal file and
removing it moves the task back to the primary file.

Pointer and keyboard input work at the same time. Click once to select a task.
Double-click it, or press Enter, to open the editor. Click anywhere in the text
to place the caret, type directly, and press Enter to save. Creation and
last-modified dates stay out of the typing surface and are preserved
automatically. Escape cancels.

The Add Task and Add Sub-task forms include separate Task and optional Notes
fields. Use `Tab` or the mouse to move between them. New-task forms also have
an **Already done?** checkbox for capturing work that was completed before it
was recorded; focus it with `Tab` and press `Enter`, or click it directly.
After a task is saved, Tuxedo selects it. If the active Context, Combo, or
search would hide it, Tuxedo falls back to the unfiltered task list first.

To move existing work beneath another task, select the moving task, press
`Tab`, then click its new parent anywhere in the visible list. The tasks do not
need to be adjacent. The complete subtree moves with its relative nesting
intact. Arrow keys plus Enter can choose the parent without the mouse; Escape
cancels. `Shift-Tab` moves a subtree one level outward immediately.

The essential keys are deliberately small:

| Key | Action |
| --- | --- |
| `j` / `↓`, `k` / `↑` | Select the next or previous task |
| click / double-click | Select / edit a task |
| `n` | Add a root task |
| `N` | Add a sub-task below the selected task |
| `Enter` | Edit the selected task; save a form or toggle its focused control |
| `Tab`, then click a task | Move the selected subtree under that task |
| `Shift-Tab` | Move the selected subtree one level outward |
| `x` | Complete or reopen a task |
| `P` | Toggle Pending; pending tasks group immediately above Waiting |
| `W` | Toggle Waiting |
| `dd` / `Delete` | Delete a task |
| `r` | Reschedule |
| `p` | Cycle the common letter priorities |
| `u` | Undo |
| `/` | Search task text |
| `[` / `]` | Toggle the FILTERS / selected-task detail sidebar |
| `s` | Open the LAN task workspace and QR |
| `V` | Generate, commit, and push the static tasks website |
| `:` | Open the command palette |
| `?` / `,` / `q` | Help / settings / quit |

The command palette holds less-frequent actions such as layout, theme,
calendar sync, notes, saved searches, and bulk operations.
Custom normal-mode bindings can override the defaults; see
[Keybindings](#keybindings).

The selected-task detail sidebar shows `created` and `last modified` as
separate fields. For a new task, last modified is inferred from created without
duplicating it in the file. A whole-file mtime is never presented as if it
belonged to one task.

Completing a task adds the standard `x` prefix and completion date without
moving it. The row remains in its owning `todo.txt` or `personal_todo.txt`.

The TUI starts focused on the **Paul+Personal** Combo, showing tasks tagged
`@Paul` or `@Personal`. Select the active Combo in the left sidebar to clear it
when you want the full list.

### Contexts, Combos, and search

Contexts are the only categorical task labels. The left sidebar shows each
`@context`, plus useful Combos:

- **Work**: anything without `@Personal`, `@JournalClub`, or `@Reading`
- **Paul+Personal**: `@Paul` or `@Personal`
- **Employees**: assigned contexts other than Paul, Personal, or Tanishq
- **C-Suite**: `@Paul` or `@Tanishq`
- **No Context**: tasks with no Context

Filtering never detaches a matching child from its visible ancestry. Sorting
also keeps each tree intact, using the most urgent visible task in a tree to
place the whole block.

Search is case-insensitive and matches contiguous terms in the task body.
Saved searches can be named and recalled from the command palette or sidebar.

### Browser task workspace

Press `s` while the TUI is running. Tuxedo binds a small token-gated HTTP
server on the local network and shows its URL and QR code. The browser view is
a responsive task workspace, not a separate data store. It supports:

- root-task and sub-task capture;
- Context and Combo filters plus text search;
- edit, complete, delete, indent, and outdent;
- Enter to save and Escape to cancel;
- conflict detection when the underlying file changed.

Root captures without an explicit Context default to `@Paul`. New sub-tasks
inherit their parent's Contexts unless the draft supplies another one.

The token and selected port are persisted in `config.toml` so a phone bookmark
survives restarts. Treat the URL as a secret, use it only on a trusted network,
and keep the TUI open while using it. This local server does not provide TLS or
internet exposure.

Captures from `inbox.txt` remain visible as pending until the TUI reconciles
them. This also makes a shell script, Shortcut, or cron job that appends a line
to the sibling `inbox.txt` a valid capture source.

## One-shot CLI

A recognized command runs without opening the TUI. Task numbers are 1-based
file positions. Human output restores leading tabs; JSON output provides a
numeric `depth` field.

```sh
tuxedo add "Prepare board update @Paul due:2026-07-22"
tuxedo subtask 1 "Refresh operating metrics"
tuxedo indent 4
tuxedo outdent 4
tuxedo ls @Paul
tuxedo ls "+literal text"
tuxedo do 2
tuxedo ls --json | jq .
```

Filtered lists include the needed ancestors and keep every visible tree in
structural order.

| Command | Alias | Arguments | Description |
| --- | --- | --- | --- |
| `add` | `a` | `TEXT...` | Add a root task; local date phrases are accepted |
| `subtask` | | `N TEXT...` | Add a child after task `N`'s subtree |
| `indent` | | `N` | Make task `N` and its subtree a child of its previous sibling |
| `outdent` | | `N` | Promote task `N` and its subtree one level |
| `append` | `app` | `N TEXT...` | Append text to a task |
| `prepend` | `prep` | `N TEXT...` | Prepend text to a task body |
| `replace` | | `N TEXT...` | Replace a task while preserving its depth |
| `pri` | `p` | `N PRIORITY` | Set priority `1`–`9` or `A`–`Z` |
| `depri` | `dp` | `N...` | Clear priority |
| `done` | `do`, `complete` | `N...` | Complete tasks; recurring tasks spawn successors |
| `del` | `rm` | `N [TERM]` | Delete a task, or remove one exact term; `-f` skips confirmation |
| `list` | `ls` | `[TERM...]` | Filter by `@context` and/or plain text |
| `listpri` | `lsp` | `[PRIORITY]` | List prioritized tasks with their ancestors |
| `listcon` | `lsc` | | List Contexts |
| `gcal` | | `auth\|plan\|sync` | Authorize, preview, or perform calendar sync |
| `site` | | `sync` | Generate, commit, and push the static task site |

Add `--json` to any one-shot command for machine-readable output. `-f` and
`--force` apply to destructive commands. JSON exposes `created` and `modified`
as separate fields; its `raw` field remains the clean, directly editable task
text.

### File resolution

The TUI accepts an explicit primary file and an optional second personal file.
Without a primary argument, both surfaces check `$TODO_FILE`, then
`$TODO_DIR/todo.txt`, then an existing `./todo.txt`. If none exists, the TUI
shows its create/sample prompt; a one-shot command uses the bundled sample.
Set `TODO_FILE` when scripting against a non-default file.

```sh
export TODO_DIR="$HOME/Documents/todo"
export TODO_FILE="$TODO_DIR/todo.txt"
```

Every mutation uses a temporary file plus atomic rename. If another editor or
sync tool changes the file, the TUI reloads it before accepting another
mutation.

## Task format

Tuxedo reads standard todo.txt prefixes and adds a compact set of metadata:

| Syntax | Meaning |
| --- | --- |
| leading `Tab` | One structural depth level |
| `(1)`–`(9)`, `(A)`–`(Z)` | Priority |
| `(P)`, `(W)` | Pending or waiting bucket |
| `YYYY-MM-DD` | Creation date |
| `x DONE CREATED ...` | Completed task |
| `@context` | Context |
| `due:YYYY-MM-DD` | Due date |
| `t:YYYY-MM-DD` | Hide until threshold date |
| `l:30m`, `l:1h` | Estimated length |
| `rec:1d`, `rec:1b` | Repeat after completion by calendar day or weekday (Mon-Fri) |
| `rec:+1d`, `rec:+1b` | Strict repeat anchored to the prior due date |
| `notes:"..."` | Optional inline notes, managed through the Add/Edit Task pop-up |
| `modified:YYYY-MM-DD` | Later modification date; omitted when creation/completion already implies it |

Natural-language capture runs locally. In the TUI, for example, `Pay rent
monthly on the first, show 3 days before due @home` is previewed as canonical
metadata before it is saved.

## Static task site

Press `V` in the TUI, choose **sync tasks website** from the command palette,
or run `tuxedo [TODO] site sync` to generate a display-only site under `tasks/`
in a Git repository, commit changed output, and push the current branch. Set
its destination explicitly:

```sh
export TUXEDO_TASKS_SITE_REPO="$HOME/src/my-pages"
tuxedo "$TODO_FILE" site sync
```

The export has an all-tasks page, Context and Combo pages, due buckets, and
nested task trees. `@Personal` tasks are absent from every normal page state.
The export is static, so anything intentionally embedded in it is public rather
than access-controlled. Because sync performs a git commit and push, inspect the
destination before running it.

## Configuration

Preferences live at
`${XDG_CONFIG_HOME:-$HOME/.config}/tuxedo/config.toml`. Settings changes are
saved automatically, and external edits are hot-reloaded.

```toml
theme = Muted Slate
density = compact
sort = due
show_left = true
show_right = false
show_line_num = true
show_status_bar = true
show_done = false
show_future = false
week_start = sunday
hide_keys = uid, sync
filter.weekly = weekly report
```

`density` accepts `compact`, `cozy`, or `comfortable`; `sort` accepts `due`,
`priority`, or `file`; and `week_start` accepts `sunday` or `monday`.
`share_token` and `share_port` are written when the browser workspace is first
opened. Do not publish `share_token` with shared dotfiles.

### Keybindings

Custom bindings live at
`${XDG_CONFIG_HOME:-$HOME/.config}/tuxedo/keybinds.toml`:

```toml
[normal]
begin_add = "Ctrl-n"
begin_subtask = "Alt-n"
indent_task = "Tab"
outdent_task = "Shift-Tab"
open_help = ["F1", "?"]
sync_tasks_site = "V"
```

Binding names are the accepted snake_case actions (see
[`src/action.rs`](src/action.rs)). Values may be one key, an array, or a
two-key chord. Custom bindings take precedence over built-ins.

## Themes

Built-ins are Muted Slate, Dawn, Nord, Matrix, and Terminal. Open the theme
picker from settings or the command palette. Terminal inherits the terminal's
background.

Custom `*.toml` themes belong in
`${XDG_CONFIG_HOME:-$HOME/.config}/tuxedo/themes/`. Complete examples are in
[`docs/themes`](docs/themes). A color is `#rrggbb`, `reset`, or `transparent`.
Every custom theme supplies `name` plus these color fields:

```text
bg panel border fg dim accent cursor selection statusbar status_fg
mode_fg mode_bg pri_a pri_b pri_c pri_d pri_other subtask context
due overdue today done selected matched
```

Invalid or incomplete files are skipped with a startup warning.

## Install

### Homebrew

```sh
brew install tuxedo
```

### From source

```sh
cargo install --git https://github.com/webstonehq/tuxedo
```

Or clone and build a release binary:

```sh
git clone https://github.com/webstonehq/tuxedo
cd tuxedo
cargo build --release
./target/release/tuxedo --sample
```

Tuxedo uses the Rust 2024 edition and a recent stable toolchain.

## Development

```sh
cargo fmt --check
cargo test
cargo clippy --all-targets --all-features
cargo run --example screenshots
```

Screenshot SVGs are generated by [`examples/screenshots.rs`](examples/screenshots.rs).
The demo is defined in [`docs/demo.tape`](docs/demo.tape).

## License

[MIT](LICENSE)
