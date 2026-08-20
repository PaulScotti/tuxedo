//! GitHub Pages export for the current todo.txt.
//!
//! The export stays display-only: one HTML page for all tasks plus one page
//! per `@context`, grouped and ordered like tuxedo's due-sorted list. A small
//! browser-side pass re-buckets visible rows as calendar days pass so due-date
//! drift does not require a fresh publish. Publishing is a normal git
//! commit/push against the configured website repository.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use ratatui::style::Color;

use crate::app::{ContextGroup, Filter};
use crate::core::filter::{self, ListDueBucket};
use crate::theme::{self, Theme};
use crate::todo::{self, Task};

const DEFAULT_SITE_REPO: &str = "/Users/pscotti/Documents/GitHub/paulscotti.github.io";
const TASKS_DIR: &str = "tasks";
const SYNC_ID_FILE: &str = ".tuxedo-sync-id";
const PRIVATE_CONTEXT: &str = "Personal";
const PAUL_CONTEXT: &str = "Paul";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteSyncReport {
    pub repo: PathBuf,
    pub branch: String,
    pub contexts: usize,
    pub tasks: usize,
    pub files: usize,
    pub committed: bool,
    pub commit: Option<String>,
    pub pushed: bool,
}

#[derive(Debug, Clone)]
struct GeneratedSite {
    files: Vec<GeneratedFile>,
    contexts: usize,
    tasks: usize,
    sync_id: String,
}

#[derive(Debug, Clone)]
struct GeneratedFile {
    rel_path: PathBuf,
    body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ContextPage {
    name: String,
    slug: String,
    count: usize,
    scope: PageScope,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PageScope {
    Context(String),
    ContextGroup(ContextGroup),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VisibleRow {
    idx: usize,
    bucket: ListDueBucket,
    /// Depth after hidden/non-matching ancestors have been removed.
    depth: usize,
    /// Index of the first visible row in this intact tree block.
    tree_root: usize,
    /// Task whose urgency controls the block's due bucket and ordering.
    tree_anchor: usize,
    /// Stable file-order tiebreaker for client-side midnight regrouping.
    tree_order: usize,
}

#[derive(Debug)]
struct VisibleTree {
    root: usize,
    anchor: usize,
    bucket: ListDueBucket,
    order: usize,
    rows: Vec<(usize, usize)>,
}

pub fn sync(tasks: &[Task], today: &str, source_path: &Path) -> Result<SiteSyncReport> {
    let repo = site_repo_path();
    let generated = generate_site(tasks, today, source_path);
    let branch = git_branch(&repo)?;
    let mut report = SiteSyncReport {
        repo: repo.clone(),
        branch,
        contexts: generated.contexts,
        tasks: generated.tasks,
        files: generated.files.len(),
        committed: false,
        commit: None,
        pushed: false,
    };

    if existing_sync_id(&repo)? == Some(generated.sync_id.clone()) {
        return Ok(report);
    }

    write_generated_site(&repo, &generated)?;

    if !git_has_tasks_changes(&repo)? {
        return Ok(report);
    }

    git(&repo, &["add", TASKS_DIR])?;
    git(
        &repo,
        &["commit", "-m", "Update tuxedo tasks page", "--", TASKS_DIR],
    )?;
    let commit = git(&repo, &["rev-parse", "--short", "HEAD"])?;
    report.committed = true;
    report.commit = Some(commit.trim().to_string());
    git(
        &repo,
        &["push", "origin", &format!("HEAD:{}", report.branch)],
    )?;
    report.pushed = true;
    Ok(report)
}

fn existing_sync_id(repo: &Path) -> Result<Option<String>> {
    let path = repo.join(TASKS_DIR).join(SYNC_ID_FILE);
    match fs::read_to_string(&path) {
        Ok(body) => Ok(Some(body.trim().to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

fn site_repo_path() -> PathBuf {
    std::env::var_os("TUXEDO_TASKS_SITE_REPO")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SITE_REPO))
}

fn write_generated_site(repo: &Path, generated: &GeneratedSite) -> Result<()> {
    if !repo.join(".git").is_dir() {
        bail!("{} is not a git repository", repo.display());
    }
    let tasks_dir = repo.join(TASKS_DIR);
    if tasks_dir.exists() {
        fs::remove_dir_all(&tasks_dir)
            .with_context(|| format!("removing {}", tasks_dir.display()))?;
    }
    fs::create_dir_all(&tasks_dir).with_context(|| format!("creating {}", tasks_dir.display()))?;
    for file in &generated.files {
        let path = repo.join(&file.rel_path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        fs::write(&path, &file.body).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

fn git_has_tasks_changes(repo: &Path) -> Result<bool> {
    let status = git(repo, &["status", "--porcelain", "--", TASKS_DIR])?;
    Ok(!status.trim().is_empty())
}

fn git_branch(repo: &Path) -> Result<String> {
    let current = git(repo, &["branch", "--show-current"])?.trim().to_string();
    if !current.is_empty() {
        return Ok(current);
    }
    let default = git(
        repo,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    )
    .unwrap_or_else(|_| "origin/master".to_string());
    Ok(default
        .trim()
        .strip_prefix("origin/")
        .unwrap_or("master")
        .to_string())
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if output.status.success() {
        return String::from_utf8(output.stdout).context("git output was not utf-8");
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    Err(anyhow!(
        "git {} failed: {}{}",
        args.join(" "),
        stderr.trim(),
        if stdout.trim().is_empty() {
            String::new()
        } else {
            format!(" ({})", stdout.trim())
        }
    ))
}

fn generate_site(tasks: &[Task], today: &str, source_path: &Path) -> GeneratedSite {
    let pages = context_pages(tasks, today);
    let all = visible_rows(tasks, today, None);
    let style = stylesheet(&theme::MUTED);
    let script = site_script();
    let version = site_version(tasks, source_path, &style, script);
    let generated_at = format!("v {}", &version[..12]);
    let root_style_href = format!("style.css?v={version}");
    let child_style_href = format!("../style.css?v={version}");
    let root_home_href = format!(".?v={version}");
    let child_home_href = format!("..?v={version}");
    let mut files = Vec::new();
    files.push(GeneratedFile {
        rel_path: PathBuf::from(format!("{TASKS_DIR}/{SYNC_ID_FILE}")),
        body: format!("{version}\n"),
    });
    files.push(GeneratedFile {
        rel_path: PathBuf::from(format!("{TASKS_DIR}/style.css")),
        body: style,
    });
    files.push(GeneratedFile {
        rel_path: PathBuf::from(format!("{TASKS_DIR}/index.html")),
        body: render_page(PageProps {
            title: "Tasks",
            heading: "All Tasks",
            active_slug: None,
            style_href: &root_style_href,
            home_href: &root_home_href,
            contexts: &pages,
            context_prefix: "",
            tasks,
            rows: &all,
            personal_rows: None,
            today,
            source_path,
            generated_at: &generated_at,
            script,
        }),
    });
    for page in &pages {
        let rows = visible_rows(tasks, today, Some(&page.scope));
        let personal_rows = match &page.scope {
            PageScope::Context(name) if name.eq_ignore_ascii_case(PAUL_CONTEXT) => {
                Some(paul_personal_rows(tasks, today))
            }
            _ => None,
        };
        let heading = page_heading(page);
        let title = format!("{heading} Tasks");
        files.push(GeneratedFile {
            rel_path: PathBuf::from(format!("{TASKS_DIR}/{}/index.html", page.slug)),
            body: render_page(PageProps {
                title: &title,
                heading: &heading,
                active_slug: Some(&page.slug),
                style_href: &child_style_href,
                home_href: &child_home_href,
                contexts: &pages,
                context_prefix: "../",
                tasks,
                rows: &rows,
                personal_rows: personal_rows.as_deref(),
                today,
                source_path,
                generated_at: &generated_at,
                script,
            }),
        });
    }
    let context_count = pages
        .iter()
        .filter(|page| matches!(page.scope, PageScope::Context(_)))
        .count();
    GeneratedSite {
        contexts: context_count,
        tasks: all.len(),
        sync_id: version,
        files,
    }
}

fn context_pages(tasks: &[Task], today: &str) -> Vec<ContextPage> {
    let mut pages = Vec::new();
    let mut used = HashSet::new();

    for group in ContextGroup::public_site() {
        let scope = PageScope::ContextGroup(*group);
        let slug = unique_slug(group.slug(), &mut used);
        let count = visible_rows(tasks, today, Some(&scope)).len();
        pages.push(ContextPage {
            name: group.label().to_string(),
            slug,
            count,
            scope,
        });
    }

    let names: BTreeSet<String> = tasks
        .iter()
        .filter(|task| !task_is_private(task))
        .flat_map(|task| task.contexts.iter().cloned())
        .filter(|name| !is_private_context_name(name))
        .collect();
    for name in names {
        let scope = PageScope::Context(name.clone());
        let slug = unique_slug(&slugify(&name), &mut used);
        let count = visible_rows(tasks, today, Some(&scope)).len();
        pages.push(ContextPage {
            name,
            slug,
            count,
            scope,
        });
    }
    pages
}

fn unique_slug(base: &str, used: &mut HashSet<String>) -> String {
    let mut slug = base.to_string();
    let mut n = 2usize;
    while used.contains(&slug) {
        slug = format!("{base}-{n}");
        n += 1;
    }
    used.insert(slug.clone());
    slug
}

fn visible_rows(tasks: &[Task], today: &str, scope: Option<&PageScope>) -> Vec<VisibleRow> {
    let mut filter = Filter::default();
    match scope {
        Some(PageScope::Context(name)) => filter.context = Some(name.clone()),
        Some(PageScope::ContextGroup(group)) => filter.context_group = Some(*group),
        None => {}
    }
    visible_rows_with_filter(tasks, today, &filter, |task| !task_is_private(task))
}

fn paul_personal_rows(tasks: &[Task], today: &str) -> Vec<VisibleRow> {
    visible_rows_with_filter(tasks, today, &Filter::default(), |task| {
        task_has_context(task, PAUL_CONTEXT) || task_is_private(task)
    })
}

fn visible_rows_with_filter(
    tasks: &[Task],
    today: &str,
    filter: &Filter,
    include: impl Fn(&Task) -> bool,
) -> Vec<VisibleRow> {
    let primary: Vec<usize> = (0..tasks.len())
        .filter(|&i| {
            !tasks[i].done
                && include(&tasks[i])
                && filter::list_predicate(&tasks[i], false, false, today, filter, None)
        })
        .collect();
    let done: Vec<usize> = (0..tasks.len())
        .filter(|&i| {
            include(&tasks[i])
                && filter::done_bucket_predicate(&tasks[i], true, false, today, filter, None)
        })
        .collect();

    let mut rows = flatten_trees(build_visible_trees(tasks, &primary, today, false));
    rows.extend(flatten_trees(build_visible_trees(
        tasks, &done, today, true,
    )));
    rows
}

/// Build a visible forest without ever exposing a filtered ancestor. Each
/// surviving task attaches to its nearest surviving ancestor; when none
/// remains it becomes a root. This both closes indentation gaps on context
/// pages and prevents a private parent from leaking structural information.
fn build_visible_trees(
    tasks: &[Task],
    selected: &[usize],
    today: &str,
    done_section: bool,
) -> Vec<VisibleTree> {
    let parents = task_parents(tasks);
    let selected = selected.iter().copied().collect::<HashSet<_>>();
    let mut roots = vec![None; tasks.len()];
    let mut depths = vec![0usize; tasks.len()];
    let mut visible_parents = vec![None; tasks.len()];
    let mut trees = Vec::<VisibleTree>::new();
    let mut tree_by_root = HashMap::<usize, usize>::new();

    for idx in 0..tasks.len() {
        if !selected.contains(&idx) {
            continue;
        }
        let mut visible_parent = parents[idx];
        while visible_parent.is_some_and(|parent| !selected.contains(&parent)) {
            visible_parent = visible_parent.and_then(|parent| parents[parent]);
        }
        let (root, depth) = match visible_parent {
            Some(parent) => (
                roots[parent].expect("selected ancestor already visited"),
                depths[parent] + 1,
            ),
            None => (idx, 0),
        };
        roots[idx] = Some(root);
        depths[idx] = depth;
        visible_parents[idx] = visible_parent;
        let tree_idx = *tree_by_root.entry(root).or_insert_with(|| {
            let tree_idx = trees.len();
            trees.push(VisibleTree {
                root,
                anchor: root,
                bucket: ListDueBucket::NoDue,
                order: root,
                rows: Vec::new(),
            });
            tree_idx
        });
        trees[tree_idx].rows.push((idx, depth));
    }

    for tree in &mut trees {
        if done_section {
            tree.anchor = tree.root;
            tree.bucket = ListDueBucket::Done;
        } else {
            tree.anchor = urgent_tree_anchor(tasks, tree, today);
            tree.bucket = filter::due_bucket(&tasks[tree.anchor], today);
            sort_sibling_subtrees_by_urgency(tasks, tree, &visible_parents, &depths, today);
        }
    }

    if done_section {
        trees.sort_by(|a, b| {
            tasks[b.root]
                .done_date
                .as_deref()
                .unwrap_or("")
                .cmp(tasks[a.root].done_date.as_deref().unwrap_or(""))
                .then_with(|| a.order.cmp(&b.order))
        });
    } else {
        trees.sort_by(|a, b| {
            task_urgency_cmp(tasks, a.anchor, b.anchor, today).then_with(|| a.order.cmp(&b.order))
        });
    }
    trees
}

/// Order each set of sibling branches by the most urgent incomplete task
/// anywhere in that branch. The output remains depth-first, so parents always
/// precede their descendants and a grandchild can never become detached.
fn sort_sibling_subtrees_by_urgency(
    tasks: &[Task],
    tree: &mut VisibleTree,
    visible_parents: &[Option<usize>],
    depths: &[usize],
    today: &str,
) {
    let mut children = vec![Vec::<usize>::new(); tasks.len()];
    let mut subtree_anchor = vec![None; tasks.len()];
    for &(idx, _) in &tree.rows {
        if !tasks[idx].done {
            subtree_anchor[idx] = Some(idx);
        }
        if let Some(parent) = visible_parents[idx] {
            children[parent].push(idx);
        }
    }

    for &(idx, _) in tree.rows.iter().rev() {
        let Some(candidate) = subtree_anchor[idx] else {
            continue;
        };
        let Some(parent) = visible_parents[idx] else {
            continue;
        };
        subtree_anchor[parent] = Some(match subtree_anchor[parent] {
            Some(current) if task_urgency_cmp(tasks, current, candidate, today).is_le() => current,
            _ => candidate,
        });
    }

    for &(idx, _) in &tree.rows {
        children[idx].sort_by(|left, right| {
            let left_anchor = subtree_anchor[*left].unwrap_or(*left);
            let right_anchor = subtree_anchor[*right].unwrap_or(*right);
            task_urgency_cmp(tasks, left_anchor, right_anchor, today).then_with(|| left.cmp(right))
        });
    }

    let mut ordered = Vec::with_capacity(tree.rows.len());
    let mut pending = vec![tree.root];
    while let Some(idx) = pending.pop() {
        ordered.push((idx, depths[idx]));
        pending.extend(children[idx].iter().rev().copied());
    }
    tree.rows = ordered;
}

fn task_parents(tasks: &[Task]) -> Vec<Option<usize>> {
    let mut parents = vec![None; tasks.len()];
    let mut stack = Vec::<usize>::new();
    for (idx, task) in tasks.iter().enumerate() {
        while stack
            .last()
            .is_some_and(|parent| tasks[*parent].depth >= task.depth)
        {
            stack.pop();
        }
        if task.depth > 0 {
            parents[idx] = stack.last().copied();
        }
        stack.push(idx);
    }
    parents
}

/// The whole tree follows its most urgent visible incomplete member, using the
/// same bucket/priority/due/file-order comparison as the flat due-sorted list.
/// A fully completed tree falls back to its visible root.
fn urgent_tree_anchor(tasks: &[Task], tree: &VisibleTree, today: &str) -> usize {
    tree.rows
        .iter()
        .map(|(idx, _)| *idx)
        .filter(|idx| !tasks[*idx].done)
        .min_by(|left, right| task_urgency_cmp(tasks, *left, *right, today))
        .unwrap_or(tree.root)
}

fn task_urgency_cmp(tasks: &[Task], left: usize, right: usize, today: &str) -> std::cmp::Ordering {
    let left_task = &tasks[left];
    let right_task = &tasks[right];
    filter::due_bucket(left_task, today)
        .cmp(&filter::due_bucket(right_task, today))
        .then_with(|| {
            filter::priority_sort_key(left_task.priority)
                .cmp(&filter::priority_sort_key(right_task.priority))
        })
        .then_with(|| {
            left_task
                .due
                .as_deref()
                .unwrap_or("z")
                .cmp(right_task.due.as_deref().unwrap_or("z"))
        })
        .then_with(|| left.cmp(&right))
}

fn flatten_trees(trees: Vec<VisibleTree>) -> Vec<VisibleRow> {
    let mut rows = Vec::new();
    for tree in trees {
        rows.extend(tree.rows.into_iter().map(|(idx, depth)| VisibleRow {
            idx,
            bucket: tree.bucket,
            depth,
            tree_root: tree.root,
            tree_anchor: tree.anchor,
            tree_order: tree.order,
        }));
    }
    rows
}

fn site_version(tasks: &[Task], source_path: &Path, style: &str, script: &str) -> String {
    let mut hash = StableHash::new();
    hash.write_str("tuxedo-site-v8-reading-context");
    hash.write_str(&display_path(source_path));
    hash.write_str(style);
    hash.write_str(script);
    for task in tasks {
        hash.write_str(&task.depth.to_string());
        hash.write_str(&task.editable_raw());
    }
    hash.finish()
}

struct StableHash(u64);

impl StableHash {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write_str(&mut self, value: &str) {
        for b in value.as_bytes() {
            self.write_byte(*b);
        }
        self.write_byte(0xff);
    }

    fn write_byte(&mut self, byte: u8) {
        self.0 ^= u64::from(byte);
        self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
    }

    fn finish(self) -> String {
        format!("{:016x}", self.0)
    }
}

fn task_is_private(task: &Task) -> bool {
    task_has_context(task, PRIVATE_CONTEXT)
}

fn task_has_context(task: &Task, context: &str) -> bool {
    task.contexts
        .iter()
        .any(|name| name.eq_ignore_ascii_case(context))
}

fn is_private_context_name(name: &str) -> bool {
    name.eq_ignore_ascii_case(PRIVATE_CONTEXT)
}

fn page_heading(page: &ContextPage) -> String {
    match &page.scope {
        PageScope::Context(_) => format!("@{}", page.name),
        PageScope::ContextGroup(_) => page.name.clone(),
    }
}

struct PageProps<'a> {
    title: &'a str,
    heading: &'a str,
    active_slug: Option<&'a str>,
    style_href: &'a str,
    home_href: &'a str,
    contexts: &'a [ContextPage],
    context_prefix: &'a str,
    tasks: &'a [Task],
    rows: &'a [VisibleRow],
    personal_rows: Option<&'a [VisibleRow]>,
    today: &'a str,
    source_path: &'a Path,
    generated_at: &'a str,
    script: &'a str,
}

fn render_page(props: PageProps<'_>) -> String {
    let theme = &theme::MUTED;
    let mut out = String::new();
    let personal_reveal = props.personal_rows.is_some();
    let escaped_title = escape_html(props.title);
    let escaped_heading = escape_html(props.heading);
    let escaped_generated = escape_html(props.generated_at);
    let escaped_source = escape_html(&display_path(props.source_path));
    let robots = if personal_reveal {
        "\n  <meta name=\"robots\" content=\"noindex,nofollow\">"
    } else {
        ""
    };
    let version = if personal_reveal {
        format!(
            "<button class=\"version-toggle\" type=\"button\" aria-label=\"Site version\" aria-pressed=\"false\" data-personal-toggle>{escaped_generated}</button>"
        )
    } else {
        format!("<time>{escaped_generated}</time>")
    };
    let _ = write!(
        out,
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width,initial-scale=1">{robots}
  <meta http-equiv="Cache-Control" content="no-cache, no-store, must-revalidate">
  <meta http-equiv="Pragma" content="no-cache">
  <meta http-equiv="Expires" content="0">
  <title>{escaped_title}</title>
  <link rel="stylesheet" href="{style}">
</head>
<body>
<main class="screen">
  <header class="topbar">
    <a class="mark" href="{home}">▶▮◀</a>
    <div>
      <h1 data-page-heading>{escaped_heading}</h1>
      <p><span data-visible-count>{count}</span> visible tasks · due sorted · {escaped_source}</p>
    </div>
    {version}
  </header>
  <p class="note" data-page-note>Quick note: (A) represents top priority tasks.</p>
"#,
        style = escape_attr(props.style_href),
        home = escape_attr(props.home_href),
        count = props.rows.len()
    );
    render_context_nav(
        &mut out,
        props.contexts,
        props.active_slug,
        props.home_href,
        props.context_prefix,
    );
    render_task_list(
        &mut out,
        props.tasks,
        props.rows,
        props.today,
        theme,
        "public",
        false,
    );
    if let Some(personal_rows) = props.personal_rows {
        render_task_list(
            &mut out,
            props.tasks,
            personal_rows,
            props.today,
            theme,
            "personal",
            true,
        );
    }
    let _ = write!(out, "  <script>\n{}\n  </script>\n", props.script);
    out.push_str("</main>\n</body>\n</html>\n");
    out
}

fn render_context_nav(
    out: &mut String,
    contexts: &[ContextPage],
    active_slug: Option<&str>,
    home_href: &str,
    context_prefix: &str,
) {
    out.push_str("  <nav class=\"contexts\" aria-label=\"Task filters\">\n");
    let all_class = if active_slug.is_none() {
        "context active"
    } else {
        "context"
    };
    let _ = writeln!(
        out,
        "    <a class=\"{all_class}\" href=\"{}\">All</a>",
        escape_attr(home_href)
    );
    for context in contexts {
        let class = if active_slug == Some(context.slug.as_str()) {
            "context active"
        } else {
            "context"
        };
        let href = format!("{context_prefix}{}/", context.slug);
        let label = match &context.scope {
            PageScope::Context(_) => format!("@{}", context.name),
            PageScope::ContextGroup(_) => context.name.clone(),
        };
        let _ = writeln!(
            out,
            "    <a class=\"{class}\" href=\"{}\"><span>{}</span><b>{}</b></a>",
            escape_attr(&href),
            escape_html(&label),
            context.count
        );
    }
    out.push_str("  </nav>\n");
}

fn render_task_list(
    out: &mut String,
    tasks: &[Task],
    rows: &[VisibleRow],
    today: &str,
    theme: &Theme,
    view: &str,
    hidden: bool,
) {
    let hidden_attrs = if hidden {
        " hidden aria-hidden=\"true\""
    } else {
        ""
    };
    let _ = writeln!(
        out,
        "  <section class=\"task-list\" aria-label=\"Tasks\" data-task-view=\"{}\" data-generated-today=\"{}\"{hidden_attrs}>",
        escape_attr(view),
        escape_attr(today),
    );
    if rows.is_empty() {
        out.push_str("    <p class=\"empty\">no visible tasks</p>\n");
        out.push_str("  </section>\n");
        return;
    }

    let mut last_bucket = None;
    let mut open_tree = None;
    for (display_idx, row) in rows.iter().enumerate() {
        let Some(task) = tasks.get(row.idx) else {
            continue;
        };
        let tree = (row.tree_root, row.bucket);
        if open_tree != Some(tree) {
            if open_tree.is_some() {
                out.push_str("    </div>\n");
            }
            if last_bucket != Some(row.bucket) {
                render_bucket_header(out, row.bucket, bucket_count(rows, row.bucket), theme);
                last_bucket = Some(row.bucket);
            }
            render_tree_start(out, tasks, *row);
            open_tree = Some(tree);
        }
        render_task_row(out, task, *row, display_idx, today, theme);
    }
    if open_tree.is_some() {
        out.push_str("    </div>\n");
    }
    out.push_str("  </section>\n");
}

fn render_tree_start(out: &mut String, tasks: &[Task], row: VisibleRow) {
    let Some(anchor) = tasks.get(row.tree_anchor) else {
        return;
    };
    let row_kind = if row.bucket == ListDueBucket::Done {
        "done"
    } else {
        "primary"
    };
    let done = if anchor.done { "1" } else { "0" };
    let due = anchor.due.as_deref().unwrap_or("");
    let done_date = anchor.done_date.as_deref().unwrap_or("");
    let priority = anchor.priority.map(|c| c.to_string()).unwrap_or_default();
    let _ = writeln!(
        out,
        "    <div class=\"task-tree\" role=\"group\" data-tree-root=\"{}\" data-row-kind=\"{row_kind}\" data-bucket=\"{}\" data-due=\"{}\" data-done=\"{done}\" data-done-date=\"{}\" data-priority=\"{}\" data-order=\"{}\">",
        row.tree_root,
        bucket_id(row.bucket),
        escape_attr(due),
        escape_attr(done_date),
        escape_attr(&priority),
        row.tree_order,
    );
}

fn render_bucket_header(out: &mut String, bucket: ListDueBucket, count: usize, theme: &Theme) {
    let color = css_color(due_bucket_color(theme, bucket));
    let label = bucket.label();
    let _ = writeln!(
        out,
        "    <h2 class=\"bucket\" data-bucket=\"{}\" style=\"--bucket-color:{color}\"><span>({count})</span> {}</h2>",
        bucket_id(bucket),
        escape_html(label)
    );
}

fn render_task_row(
    out: &mut String,
    task: &Task,
    row: VisibleRow,
    display_idx: usize,
    today: &str,
    theme: &Theme,
) {
    let done_class = if task.done { " done" } else { "" };
    let glyph = if task.done { "✓" } else { " " };
    let row_kind = if row.bucket == ListDueBucket::Done {
        "done"
    } else {
        "primary"
    };
    let done = if task.done { "1" } else { "0" };
    let due = task.due.as_deref().unwrap_or("");
    let done_date = task.done_date.as_deref().unwrap_or("");
    let priority = task.priority.map(|c| c.to_string()).unwrap_or_default();
    let subtask_class = if row.depth > 0 { " subtask" } else { "" };
    let _ = write!(
        out,
        "      <article class=\"task-row{done_class}{subtask_class}\" role=\"treeitem\" aria-level=\"{}\" data-depth=\"{}\" data-row-kind=\"{row_kind}\" data-bucket=\"{}\" data-due=\"{}\" data-done=\"{done}\" data-done-date=\"{}\" data-priority=\"{}\" data-order=\"{}\"><span class=\"line-no\">{:>3}</span><span class=\"status\">{}</span>",
        row.depth + 1,
        row.depth,
        bucket_id(row.bucket),
        escape_attr(due),
        escape_attr(done_date),
        escape_attr(&priority),
        row.idx,
        display_idx + 1,
        glyph
    );
    if task.done {
        out.push_str("<span class=\"priority empty\"></span>");
    } else if let Some(priority) = task.priority {
        let color = css_color(theme.priority_color(priority));
        let _ = write!(
            out,
            "<span class=\"priority\" style=\"--priority-color:{color}\" title=\"{}\">({priority})</span>",
            escape_attr(&priority_label(priority))
        );
    } else {
        out.push_str("<span class=\"priority empty\"></span>");
    }
    out.push_str("<span class=\"body\">");
    render_tree_prefix(out, row.depth);
    render_body(out, task, today);
    out.push_str("</span></article>\n");
}

fn render_tree_prefix(out: &mut String, depth: usize) {
    if depth == 0 {
        return;
    }
    out.push_str("<span class=\"tree-prefix\" aria-hidden=\"true\">");
    for _ in 1..depth {
        out.push_str("│  ");
    }
    out.push_str("└─ ");
    out.push_str("</span>");
}

fn render_body(out: &mut String, task: &Task, today: &str) {
    let body = todo::body_after_priority(&task.raw);
    let mut first = true;
    for parsed in todo::tokens(body) {
        let token = parsed.raw;
        // Stable IDs and local modification bookkeeping add no value to the
        // public task page.
        if todo::is_internal_metadata_token(&parsed)
            || parsed
                .key_value
                .is_some_and(|metadata| metadata.key.eq_ignore_ascii_case("uid"))
        {
            continue;
        }
        if !first {
            out.push(' ');
        }
        first = false;
        let class = token_class(token, task, today);
        if class.is_empty() {
            out.push_str(&escape_html(token));
        } else {
            let _ = write!(out, "<span class=\"{class}\">{}</span>", escape_html(token));
        }
    }
}

fn token_class(token: &str, task: &Task, today: &str) -> &'static str {
    if token.starts_with('@') {
        return "context-token";
    }
    if let Some(due) = token.strip_prefix("due:") {
        if task.done {
            return "meta";
        }
        return match due.cmp(today) {
            std::cmp::Ordering::Less => "due overdue",
            std::cmp::Ordering::Equal => "due today",
            std::cmp::Ordering::Greater => "due",
        };
    }
    if token.strip_prefix("l:").is_some_and(|v| !v.is_empty()) {
        return "length";
    }
    if token.starts_with("http://") || token.starts_with("https://") {
        return "url";
    }
    if is_generic_kv(token) {
        return "meta";
    }
    ""
}

fn is_generic_kv(token: &str) -> bool {
    let Some((k, v)) = token.split_once(':') else {
        return false;
    };
    !k.is_empty()
        && !v.is_empty()
        && k.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn bucket_count(rows: &[VisibleRow], bucket: ListDueBucket) -> usize {
    rows.iter().filter(|row| row.bucket == bucket).count()
}

fn bucket_id(bucket: ListDueBucket) -> &'static str {
    match bucket {
        ListDueBucket::Overdue => "overdue",
        ListDueBucket::Today => "today",
        ListDueBucket::Tomorrow => "tomorrow",
        ListDueBucket::ThisWeek => "this-week",
        ListDueBucket::NextWeek => "next-week",
        ListDueBucket::Later => "later",
        ListDueBucket::NoDue => "no-due",
        ListDueBucket::Pending => "pending",
        ListDueBucket::Waiting => "waiting",
        ListDueBucket::Done => "done",
    }
}

fn due_bucket_color(theme: &Theme, bucket: ListDueBucket) -> Color {
    match bucket {
        ListDueBucket::Overdue => theme.overdue,
        ListDueBucket::Today => theme.today,
        ListDueBucket::Tomorrow => theme.due,
        ListDueBucket::ThisWeek | ListDueBucket::NextWeek | ListDueBucket::Later => theme.accent,
        ListDueBucket::NoDue | ListDueBucket::Pending | ListDueBucket::Waiting => theme.dim,
        ListDueBucket::Done => theme.done,
    }
}

fn priority_label(priority: char) -> String {
    match priority {
        'P' => "Pending".to_string(),
        'W' => "Waiting".to_string(),
        '1'..='9' => format!("Priority {priority}"),
        c => format!("Priority {c}"),
    }
}

fn display_path(path: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME")
        && let Ok(rel) = path.strip_prefix(&home)
    {
        return format!("~/{}", rel.display());
    }
    path.display().to_string()
}

fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let slug = out.trim_matches('-').to_string();
    if slug.is_empty() {
        "context".to_string()
    } else {
        slug
    }
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn escape_attr(s: &str) -> String {
    escape_html(s)
}

fn css_color(color: Color) -> String {
    match color {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Black => "#000000".to_string(),
        Color::White => "#ffffff".to_string(),
        Color::Gray => "#808080".to_string(),
        Color::DarkGray => "#404040".to_string(),
        Color::Red => "#ff0000".to_string(),
        Color::Green => "#00ff00".to_string(),
        Color::Blue => "#0000ff".to_string(),
        Color::Yellow => "#ffff00".to_string(),
        Color::Magenta => "#ff00ff".to_string(),
        Color::Cyan => "#00ffff".to_string(),
        _ => "#c8ccd4".to_string(),
    }
}

fn site_script() -> &'static str {
    r#"(function () {
    "use strict";

    var buckets = [
        { id: "overdue", label: "OVERDUE", color: "var(--overdue)" },
        { id: "today", label: "TODAY", color: "var(--today)" },
        { id: "tomorrow", label: "TOMORROW", color: "var(--due)" },
        { id: "this-week", label: "THIS WEEK", color: "var(--accent)" },
        { id: "next-week", label: "NEXT WEEK", color: "var(--accent)" },
        { id: "later", label: "LATER", color: "var(--accent)" },
        { id: "no-due", label: "NO DUE DATE", color: "var(--dim)" },
        { id: "pending", label: "PENDING", color: "var(--dim)" },
        { id: "waiting", label: "WAITING", color: "var(--dim)" },
        { id: "done", label: "DONE", color: "var(--done)" }
    ];
    function pad2(n) {
        return String(n).padStart(2, "0");
    }

    function isoFromDate(date) {
        return date.getFullYear() + "-" + pad2(date.getMonth() + 1) + "-" + pad2(date.getDate());
    }

    function localToday() {
        return isoFromDate(new Date());
    }

    function parseIsoDate(value) {
        var match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value || "");
        if (!match) {
            return null;
        }
        var year = Number(match[1]);
        var month = Number(match[2]) - 1;
        var day = Number(match[3]);
        var date = new Date(year, month, day);
        if (date.getFullYear() !== year || date.getMonth() !== month || date.getDate() !== day) {
            return null;
        }
        return date;
    }

    function addDays(date, days) {
        var copy = new Date(date.getFullYear(), date.getMonth(), date.getDate());
        copy.setDate(copy.getDate() + days);
        return copy;
    }

    function weekCutoffs(today) {
        var date = parseIsoDate(today);
        if (!date) {
            return { tomorrow: today, thisWeek: today, nextWeek: today };
        }
        var daysUntilSaturday = 6 - date.getDay();
        return {
            tomorrow: isoFromDate(addDays(date, 1)),
            thisWeek: isoFromDate(addDays(date, daysUntilSaturday)),
            nextWeek: isoFromDate(addDays(date, daysUntilSaturday + 7))
        };
    }

    function doneIsRecent(row, today) {
        var doneDate = row.dataset.doneDate || "";
        if (!doneDate) {
            return true;
        }
        var todayDate = parseIsoDate(today);
        var done = parseIsoDate(doneDate);
        if (!todayDate || !done) {
            return true;
        }
        return done >= addDays(todayDate, -10);
    }

    function priorityKey(value) {
        if (/^[1-9]$/.test(value || "")) {
            return value.charCodeAt(0) - "1".charCodeAt(0);
        }
        if (value === "P") {
            return 1001;
        }
        if (value === "W") {
            return 1002;
        }
        if (/^[A-Z]$/.test(value || "")) {
            return 10 + value.charCodeAt(0) - "A".charCodeAt(0);
        }
        return value ? 200 : 1000;
    }

    function bucketForTree(tree, today, cutoffs) {
        var due = tree.dataset.due || "";
        if (tree.dataset.rowKind === "done") {
            return doneIsRecent(tree, today) ? "done" : "";
        }
        if (tree.dataset.done === "1") {
            return doneIsRecent(tree, today) && due === today ? "today" : "";
        }
        if (tree.dataset.priority === "P") {
            return "pending";
        }
        if (tree.dataset.priority === "W") {
            return "waiting";
        }
        if (!due) {
            return "no-due";
        }
        if (!parseIsoDate(due)) {
            return "later";
        }
        if (due < today) {
            return "overdue";
        }
        if (due === today) {
            return "today";
        }
        if (due === cutoffs.tomorrow) {
            return "tomorrow";
        }
        if (due <= cutoffs.thisWeek) {
            return "this-week";
        }
        if (due <= cutoffs.nextWeek) {
            return "next-week";
        }
        return "later";
    }

    function updateDueClasses(row, today) {
        var due = row.dataset.due || "";
        var spans = row.querySelectorAll(".body span");
        for (var i = 0; i < spans.length; i += 1) {
            var span = spans[i];
            if (span.textContent.indexOf("due:") !== 0) {
                continue;
            }
            if (row.dataset.done === "1") {
                span.className = "meta";
            } else if (parseIsoDate(due) && due < today) {
                span.className = "due overdue";
            } else if (due === today) {
                span.className = "due today";
            } else {
                span.className = "due";
            }
        }
    }

    function clearList(list) {
        while (list.firstChild) {
            list.removeChild(list.firstChild);
        }
    }

    function makeHeader(bucket, count) {
        var header = document.createElement("h2");
        var countSpan = document.createElement("span");
        header.className = "bucket";
        header.dataset.bucket = bucket.id;
        header.style.setProperty("--bucket-color", bucket.color);
        countSpan.textContent = "(" + count + ")";
        header.appendChild(countSpan);
        header.appendChild(document.createTextNode(" " + bucket.label));
        return header;
    }

    function compareTrees(a, b) {
        var priority = priorityKey(a.dataset.priority).valueOf() - priorityKey(b.dataset.priority).valueOf();
        if (priority !== 0) {
            return priority;
        }
        var dueA = a.dataset.due || "z";
        var dueB = b.dataset.due || "z";
        if (dueA < dueB) {
            return -1;
        }
        if (dueA > dueB) {
            return 1;
        }
        return Number(a.dataset.order || 0) - Number(b.dataset.order || 0);
    }

    function bucketRank(id) {
        for (var i = 0; i < buckets.length; i += 1) {
            if (buckets[i].id === id) {
                return i;
            }
        }
        return buckets.length;
    }

    function compareTaskUrgency(a, b, today, cutoffs) {
        var bucket = bucketRank(bucketForTree(a, today, cutoffs)) -
            bucketRank(bucketForTree(b, today, cutoffs));
        if (bucket !== 0) {
            return bucket;
        }
        var priority = priorityKey(a.dataset.priority).valueOf() -
            priorityKey(b.dataset.priority).valueOf();
        if (priority !== 0) {
            return priority;
        }
        var dueA = a.dataset.due || "z";
        var dueB = b.dataset.due || "z";
        if (dueA < dueB) {
            return -1;
        }
        if (dueA > dueB) {
            return 1;
        }
        return Number(a.dataset.order || 0) - Number(b.dataset.order || 0);
    }

    function prepareActiveTree(tree, today, cutoffs) {
        if (tree.dataset.rowKind === "done") {
            return;
        }
        var rows = Array.prototype.slice.call(tree.querySelectorAll(".task-row"));
        var roots = [];
        var stack = [];
        for (var i = 0; i < rows.length; i += 1) {
            var node = {
                row: rows[i],
                depth: Number(rows[i].dataset.depth || 0),
                children: [],
                anchor: rows[i]
            };
            while (stack.length && stack[stack.length - 1].depth >= node.depth) {
                stack.pop();
            }
            if (stack.length) {
                stack[stack.length - 1].children.push(node);
            } else {
                roots.push(node);
            }
            stack.push(node);
        }

        function prepareBranch(node) {
            for (var child = 0; child < node.children.length; child += 1) {
                var candidate = prepareBranch(node.children[child]);
                if (compareTaskUrgency(candidate, node.anchor, today, cutoffs) < 0) {
                    node.anchor = candidate;
                }
            }
            node.children.sort(function (a, b) {
                return compareTaskUrgency(a.anchor, b.anchor, today, cutoffs);
            });
            return node.anchor;
        }

        var anchor = null;
        for (var root = 0; root < roots.length; root += 1) {
            var candidate = prepareBranch(roots[root]);
            if (!anchor || compareTaskUrgency(candidate, anchor, today, cutoffs) < 0) {
                anchor = candidate;
            }
        }
        if (!anchor) {
            return;
        }
        tree.dataset.due = anchor.dataset.due || "";
        tree.dataset.done = anchor.dataset.done || "0";
        tree.dataset.doneDate = anchor.dataset.doneDate || "";
        tree.dataset.priority = anchor.dataset.priority || "";

        function appendBranch(node) {
            tree.appendChild(node.row);
            for (var child = 0; child < node.children.length; child += 1) {
                appendBranch(node.children[child]);
            }
        }
        for (var orderedRoot = 0; orderedRoot < roots.length; orderedRoot += 1) {
            appendBranch(roots[orderedRoot]);
        }
    }

    function treeRowCount(tree) {
        return tree.querySelectorAll(".task-row").length;
    }

    function renumberTree(tree, line) {
        var rows = tree.querySelectorAll(".task-row");
        for (var i = 0; i < rows.length; i += 1) {
            line += 1;
            var lineNo = rows[i].querySelector(".line-no");
            if (lineNo) {
                lineNo.textContent = String(line).padStart(3, " ");
            }
        }
        return line;
    }

    function updateTreeDueClasses(tree, today) {
        var rows = tree.querySelectorAll(".task-row");
        for (var i = 0; i < rows.length; i += 1) {
            updateDueClasses(rows[i], today);
        }
    }

    function renderListForDate(list, today) {
        if (!list) {
            return;
        }
        var trees = Array.prototype.slice.call(list.querySelectorAll(".task-tree"));
        var grouped = {};
        var cutoffs = weekCutoffs(today);
        var total = 0;
        for (var i = 0; i < buckets.length; i += 1) {
            grouped[buckets[i].id] = [];
        }
        for (var j = 0; j < trees.length; j += 1) {
            var tree = trees[j];
            prepareActiveTree(tree, today, cutoffs);
            var bucket = bucketForTree(tree, today, cutoffs);
            tree.dataset.currentBucket = bucket;
            if (!bucket) {
                continue;
            }
            updateTreeDueClasses(tree, today);
            grouped[bucket].push(tree);
        }
        for (var k = 0; k < buckets.length; k += 1) {
            if (buckets[k].id !== "done") {
                grouped[buckets[k].id].sort(compareTrees);
            }
        }
        clearList(list);
        for (var b = 0; b < buckets.length; b += 1) {
            var bucketDef = buckets[b];
            var rows = grouped[bucketDef.id];
            if (!rows.length) {
                continue;
            }
            var bucketCount = rows.reduce(function (count, tree) {
                return count + treeRowCount(tree);
            }, 0);
            list.appendChild(makeHeader(bucketDef, bucketCount));
            for (var r = 0; r < rows.length; r += 1) {
                total = renumberTree(rows[r], total);
                list.appendChild(rows[r]);
            }
        }
        if (total === 0) {
            var empty = document.createElement("p");
            empty.className = "empty";
            empty.textContent = "no visible tasks";
            list.appendChild(empty);
        }
        var visibleCount = document.querySelector("[data-visible-count]");
        if (visibleCount) {
            visibleCount.textContent = String(total);
        }
    }

    function renderForDate(today) {
        renderListForDate(document.querySelector(".task-list:not([hidden])"), today);
    }

    function setHidden(list, hidden) {
        if (!list) {
            return;
        }
        list.hidden = hidden;
        list.setAttribute("aria-hidden", hidden ? "true" : "false");
    }

    function installPersonalReveal() {
        var toggle = document.querySelector("[data-personal-toggle]");
        var publicList = document.querySelector('[data-task-view="public"]');
        var personalList = document.querySelector('[data-task-view="personal"]');
        if (!toggle || !publicList || !personalList) {
            return;
        }
        var heading = document.querySelector("[data-page-heading]");
        var note = document.querySelector("[data-page-note]");
        var publicHeading = heading ? heading.textContent : "@Paul";
        var publicNote = note ? note.textContent : "";
        var publicTitle = document.title;
        var showingPersonal = false;
        var keyBuffer = "";

        function showPersonal(show) {
            showingPersonal = show;
            setHidden(publicList, show);
            setHidden(personalList, !show);
            document.body.classList.toggle("personal-visible", show);
            toggle.setAttribute("aria-pressed", show ? "true" : "false");
            if (heading) {
                heading.textContent = show ? "@Paul + @Personal" : publicHeading;
            }
            if (note) {
                note.textContent = show
                    ? "Personal tasks included. Type personal again to hide."
                    : publicNote;
            }
            document.title = show ? "@Paul + @Personal Tasks" : publicTitle;
            renderForDate(localToday());
        }

        function togglePersonal() {
            showPersonal(!showingPersonal);
        }

        document.addEventListener("keydown", function (event) {
            var target = event.target;
            var tag = target && target.tagName ? target.tagName.toLowerCase() : "";
            if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey ||
                    event.key.length !== 1 || tag === "input" || tag === "textarea" ||
                    tag === "select" || (target && target.isContentEditable)) {
                return;
            }
            keyBuffer = (keyBuffer + event.key.toLowerCase()).slice(-8);
            if (keyBuffer === "personal") {
                keyBuffer = "";
                togglePersonal();
            }
        });
        toggle.addEventListener("click", function (event) {
            if (event.detail === 2) {
                togglePersonal();
            }
        });
    }

    function scheduleNextRefresh() {
        var now = new Date();
        var next = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1, 0, 0, 5);
        var delay = Math.max(1000, next.getTime() - now.getTime());
        window.setTimeout(function () {
            renderForDate(localToday());
            scheduleNextRefresh();
        }, Math.min(delay, 2147483647));
    }

    function boot() {
        installPersonalReveal();
        renderForDate(localToday());
        scheduleNextRefresh();
    }

    window.tuxedoRefreshTasksForDate = renderForDate;
    if (document.readyState === "loading") {
        document.addEventListener("DOMContentLoaded", boot);
    } else {
        boot();
    }
}());"#
}

fn stylesheet(theme: &Theme) -> String {
    format!(
        r#":root {{
  --bg: {bg};
  --panel: {panel};
  --border: {border};
  --fg: {fg};
  --dim: {dim};
  --accent: {accent};
  --cursor: {cursor};
  --subtask: {subtask};
  --context: {context};
  --due: {due};
  --overdue: {overdue};
  --today: {today};
  --done: {done};
}}
* {{ box-sizing: border-box; }}
html, body {{ min-height: 100%; }}
body {{
  margin: 0;
  background: var(--bg);
  color: var(--fg);
  font: 15px/1.45 ui-monospace, "SF Mono", Menlo, Consolas, monospace;
}}
.screen {{
  max-width: 1120px;
  margin: 0 auto;
  padding: 22px 18px 48px;
}}
.topbar {{
  display: grid;
  grid-template-columns: auto minmax(0, 1fr) auto;
  gap: 14px;
  align-items: center;
  border-bottom: 1px solid var(--border);
  padding-bottom: 14px;
}}
.mark {{
  color: var(--accent);
  text-decoration: none;
  font-weight: 800;
  letter-spacing: 0;
}}
h1 {{
  margin: 0;
  font-size: 18px;
  letter-spacing: 0;
}}
.topbar p, .topbar time, .version-toggle {{
  margin: 3px 0 0;
  color: var(--dim);
  font-size: 12px;
}}
.version-toggle {{
  appearance: none;
  border: 0;
  padding: 0;
  background: transparent;
  font-family: inherit;
  cursor: default;
}}
.personal-visible .version-toggle {{ color: var(--context); }}
.note {{
  margin: 10px 0 0;
  color: var(--dim);
  font-size: 12px;
}}
.contexts {{
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin: 10px 0 22px;
}}
.context {{
  display: inline-flex;
  gap: 8px;
  align-items: baseline;
  border: 1px solid var(--border);
  border-radius: 6px;
  padding: 7px 10px;
  color: var(--context);
  background: var(--panel);
  text-decoration: none;
}}
.context b {{
  color: var(--dim);
  font-weight: 600;
}}
.context.active {{
  border-color: var(--accent);
  color: var(--fg);
}}
.task-list {{
  border-top: 1px solid transparent;
}}
.task-list[hidden] {{ display: none !important; }}
.bucket {{
  display: flex;
  align-items: center;
  gap: 10px;
  margin: 22px 0 8px;
  color: var(--bucket-color);
  font-size: 13px;
  letter-spacing: 0;
  font-weight: 800;
}}
.bucket::after {{
  content: "";
  height: 1px;
  flex: 1;
  background: var(--border);
}}
.bucket span {{
  color: var(--dim);
  font-weight: 500;
}}
.task-row {{
  display: flex;
  gap: 0;
  height: 27px;
  line-height: 21px;
  align-items: center;
  padding: 3px 6px;
  border-radius: 4px;
  contain: size layout paint;
  overflow: hidden;
  overflow: clip;
}}
.task-row:hover {{
  background: var(--cursor);
}}
.task-tree {{
  display: contents;
}}
.line-no, .status, .priority, .body {{
  min-height: 0;
}}
.line-no, .status, .priority {{
  height: 21px;
  line-height: 21px;
  overflow: hidden;
  white-space: nowrap;
}}
.line-no {{
  flex: 0 0 4ch;
}}
.status {{
  flex: 0 0 2ch;
}}
.priority {{
  flex: 0 0 5ch;
}}
.line-no, .status, .priority.empty, .meta {{
  color: var(--dim);
}}
.status {{
  color: var(--accent);
  font-weight: 800;
}}
.priority {{
  color: var(--priority-color);
  font-weight: 800;
}}
.body {{
  display: block;
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  overflow-wrap: normal;
  text-overflow: ellipsis;
  white-space: nowrap;
}}
.tree-prefix {{
  color: var(--subtask);
  white-space: pre;
}}
.context-token {{ color: var(--context); }}
.due {{ color: var(--due); }}
.due.overdue, .due.today {{ color: var(--overdue); font-weight: 800; }}
.length {{ color: var(--accent); font-weight: 800; }}
.url {{ color: var(--accent); text-decoration: underline; }}
.task-row.done {{
  color: var(--done);
}}
.task-row.done .body,
.task-row.done .tree-prefix,
.task-row.done .context-token,
.task-row.done .due,
.task-row.done .length,
.task-row.done .url {{
  color: var(--done);
}}
.empty {{
  color: var(--dim);
  margin: 28px 6px;
}}
@media (max-width: 720px) {{
  body {{ font-size: 14px; }}
  .screen {{ padding: 14px 10px 36px; }}
  .topbar {{
    grid-template-columns: auto minmax(0, 1fr);
  }}
  .topbar time, .version-toggle {{
    grid-column: 1 / -1;
    justify-self: start;
  }}
  .contexts {{
    overflow-x: auto;
    flex-wrap: nowrap;
    padding-bottom: 4px;
  }}
  .context {{
    white-space: nowrap;
  }}
  .task-row {{
    padding-left: 0;
    padding-right: 0;
  }}
  .line-no {{ flex-basis: 3ch; }}
}}
"#,
        bg = css_color(theme.bg),
        panel = css_color(theme.panel),
        border = css_color(theme.border),
        fg = css_color(theme.fg),
        dim = css_color(theme.dim),
        accent = css_color(theme.accent),
        cursor = css_color(theme.cursor),
        subtask = css_color(theme.subtask),
        context = css_color(theme.context),
        due = css_color(theme.due),
        overdue = css_color(theme.overdue),
        today = css_color(theme.today),
        done = css_color(theme.done),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn slugify_context_names_for_urls() {
        assert_eq!(slugify("Paul"), "paul");
        assert_eq!(slugify("Ben Smith"), "ben-smith");
        assert_eq!(slugify("@@@"), "context");
    }

    #[test]
    fn generated_site_has_context_pages_and_due_groups() {
        let tasks = todo::parse_file(
            "(1) 2026-06-01 today @Paul due:2026-06-26\n\
             tomorrow @Paul due:2026-06-27\n\
             (P) pending @Paul due:2026-06-26\n\
             (W) waiting @Tanishq\n\
             hidden t:2026-07-01 @Benjamin\n\
             x 2026-06-25 2026-06-01 finished today @Paul due:2026-06-26\n\
             x 2026-06-10 2026-06-01 old finished @Paul due:2026-06-26\n\
             employee task @Benjamin\n\
             no context task\n\
             journal task @JournalClub\n\
             reading task @Reading\n\
             mixed reading task @Paul @Reading\n\
             private @Personal due:2026-06-26\n\
             mixed private @Personal @Paul due:2026-06-26\n",
        );
        let site = generate_site(&tasks, "2026-06-26", Path::new("/tmp/todo.txt"));
        let files = site
            .files
            .iter()
            .map(|f| (f.rel_path.to_string_lossy().to_string(), f.body.as_str()))
            .collect::<Vec<_>>();
        assert!(files.iter().any(|(p, _)| p == "tasks/paul/index.html"));
        assert!(files.iter().any(|(p, _)| p == "tasks/tanishq/index.html"));
        assert!(files.iter().any(|(p, _)| p == "tasks/benjamin/index.html"));
        assert!(files.iter().any(|(p, _)| p == "tasks/reading/index.html"));
        assert!(!files.iter().any(|(p, _)| p == "tasks/paper/index.html"));
        assert!(files.iter().any(|(p, _)| p == "tasks/work/index.html"));
        assert!(files.iter().any(|(p, _)| p == "tasks/employees/index.html"));
        assert!(files.iter().any(|(p, _)| p == "tasks/c-suite/index.html"));
        assert!(
            files
                .iter()
                .any(|(p, _)| p == "tasks/no-context/index.html")
        );
        assert!(files.iter().any(|(p, _)| p == "tasks/.tuxedo-sync-id"));
        assert!(!files.iter().any(|(p, _)| p == "tasks/personal/index.html"));
        assert!(
            !files
                .iter()
                .any(|(p, _)| p == "tasks/paul-personal/index.html")
        );
        let all = files
            .iter()
            .find(|(p, _)| p == "tasks/index.html")
            .map(|(_, body)| *body)
            .unwrap();
        let style_marker = r#"href="style.css?v="#;
        let version_start = all.find(style_marker).unwrap() + style_marker.len();
        let version = &all[version_start..version_start + 16];
        assert!(version.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(all.contains(&format!(r#"href=".?v={version}">All</a>"#)));
        assert!(all.contains(&format!("<time>v {}</time>", &version[..12])));
        assert!(all.contains("Quick note: (A) represents top priority tasks."));
        assert!(all.contains("<span>Work</span>"));
        assert!(all.contains("<span>Employees</span>"));
        assert!(all.contains("<span>C-Suite</span>"));
        assert!(all.contains("<span>No Context</span>"));
        assert!(all.contains("<span>@Reading</span>"));
        assert!(!all.contains("<span>@Paper</span>"));
        assert!(!all.contains("Paul+Personal"));
        assert!(all.contains(r#"data-generated-today="2026-06-26""#));
        assert!(all.contains(r#"data-bucket="today""#));
        assert!(all.contains(r#"data-bucket="tomorrow""#));
        assert!(all.contains(r#"data-bucket="pending""#));
        assert!(all.contains(r#"data-row-kind="primary""#));
        assert!(all.contains(r#"data-due="2026-06-26""#));
        assert!(all.contains(r#"window.tuxedoRefreshTasksForDate"#));
        assert!(all.contains("scheduleNextRefresh"));
        assert!(all.contains(r#"{ id: "tomorrow", label: "TOMORROW""#));
        assert!(all.contains(r#"return "tomorrow""#));
        assert!(all.contains(r#"{ id: "pending", label: "PENDING""#));
        assert!(all.contains(r#"data-task-view="public""#));
        assert!(!all.contains(
            r#"<section class="task-list" aria-label="Tasks" data-task-view="personal""#
        ));
        assert!(!all.contains(r#"<button class="version-toggle""#));
        assert!(!all.contains("private @Personal"));
        assert!(!all.contains("mixed private"));
        let paul = files
            .iter()
            .find(|(p, _)| p == "tasks/paul/index.html")
            .map(|(_, body)| *body)
            .unwrap();
        let paul_public = task_view_markup(paul, "public");
        let paul_personal = task_view_markup(paul, "personal");
        assert!(paul.contains(r#"<meta name="robots" content="noindex,nofollow">"#));
        assert!(paul.contains("data-personal-toggle"));
        assert!(paul.contains(r#"keyBuffer === "personal""#));
        assert!(paul.contains("event.detail === 2"));
        assert!(paul_public.contains("TODAY"));
        assert!(paul_public.contains("TOMORROW"));
        assert!(paul_public.contains("DONE"));
        assert!(paul_public.contains("(1)"));
        assert!(paul_public.contains("Priority 1"));
        assert!(paul_public.contains("PENDING"));
        assert!(paul_public.contains("Pending"));
        assert!(paul_public.contains("finished today"));
        assert!(!paul_public.contains("old finished"));
        assert!(!paul_public.contains("private @Personal"));
        assert!(!paul_public.contains("mixed private"));
        assert!(paul_personal.contains(r#"hidden aria-hidden="true""#));
        assert!(paul_personal.contains("private <span class=\"context-token\">@Personal</span>"));
        assert!(paul_personal.contains("mixed private"));
        assert!(paul_personal.contains("today <span class=\"context-token\">@Paul</span>"));
        let work = files
            .iter()
            .find(|(p, _)| p == "tasks/work/index.html")
            .map(|(_, body)| *body)
            .unwrap();
        assert!(work.contains(r#"today <span class="context-token">@Paul</span>"#));
        assert!(work.contains("employee task"));
        assert!(work.contains("waiting"));
        assert!(work.contains("no context task"));
        assert!(!work.contains("journal task"));
        assert!(!work.contains("reading task"));
        assert!(!work.contains("mixed reading task"));
        assert!(!work.contains("private @Personal"));
        let employees = files
            .iter()
            .find(|(p, _)| p == "tasks/employees/index.html")
            .map(|(_, body)| *body)
            .unwrap();
        assert!(employees.contains("employee task"));
        assert!(!employees.contains("today @Paul"));
        assert!(!employees.contains("waiting @Tanishq"));
        assert!(!employees.contains("private @Personal"));
        assert!(!employees.contains(r#"<button class="version-toggle""#));
        let c_suite = files
            .iter()
            .find(|(p, _)| p == "tasks/c-suite/index.html")
            .map(|(_, body)| *body)
            .unwrap();
        assert!(c_suite.contains(r#"today <span class="context-token">@Paul</span>"#));
        assert!(c_suite.contains(r#"waiting <span class="context-token">@Tanishq</span>"#));
        assert!(!c_suite.contains("private @Personal"));
        let no_context = files
            .iter()
            .find(|(p, _)| p == "tasks/no-context/index.html")
            .map(|(_, body)| *body)
            .unwrap();
        assert!(no_context.contains("no context task"));
        let benjamin = files
            .iter()
            .find(|(p, _)| p == "tasks/benjamin/index.html")
            .map(|(_, body)| *body)
            .unwrap();
        assert!(benjamin.contains("employee task"));
    }

    #[test]
    fn personal_task_changes_update_the_hidden_paul_page_and_sync_id() {
        let tasks = todo::parse_file(
            "(A) 2026-06-01 public @Paul due:2026-06-26\n\
             private original @Personal due:2026-06-26\n",
        );
        let private_changed = todo::parse_file(
            "(A) 2026-06-01 public @Paul due:2026-06-26\n\
             private changed @Personal due:2026-07-01\n",
        );

        let first = generate_site(&tasks, "2026-06-26", Path::new("/tmp/todo.txt"));
        let second = generate_site(&tasks, "2026-06-26", Path::new("/tmp/todo.txt"));
        let third = generate_site(&private_changed, "2026-06-26", Path::new("/tmp/todo.txt"));

        assert_eq!(first.sync_id, second.sync_id);
        assert_ne!(first.sync_id, third.sync_id);
        let first_files = generated_files_for_test(&first);
        let third_files = generated_files_for_test(&third);
        assert!(!file_body(&first_files, "tasks/index.html").contains("private original"));
        assert!(!file_body(&third_files, "tasks/index.html").contains("private changed"));
        assert!(
            task_view_markup(file_body(&first_files, "tasks/paul/index.html"), "personal")
                .contains("private original")
        );
        assert!(
            task_view_markup(file_body(&third_files, "tasks/paul/index.html"), "personal")
                .contains("private changed")
        );
    }

    #[test]
    fn sync_id_ignores_date_only_due_bucket_drift() {
        let tasks = todo::parse_file(
            "(A) 2026-06-01 public @Paul due:2026-06-26\n\
             2026-06-01 future @Paul due:2026-06-27\n",
        );

        let first = generate_site(&tasks, "2026-06-26", Path::new("/tmp/todo.txt"));
        let second = generate_site(&tasks, "2026-06-27", Path::new("/tmp/todo.txt"));

        assert_eq!(first.sync_id, second.sync_id);
    }

    #[test]
    fn internal_modified_metadata_is_not_published_or_versioned() {
        let original = todo::parse_file("2026-06-01 public @Paul due:2026-06-26\n");
        let modified = todo::parse_file(
            "2026-06-01 public @Paul due:2026-06-26 modified:2026-07-20T21:30:00.000Z\n",
        );
        let first = generate_site(&original, "2026-06-26", Path::new("/tmp/todo.txt"));
        let second = generate_site(&modified, "2026-06-26", Path::new("/tmp/todo.txt"));

        assert_eq!(first.sync_id, second.sync_id);
        assert!(
            second
                .files
                .iter()
                .all(|file| !file.body.contains("modified:"))
        );
    }

    #[test]
    fn inline_notes_are_not_published_or_versioned() {
        let original = todo::parse_file("2026-06-01 public @Paul due:2026-06-26\n");
        let noted = todo::parse_file(concat!(
            r#"2026-06-01 public @Paul due:2026-06-26 notes:"private Mayo detail""#,
            "\n"
        ));
        let first = generate_site(&original, "2026-06-26", Path::new("/tmp/todo.txt"));
        let second = generate_site(&noted, "2026-06-26", Path::new("/tmp/todo.txt"));

        assert_eq!(first.sync_id, second.sync_id);
        assert!(second.files.iter().all(|file| {
            !file.body.contains("private Mayo detail") && !file.body.contains("notes:")
        }));
    }

    #[test]
    fn generated_site_keeps_tree_blocks_intact_and_uses_descendant_urgency() {
        let tasks = todo::parse_file(
            "Parent later @Paul due:2026-08-01\n\
             \tChild urgent @Paul due:2026-06-25\n\
             \t\tGrandchild @Paul\n\
             Other today @Paul due:2026-06-26\n",
        );
        let site = generate_site(&tasks, "2026-06-26", Path::new("/tmp/todo.txt"));
        let files = generated_files_for_test(&site);
        let root = file_body(&files, "tasks/index.html");

        let parent = root.find("Parent later").unwrap();
        let child = root.find("Child urgent").unwrap();
        let grandchild = root.find("Grandchild").unwrap();
        let other = root.find("Other today").unwrap();
        assert!(parent < child && child < grandchild && grandchild < other);
        let tree_start = root[..parent].rfind(r#"<div class="task-tree""#).unwrap();
        let tree_end = tree_start + root[tree_start..].find("</div>").unwrap();
        assert!(grandchild < tree_end && tree_end < other);
        assert!(root.contains(r#"class="task-tree" role="group" data-tree-root="0" data-row-kind="primary" data-bucket="overdue" data-due="2026-06-25""#));
        assert!(row_markup(root, "Parent later").contains(r#"data-depth="0""#));
        assert!(row_markup(root, "Child urgent").contains(r#"data-depth="1""#));
        assert!(row_markup(root, "Grandchild").contains(r#"data-depth="2""#));
        assert!(row_markup(root, "Child urgent").contains("└─ "));
        assert!(row_markup(root, "Grandchild").contains("│  └─ "));
        assert!(root.contains(r#"querySelectorAll(".task-tree")"#));
    }

    #[test]
    fn generated_site_orders_sibling_subtrees_by_descendant_urgency_then_priority() {
        let tasks = todo::parse_file(
            "Parent later @Paul due:2026-08-01\n\
             \tLater branch @Paul due:2026-07-03\n\
             \t\tToday grandchild @Paul due:2026-06-26\n\
             \tTomorrow low @Paul due:2026-06-27\n\
             \t(A) Tomorrow high @Paul due:2026-06-27\n\
             \tNext week @Paul due:2026-07-01\n",
        );
        let rows = visible_rows_with_filter(&tasks, "2026-06-26", &Filter::default(), |_| true);
        let indices = rows.iter().map(|row| row.idx).collect::<Vec<_>>();

        assert_eq!(indices, vec![0, 1, 2, 4, 3, 5]);
        assert!(rows.iter().all(|row| row.bucket == ListDueBucket::Today));
    }

    #[test]
    fn recent_completed_due_today_tree_renders_only_once() {
        let tasks = todo::parse_file(
            "x 2026-06-26 2026-06-01 Finished parent @Paul due:2026-06-26\n\
             \tx 2026-06-26 2026-06-01 Finished child @Paul due:2026-06-26\n",
        );
        let site = generate_site(&tasks, "2026-06-26", Path::new("/tmp/todo.txt"));
        let files = generated_files_for_test(&site);
        let root = file_body(&files, "tasks/index.html");

        assert_eq!(root.matches("Finished parent").count(), 1);
        assert_eq!(root.matches("Finished child").count(), 1);
        assert_eq!(root.matches(r#"<article class="task-row done"#).count(), 2);
        assert!(!root.contains(r#"data-row-kind="primary" data-bucket="today"#));
    }

    #[test]
    fn context_and_privacy_filtering_promote_visible_descendants() {
        let tasks = todo::parse_file(
            "Private parent @Personal\n\
             \tVisible child @Paul\n\
             \t\tVisible grandchild @Paul\n\
             \tOther child @Tanishq\n\
             Public parent @Paul\n\
             \tHidden intermediate @Tanishq\n\
             \t\tMatching grandchild @Paul\n",
        );
        let site = generate_site(&tasks, "2026-06-26", Path::new("/tmp/todo.txt"));
        let files = generated_files_for_test(&site);
        let paul = file_body(&files, "tasks/paul/index.html");
        let public = task_view_markup(paul, "public");
        let personal = task_view_markup(paul, "personal");

        assert!(!public.contains("Private parent"));
        assert!(!public.contains("Other child"));
        assert!(!public.contains("Hidden intermediate"));
        assert!(row_markup(public, "Visible child").contains(r#"data-depth="0""#));
        assert!(row_markup(public, "Visible grandchild").contains(r#"data-depth="1""#));
        assert!(row_markup(public, "Public parent").contains(r#"data-depth="0""#));
        assert!(row_markup(public, "Matching grandchild").contains(r#"data-depth="1""#));

        assert!(row_markup(personal, "Private parent").contains(r#"data-depth="0""#));
        assert!(row_markup(personal, "Visible child").contains(r#"data-depth="1""#));
        assert!(row_markup(personal, "Visible grandchild").contains(r#"data-depth="2""#));
        assert!(!personal.contains("Other child"));
        assert!(!personal.contains("Hidden intermediate"));
    }

    #[test]
    fn priority_only_descendant_can_reorder_its_tree() {
        let tasks = todo::parse_file(
            "Ordinary root @Paul\n\
             Parent @Paul\n\
             \t(A) Priority child @Paul\n",
        );
        let site = generate_site(&tasks, "2026-06-26", Path::new("/tmp/todo.txt"));
        let files = generated_files_for_test(&site);
        let root = file_body(&files, "tasks/index.html");

        let parent = root.find("Parent <span").unwrap();
        let child = root.find("Priority child").unwrap();
        let ordinary = root.find("Ordinary root").unwrap();
        assert!(parent < child && child < ordinary);
        assert!(root.contains(r#"data-tree-root="1" data-row-kind="primary" data-bucket="no-due" data-due="" data-done="0" data-done-date="" data-priority="A""#));
    }

    #[test]
    fn generated_site_has_no_legacy_plan_pages_or_markup() {
        let tasks = todo::parse_file("Task with +legacy text @Paul\n");
        let site = generate_site(&tasks, "2026-06-26", Path::new("/tmp/todo.txt"));
        let files = generated_files_for_test(&site);
        let root = file_body(&files, "tasks/index.html");

        assert!(!files.iter().any(|(path, _)| path.contains("/projects/")));
        assert!(root.contains("Task with +legacy text"));
        for (path, body) in &files {
            for legacy in [
                "project-overview",
                "public-timeline",
                "BIG PICTURE",
                "PROJECTED PATH",
                "class=\"project\"",
            ] {
                assert!(
                    !body.contains(legacy),
                    "legacy output remained in {path}: {legacy}"
                );
            }
        }
    }

    #[test]
    fn sync_id_changes_when_only_depth_changes() {
        let flat = todo::parse_file("Parent\nChild\n");
        let nested = todo::parse_file("Parent\n\tChild\n");
        let flat = generate_site(&flat, "2026-06-26", Path::new("/tmp/todo.txt"));
        let nested = generate_site(&nested, "2026-06-26", Path::new("/tmp/todo.txt"));
        assert_ne!(flat.sync_id, nested.sync_id);
    }

    fn file_body<'a>(files: &'a [(String, String)], path: &str) -> &'a str {
        files
            .iter()
            .find(|(candidate, _)| candidate == path)
            .map(|(_, body)| body.as_str())
            .unwrap()
    }

    fn row_markup<'a>(page: &'a str, needle: &str) -> &'a str {
        let needle = page.find(needle).unwrap();
        let start = page[..needle].rfind("<article").unwrap();
        let end = needle + page[needle..].find("</article>").unwrap();
        &page[start..end]
    }

    fn task_view_markup<'a>(page: &'a str, view: &str) -> &'a str {
        let marker = format!(r#"data-task-view="{view}""#);
        let marker = page.find(&marker).unwrap();
        let start = page[..marker].rfind("<section").unwrap();
        let end = start + page[start..].find("</section>").unwrap() + "</section>".len();
        &page[start..end]
    }

    fn generated_files_for_test(site: &GeneratedSite) -> Vec<(String, String)> {
        site.files
            .iter()
            .map(|f| (f.rel_path.to_string_lossy().to_string(), f.body.to_string()))
            .collect()
    }
}
