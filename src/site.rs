//! GitHub Pages export for the current todo.txt.
//!
//! The export stays display-only: one HTML page for all tasks plus one page
//! per `@context`, grouped and ordered like tuxedo's due-sorted list. A small
//! browser-side pass re-buckets visible rows as calendar days pass so due-date
//! drift does not require a fresh publish. Publishing is a normal git
//! commit/push against the configured website repository.

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{Duration, NaiveDate};
use ratatui::style::Color;

use crate::app::{ContextGroup, Filter, Sort};
use crate::core::filter::{self, ListDueBucket};
use crate::project_plan::{
    ProjectCatalog, ProposalState, PublicProjectCatalog, PublicProjectNode, PublicProjectPlan,
};
use crate::theme::{self, Theme};
use crate::todo::{self, Task};

const DEFAULT_SITE_REPO: &str = "/Users/pscotti/Documents/GitHub/paulscotti.github.io";
const TASKS_DIR: &str = "tasks";
const SYNC_ID_FILE: &str = ".tuxedo-sync-id";
const PRIVATE_CONTEXT: &str = "Personal";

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
    Project(String),
}

#[derive(Debug, Clone)]
struct ProjectPage {
    plan: PublicProjectPlan,
    slug: String,
    count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VisibleRow {
    idx: usize,
    bucket: ListDueBucket,
}

pub fn sync(tasks: &[Task], today: &str, source_path: &Path) -> Result<SiteSyncReport> {
    let repo = site_repo_path();
    let catalog = ProjectCatalog::load_or_default(source_path, tasks).with_context(|| {
        format!(
            "loading {}",
            crate::project_plan::path_for(source_path).display()
        )
    })?;
    let generated =
        generate_site_with_projects(tasks, today, source_path, &catalog.public_projection());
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

#[cfg(test)]
fn generate_site(tasks: &[Task], today: &str, source_path: &Path) -> GeneratedSite {
    generate_site_with_projects(tasks, today, source_path, &PublicProjectCatalog::default())
}

fn generate_site_with_projects(
    tasks: &[Task],
    today: &str,
    source_path: &Path,
    public: &PublicProjectCatalog,
) -> GeneratedSite {
    let pages = context_pages(tasks, today);
    let projects = project_pages(tasks, today, public);
    let all = visible_rows(tasks, today, None);
    let style = stylesheet(&theme::MUTED);
    let script = site_script();
    let version = site_version(tasks, source_path, &style, script, &projects);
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
            projects: &projects,
            project_prefix: "projects/",
            active_project: None,
            project: None,
            tasks,
            rows: &all,
            today,
            source_path,
            generated_at: &generated_at,
            script,
        }),
    });
    for page in &pages {
        let rows = visible_rows(tasks, today, Some(&page.scope));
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
                projects: &projects,
                project_prefix: "../projects/",
                active_project: None,
                project: None,
                tasks,
                rows: &rows,
                today,
                source_path,
                generated_at: &generated_at,
                script,
            }),
        });
    }
    for project in &projects {
        let rows = visible_rows(
            tasks,
            today,
            Some(&PageScope::Project(project.plan.name.clone())),
        );
        let heading = format!("+{}", project.plan.name);
        let title = format!("{} Project", project.plan.name);
        files.push(GeneratedFile {
            rel_path: PathBuf::from(format!("{TASKS_DIR}/projects/{}/index.html", project.slug)),
            body: render_page(PageProps {
                title: &title,
                heading: &heading,
                active_slug: None,
                style_href: &format!("../../style.css?v={version}"),
                home_href: &format!("../..?v={version}"),
                contexts: &pages,
                context_prefix: "../../",
                projects: &projects,
                project_prefix: "../",
                active_project: Some(&project.plan.id),
                project: Some(&project.plan),
                tasks,
                rows: &rows,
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

fn project_pages(tasks: &[Task], today: &str, public: &PublicProjectCatalog) -> Vec<ProjectPage> {
    let mut used = HashSet::new();
    public
        .projects
        .iter()
        .map(|plan| {
            let base = slugify(if plan.id.is_empty() {
                &plan.name
            } else {
                &plan.id
            });
            let slug = unique_slug(&base, &mut used);
            let scope = PageScope::Project(plan.name.clone());
            ProjectPage {
                plan: plan.clone(),
                slug,
                count: visible_rows(tasks, today, Some(&scope)).len(),
            }
        })
        .collect()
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
        Some(PageScope::Project(name)) => filter.project = Some(name.clone()),
        None => {}
    }
    let mut idxs: Vec<usize> = (0..tasks.len())
        .filter(|&i| {
            !task_is_private(&tasks[i])
                && filter::list_predicate(&tasks[i], true, false, today, &filter, None)
        })
        .collect();
    filter::sort_by_prefs(&mut idxs, tasks, Sort::Due, today);
    let mut rows: Vec<VisibleRow> = idxs
        .into_iter()
        .map(|idx| VisibleRow {
            idx,
            bucket: filter::due_bucket(&tasks[idx], today),
        })
        .collect();
    let mut done_idxs: Vec<usize> = (0..tasks.len())
        .filter(|&i| {
            !task_is_private(&tasks[i])
                && filter::done_bucket_predicate(&tasks[i], true, false, today, &filter, None)
        })
        .collect();
    done_idxs.sort_by(|&a, &b| {
        tasks[b]
            .done_date
            .as_deref()
            .unwrap_or("")
            .cmp(tasks[a].done_date.as_deref().unwrap_or(""))
            .then_with(|| a.cmp(&b))
    });
    rows.extend(done_idxs.into_iter().map(|idx| VisibleRow {
        idx,
        bucket: ListDueBucket::Done,
    }));
    rows
}

fn site_version(
    tasks: &[Task],
    source_path: &Path,
    style: &str,
    script: &str,
    projects: &[ProjectPage],
) -> String {
    let mut hash = StableHash::new();
    hash.write_str("tuxedo-site-v4");
    hash.write_str(&display_path(source_path));
    hash.write_str(style);
    hash.write_str(script);
    for task in tasks.iter().filter(|task| !task_is_private(task)) {
        hash.write_str(&task.raw);
    }
    // Hash only fields that the public renderer consumes. Evidence records,
    // source IDs, task UIDs, and private/unpublished plans never affect the
    // public tree or its sync identity.
    for page in projects {
        let project = &page.plan;
        hash.write_str(&project.id);
        hash.write_str(&project.name);
        hash.write_str(&project.goal);
        hash.write_str(project.start.as_deref().unwrap_or(""));
        hash.write_str(project.target.as_deref().unwrap_or(""));
        hash.write_str(&format!("{:?}", project.status));
        for lane in &project.lanes {
            hash.write_str(&lane.id);
            hash.write_str(&lane.name);
        }
        for node in project
            .nodes
            .iter()
            .filter(|node| node.proposal_state == ProposalState::Accepted)
        {
            hash.write_str(&node.id);
            hash.write_str(&node.title);
            hash.write_str(node.lane_id.as_deref().unwrap_or(""));
            hash.write_str(node.start.as_deref().unwrap_or(""));
            hash.write_str(node.end.as_deref().unwrap_or(""));
            hash.write_str(&format!("{:?}", node.status));
            for dependency in &node.depends_on {
                hash.write_str(dependency);
            }
        }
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
    task.contexts
        .iter()
        .any(|name| is_private_context_name(name))
}

fn is_private_context_name(name: &str) -> bool {
    name.eq_ignore_ascii_case(PRIVATE_CONTEXT)
}

fn page_heading(page: &ContextPage) -> String {
    match &page.scope {
        PageScope::Context(_) => format!("@{}", page.name),
        PageScope::ContextGroup(_) => page.name.clone(),
        PageScope::Project(_) => format!("+{}", page.name),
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
    projects: &'a [ProjectPage],
    project_prefix: &'a str,
    active_project: Option<&'a str>,
    project: Option<&'a PublicProjectPlan>,
    tasks: &'a [Task],
    rows: &'a [VisibleRow],
    today: &'a str,
    source_path: &'a Path,
    generated_at: &'a str,
    script: &'a str,
}

fn render_page(props: PageProps<'_>) -> String {
    let theme = &theme::MUTED;
    let mut out = String::new();
    let escaped_title = escape_html(props.title);
    let escaped_heading = escape_html(props.heading);
    let escaped_generated = escape_html(props.generated_at);
    let escaped_source = escape_html(&display_path(props.source_path));
    let _ = write!(
        out,
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width,initial-scale=1">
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
      <h1>{escaped_heading}</h1>
      <p><span data-visible-count>{count}</span> visible tasks · due sorted · {escaped_source}</p>
    </div>
    <time>{escaped_generated}</time>
  </header>
  <p class="note">Quick note: (A) represents top priority tasks.</p>
"#,
        style = escape_attr(props.style_href),
        home = escape_attr(props.home_href),
        count = props.rows.len()
    );
    render_project_nav(
        &mut out,
        props.projects,
        props.active_project,
        props.project_prefix,
    );
    render_context_nav(
        &mut out,
        props.contexts,
        props.active_slug,
        props.home_href,
        props.context_prefix,
    );
    if let Some(project) = props.project {
        render_project_overview(&mut out, project, props.today);
    }
    render_task_list(&mut out, props.tasks, props.rows, props.today, theme);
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
            PageScope::Project(_) => format!("+{}", context.name),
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

fn render_project_nav(
    out: &mut String,
    projects: &[ProjectPage],
    active_project: Option<&str>,
    project_prefix: &str,
) {
    if projects.is_empty() {
        return;
    }
    out.push_str("  <nav class=\"projects\" aria-label=\"Projects\">\n");
    out.push_str("    <span class=\"nav-label\">PROJECTS</span>\n");
    for project in projects {
        let class = if active_project == Some(project.plan.id.as_str()) {
            "project-link active"
        } else {
            "project-link"
        };
        let _ = writeln!(
            out,
            "    <a class=\"{class}\" href=\"{}{}\"><span>+{}</span><b>{}</b></a>",
            escape_attr(project_prefix),
            escape_attr(&format!("{}/", project.slug)),
            escape_html(&project.plan.name),
            project.count,
        );
    }
    out.push_str("  </nav>\n");
}

fn render_project_overview(out: &mut String, project: &PublicProjectPlan, today: &str) {
    let status = format!("{:?}", project.status).to_ascii_uppercase();
    let goal = if project.goal.trim().is_empty() {
        "Goal not yet written."
    } else {
        project.goal.trim()
    };
    let start = project.start.as_deref().unwrap_or("not set");
    let target = project.target.as_deref().unwrap_or("not set");
    let _ = writeln!(
        out,
        r#"  <section class="project-overview" aria-labelledby="big-picture-heading">
    <div class="project-state"><span>{}</span><span>PUBLIC PLAN</span></div>
    <p class="project-eyebrow" id="big-picture-heading">BIG PICTURE</p>
    <p class="project-goal">{}</p>
    <div class="project-horizon"><span>START <b>{}</b></span><span>TARGET <b>{}</b></span></div>"#,
        escape_html(&status),
        escape_html(goal),
        escape_html(start),
        escape_html(target),
    );
    render_public_timeline(out, project, today);
    out.push_str("  </section>\n");
}

fn render_public_timeline(out: &mut String, project: &PublicProjectPlan, today: &str) {
    let nodes = project
        .nodes
        .iter()
        .filter(|node| node.proposal_state == ProposalState::Accepted)
        .collect::<Vec<_>>();
    let (start, end) = public_timeline_bounds(project, &nodes, today);
    let total_days = (end - start).num_days().max(1) as f64;
    let mut lanes = project
        .lanes
        .iter()
        .map(|lane| (lane.id.as_str(), lane.name.as_str()))
        .collect::<Vec<_>>();
    if lanes.is_empty()
        || nodes.iter().any(|node| {
            node.lane_id
                .as_deref()
                .is_none_or(|id| !lanes.iter().any(|lane| lane.0 == id))
        })
    {
        lanes.push(("__plan", "Plan"));
    }
    let height = 44 + lanes.len().max(1) * 74;
    let _ = writeln!(
        out,
        "    <div class=\"public-timeline-heading\"><div><span>PROJECTED PATH</span><h2>Timeline</h2></div><p><i></i>dotted lines show dependencies</p></div>"
    );
    let _ = writeln!(
        out,
        "    <div class=\"public-timeline-scroll\" tabindex=\"0\" aria-label=\"Scrollable project timeline\"><div class=\"public-timeline\" data-start=\"{}\" data-end=\"{}\" style=\"height:{height}px\">",
        start.format("%Y-%m-%d"),
        end.format("%Y-%m-%d"),
    );
    out.push_str("      <div class=\"public-timeline-axis\">\n");
    let tick_every = if total_days > 140.0 {
        28
    } else if total_days > 70.0 {
        14
    } else {
        7
    };
    let mut tick = start;
    while tick <= end {
        let left = (tick - start).num_days() as f64 / total_days;
        let _ = writeln!(
            out,
            "        <span style=\"--tick-left:{left:.5}\">{}</span>",
            tick.format("%b %-d")
        );
        tick += Duration::days(tick_every);
    }
    out.push_str(
        "      </div>\n      <svg class=\"public-timeline-edges\" aria-hidden=\"true\"></svg>\n",
    );
    for (lane_index, (lane_id, lane_name)) in lanes.iter().enumerate() {
        let top = 44 + lane_index * 74;
        let _ = writeln!(
            out,
            "      <div class=\"public-timeline-lane\" style=\"top:{top}px\"><span>{}</span></div>",
            escape_html(lane_name)
        );
        for node in nodes.iter().filter(|node| {
            node.lane_id
                .as_deref()
                .map(|id| id == *lane_id)
                .unwrap_or(*lane_id == "__plan")
                || (*lane_id == "__plan"
                    && node
                        .lane_id
                        .as_deref()
                        .is_some_and(|id| !lanes.iter().any(|lane| lane.0 == id)))
        }) {
            render_public_node(out, node, start, total_days, top);
        }
    }
    if nodes.is_empty() {
        out.push_str("      <p class=\"public-timeline-empty\">No approved sub-tasks yet.</p>\n");
    }
    out.push_str("    </div></div>\n");
}

fn render_public_node(
    out: &mut String,
    node: &PublicProjectNode,
    timeline_start: NaiveDate,
    total_days: f64,
    lane_top: usize,
) {
    let start = parse_site_date(node.start.as_deref()).unwrap_or(timeline_start);
    let end = parse_site_date(node.end.as_deref()).unwrap_or(start);
    let left = (start - timeline_start).num_days().max(0) as f64 / total_days;
    let span = ((end - start).num_days() + 1).max(1) as f64 / total_days;
    let date = node
        .start
        .as_deref()
        .map(|value| value.to_string())
        .unwrap_or_else(|| "date not set".to_string());
    let dependencies = node
        .depends_on
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    let status = format!("{:?}", node.status).to_ascii_lowercase();
    let top = lane_top + 18;
    let _ = writeln!(
        out,
        "      <article class=\"public-timeline-node\" data-node-id=\"{}\" data-depends=\"{}\" data-status=\"{}\" style=\"--node-left:{left:.5};--node-span:{span:.5};top:{top}px\"><strong>{}</strong><small>{}</small></article>",
        escape_attr(&node.id),
        escape_attr(&dependencies),
        escape_attr(&status),
        escape_html(&node.title),
        escape_html(&date),
    );
}

fn public_timeline_bounds(
    project: &PublicProjectPlan,
    nodes: &[&PublicProjectNode],
    today: &str,
) -> (NaiveDate, NaiveDate) {
    let fallback = parse_site_date(Some(today)).unwrap_or(NaiveDate::MIN);
    let mut dates = Vec::new();
    for value in [project.start.as_deref(), project.target.as_deref()] {
        if let Some(date) = parse_site_date(value) {
            dates.push(date);
        }
    }
    for node in nodes {
        for value in [node.start.as_deref(), node.end.as_deref()] {
            if let Some(date) = parse_site_date(value) {
                dates.push(date);
            }
        }
    }
    let mut start = dates.iter().copied().min().unwrap_or(fallback);
    let mut end = dates
        .iter()
        .copied()
        .max()
        .unwrap_or_else(|| fallback + Duration::days(35));
    start -= Duration::days(7);
    end += Duration::days(10);
    if end - start < Duration::days(35) {
        end = start + Duration::days(35);
    }
    (start, end)
}

fn parse_site_date(value: Option<&str>) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(value?, "%Y-%m-%d").ok()
}

fn render_task_list(
    out: &mut String,
    tasks: &[Task],
    rows: &[VisibleRow],
    today: &str,
    theme: &Theme,
) {
    let _ = writeln!(
        out,
        "  <section class=\"task-list\" aria-label=\"Tasks\" data-generated-today=\"{}\">",
        escape_attr(today)
    );
    if rows.is_empty() {
        out.push_str("    <p class=\"empty\">no visible tasks</p>\n");
        out.push_str("  </section>\n");
        return;
    }

    let mut last_bucket = None;
    for (display_idx, row) in rows.iter().enumerate() {
        let Some(task) = tasks.get(row.idx) else {
            continue;
        };
        if last_bucket != Some(row.bucket) {
            render_bucket_header(out, row.bucket, bucket_count(rows, row.bucket), theme);
            last_bucket = Some(row.bucket);
        }
        render_task_row(out, task, *row, display_idx, today, theme);
    }
    out.push_str("  </section>\n");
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
    let _ = write!(
        out,
        "    <article class=\"task-row{done_class}\" data-row-kind=\"{row_kind}\" data-bucket=\"{}\" data-due=\"{}\" data-done=\"{done}\" data-done-date=\"{}\" data-priority=\"{}\" data-order=\"{display_idx}\"><span class=\"line-no\">{:>3}</span><span class=\"status\">{}</span>",
        bucket_id(row.bucket),
        escape_attr(due),
        escape_attr(done_date),
        escape_attr(&priority),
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
    render_body(out, task, today);
    out.push_str("</span></article>\n");
}

fn render_body(out: &mut String, task: &Task, today: &str) {
    let body = todo::body_after_priority(&task.raw);
    let mut first = true;
    for parsed in todo::tokens(body) {
        let token = parsed.raw;
        // Stable IDs are an internal join key for local integrations and the
        // project sidecar; they add no value to the public task page.
        if parsed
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
    if token.starts_with('+') {
        return "project";
    }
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
        { id: "this-week", label: "THIS WEEK", color: "var(--accent)" },
        { id: "next-week", label: "NEXT WEEK", color: "var(--accent)" },
        { id: "later", label: "LATER", color: "var(--accent)" },
        { id: "no-due", label: "NO DUE DATE", color: "var(--dim)" },
        { id: "pending", label: "PENDING", color: "var(--dim)" },
        { id: "waiting", label: "WAITING", color: "var(--dim)" },
        { id: "done", label: "DONE", color: "var(--done)" }
    ];
    var cachedRows = null;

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
            return { thisWeek: today, nextWeek: today };
        }
        var daysUntilSaturday = 6 - date.getDay();
        return {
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

    function bucketForRow(row, today, cutoffs) {
        var due = row.dataset.due || "";
        if (row.dataset.rowKind === "done") {
            return doneIsRecent(row, today) ? "done" : "";
        }
        if (row.dataset.done === "1") {
            return doneIsRecent(row, today) && due === today ? "today" : "";
        }
        if (row.dataset.priority === "P") {
            return "pending";
        }
        if (row.dataset.priority === "W") {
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

    function compareRows(a, b) {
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

    function renumber(row, line) {
        var lineNo = row.querySelector(".line-no");
        if (lineNo) {
            lineNo.textContent = String(line).padStart(3, " ");
        }
    }

    function renderForDate(today) {
        var list = document.querySelector(".task-list");
        if (!list) {
            return;
        }
        if (!cachedRows) {
            cachedRows = Array.prototype.slice.call(list.querySelectorAll(".task-row"));
        }
        var grouped = {};
        var cutoffs = weekCutoffs(today);
        var total = 0;
        for (var i = 0; i < buckets.length; i += 1) {
            grouped[buckets[i].id] = [];
        }
        for (var j = 0; j < cachedRows.length; j += 1) {
            var row = cachedRows[j];
            var bucket = bucketForRow(row, today, cutoffs);
            row.dataset.currentBucket = bucket;
            if (!bucket) {
                continue;
            }
            updateDueClasses(row, today);
            grouped[bucket].push(row);
        }
        for (var k = 0; k < buckets.length; k += 1) {
            if (buckets[k].id !== "done") {
                grouped[buckets[k].id].sort(compareRows);
            }
        }
        clearList(list);
        for (var b = 0; b < buckets.length; b += 1) {
            var bucketDef = buckets[b];
            var rows = grouped[bucketDef.id];
            if (!rows.length) {
                continue;
            }
            list.appendChild(makeHeader(bucketDef, rows.length));
            for (var r = 0; r < rows.length; r += 1) {
                total += 1;
                renumber(rows[r], total);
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

    function scheduleNextRefresh() {
        var now = new Date();
        var next = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1, 0, 0, 5);
        var delay = Math.max(1000, next.getTime() - now.getTime());
        window.setTimeout(function () {
            renderForDate(localToday());
            scheduleNextRefresh();
        }, Math.min(delay, 2147483647));
    }

    function drawProjectTimelines() {
        var timelines = document.querySelectorAll(".public-timeline");
        for (var i = 0; i < timelines.length; i += 1) {
            var timeline = timelines[i];
            var svg = timeline.querySelector(".public-timeline-edges");
            if (!svg) {
                continue;
            }
            while (svg.firstChild) {
                svg.removeChild(svg.firstChild);
            }
            svg.setAttribute("viewBox", "0 0 " + timeline.offsetWidth + " " + timeline.offsetHeight);
            var nodes = timeline.querySelectorAll(".public-timeline-node");
            var byId = {};
            for (var n = 0; n < nodes.length; n += 1) {
                byId[nodes[n].dataset.nodeId] = nodes[n];
            }
            for (var t = 0; t < nodes.length; t += 1) {
                var target = nodes[t];
                var dependencies = (target.dataset.depends || "").split(/\s+/).filter(Boolean);
                for (var d = 0; d < dependencies.length; d += 1) {
                    var source = byId[dependencies[d]];
                    if (!source) {
                        continue;
                    }
                    var x1 = source.offsetLeft + source.offsetWidth;
                    var y1 = source.offsetTop + source.offsetHeight / 2;
                    var x2 = target.offsetLeft;
                    var y2 = target.offsetTop + target.offsetHeight / 2;
                    var bend = x1 + Math.max(18, (x2 - x1) / 2);
                    var path = document.createElementNS("http://www.w3.org/2000/svg", "path");
                    path.setAttribute("d", "M " + x1 + " " + y1 + " C " + bend + " " + y1 + ", " + bend + " " + y2 + ", " + x2 + " " + y2);
                    svg.appendChild(path);
                }
            }
        }
    }

    function boot() {
        renderForDate(localToday());
        drawProjectTimelines();
        scheduleNextRefresh();
    }

    window.tuxedoRefreshTasksForDate = renderForDate;
    window.addEventListener("resize", drawProjectTimelines);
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
  --project: {project};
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
.topbar p, .topbar time {{
  margin: 3px 0 0;
  color: var(--dim);
  font-size: 12px;
}}
.note {{
  margin: 10px 0 0;
  color: var(--dim);
  font-size: 12px;
}}
.projects {{
  display: flex;
  gap: 8px;
  align-items: center;
  overflow-x: auto;
  margin: 18px 0 10px;
  padding-bottom: 3px;
}}
.nav-label {{
  flex: 0 0 auto;
  color: var(--dim);
  font-size: 10px;
  font-weight: 800;
  letter-spacing: .12em;
  margin-right: 2px;
}}
.project-link {{
  display: inline-flex;
  flex: 0 0 auto;
  gap: 8px;
  align-items: baseline;
  border: 1px solid var(--border);
  border-radius: 999px;
  padding: 6px 10px;
  color: var(--project);
  background: var(--panel);
  text-decoration: none;
}}
.project-link b {{ color: var(--dim); font-size: 11px; }}
.project-link.active {{
  border-color: var(--project);
  color: var(--fg);
  box-shadow: 0 0 0 1px color-mix(in srgb, var(--project) 15%, transparent);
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
.project-overview {{
  margin: 12px 0 30px;
  padding: 22px;
  border: 1px solid var(--border);
  border-radius: 12px;
  background:
    radial-gradient(circle at 80% -60%, color-mix(in srgb, var(--project) 16%, transparent), transparent 52%),
    var(--panel);
}}
.project-state {{ display: flex; gap: 8px; margin-bottom: 22px; }}
.project-state span {{
  border: 1px solid var(--border);
  border-radius: 999px;
  padding: 3px 8px;
  color: var(--dim);
  font-size: 9px;
  font-weight: 800;
  letter-spacing: .12em;
}}
.project-state span:last-child {{ color: var(--project); border-color: var(--project); }}
.project-eyebrow {{ margin: 0 0 7px; color: var(--dim); font-size: 10px; font-weight: 800; letter-spacing: .14em; }}
.project-goal {{
  max-width: 900px;
  margin: 0;
  color: var(--fg);
  font: 500 clamp(18px, 2.2vw, 27px)/1.42 ui-sans-serif, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  letter-spacing: -.016em;
}}
.project-horizon {{ display: flex; gap: 22px; margin-top: 15px; color: var(--dim); font-size: 10px; font-weight: 700; }}
.project-horizon b {{ color: var(--fg); font-weight: 700; }}
.public-timeline-heading {{ display: flex; justify-content: space-between; align-items: end; gap: 18px; margin: 30px 0 10px; }}
.public-timeline-heading span {{ color: var(--dim); font-size: 10px; font-weight: 800; letter-spacing: .13em; }}
.public-timeline-heading h2 {{ margin: 2px 0 0; font-size: 15px; }}
.public-timeline-heading p {{ margin: 0; color: var(--dim); font-size: 10px; }}
.public-timeline-heading i {{ display: inline-block; width: 24px; border-top: 2px dotted var(--project); margin-right: 6px; vertical-align: middle; }}
.public-timeline-scroll {{ overflow-x: auto; border: 1px solid var(--border); border-radius: 9px; background: color-mix(in srgb, var(--bg) 82%, var(--panel)); }}
.public-timeline {{ position: relative; min-width: 760px; isolation: isolate; }}
.public-timeline::before {{
  content: "";
  position: absolute;
  z-index: -2;
  left: 132px;
  right: 0;
  top: 44px;
  bottom: 0;
  background: repeating-linear-gradient(to right, transparent 0, transparent 75px, color-mix(in srgb, var(--border) 75%, transparent) 75px, color-mix(in srgb, var(--border) 75%, transparent) 76px);
}}
.public-timeline-axis {{ position: absolute; left: 132px; right: 0; top: 0; height: 44px; border-bottom: 1px solid var(--border); }}
.public-timeline-axis span {{ position: absolute; left: calc(var(--tick-left) * 100%); bottom: 9px; color: var(--dim); font-size: 9px; white-space: nowrap; }}
.public-timeline-lane {{ position: absolute; left: 0; right: 0; height: 74px; border-bottom: 1px solid color-mix(in srgb, var(--border) 80%, transparent); }}
.public-timeline-lane > span {{
  position: sticky;
  left: 0;
  display: block;
  width: 132px;
  height: 100%;
  padding: 15px 11px;
  color: var(--dim);
  background: linear-gradient(90deg, color-mix(in srgb, var(--bg) 82%, var(--panel)) 82%, transparent);
  font-size: 9px;
  font-weight: 800;
  letter-spacing: .08em;
  text-transform: uppercase;
}}
.public-timeline-node {{
  position: absolute;
  z-index: 3;
  left: calc(132px + (100% - 146px) * var(--node-left));
  width: max(108px, calc((100% - 146px) * var(--node-span)));
  max-width: 250px;
  min-height: 43px;
  overflow: hidden;
  padding: 7px 9px 7px 11px;
  border: 1px solid var(--border);
  border-radius: 7px;
  background: color-mix(in srgb, var(--panel) 88%, var(--project));
  box-shadow: 0 8px 22px color-mix(in srgb, var(--bg) 65%, transparent);
}}
.public-timeline-node::before {{ content: ""; position: absolute; inset: 0 auto 0 0; width: 2px; background: var(--project); }}
.public-timeline-node[data-status="done"] {{ opacity: .62; }}
.public-timeline-node[data-status="blocked"]::before {{ background: var(--overdue); }}
.public-timeline-node[data-status="active"]::before {{ background: var(--accent); }}
.public-timeline-node strong {{ display: block; overflow: hidden; color: var(--fg); font-size: 10px; text-overflow: ellipsis; white-space: nowrap; }}
.public-timeline-node small {{ display: block; margin-top: 3px; color: var(--dim); font-size: 8px; }}
.public-timeline-edges {{ position: absolute; z-index: 1; inset: 0; width: 100%; height: 100%; overflow: visible; pointer-events: none; }}
.public-timeline-edges path {{ fill: none; stroke: var(--project); stroke-width: 1.4; stroke-dasharray: 2 5; stroke-linecap: round; opacity: .72; }}
.public-timeline-empty {{ position: absolute; inset: 44px 0 0 132px; display: grid; place-items: center; color: var(--dim); }}
.task-list {{
  border-top: 1px solid transparent;
}}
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
.project {{ color: var(--project); }}
.context-token {{ color: var(--context); }}
.due {{ color: var(--due); }}
.due.overdue, .due.today {{ color: var(--overdue); font-weight: 800; }}
.length {{ color: var(--accent); font-weight: 800; }}
.url {{ color: var(--accent); text-decoration: underline; }}
.task-row.done {{
  color: var(--done);
}}
.task-row.done .body,
.task-row.done .project,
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
  .topbar time {{
    grid-column: 1 / -1;
  }}
  .contexts {{
    overflow-x: auto;
    flex-wrap: nowrap;
    padding-bottom: 4px;
  }}
  .project-overview {{ padding: 16px 10px; }}
  .project-horizon {{ flex-direction: column; gap: 3px; }}
  .public-timeline-heading p {{ display: none; }}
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
        project = css_color(theme.project),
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
             (P) pending @Paul due:2026-06-26\n\
             (W) waiting @Tanishq\n\
             hidden t:2026-07-01 @Benjamin\n\
             x 2026-06-25 2026-06-01 finished today @Paul due:2026-06-26\n\
             x 2026-06-10 2026-06-01 old finished @Paul due:2026-06-26\n\
             employee task @Benjamin\n\
             no context task\n\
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
        assert!(all.contains("<span>Employees</span>"));
        assert!(all.contains("<span>C-Suite</span>"));
        assert!(all.contains("<span>No Context</span>"));
        assert!(!all.contains("Paul+Personal"));
        assert!(all.contains(r#"data-generated-today="2026-06-26""#));
        assert!(all.contains(r#"data-bucket="today""#));
        assert!(all.contains(r#"data-bucket="pending""#));
        assert!(all.contains(r#"data-row-kind="primary""#));
        assert!(all.contains(r#"data-due="2026-06-26""#));
        assert!(all.contains(r#"window.tuxedoRefreshTasksForDate"#));
        assert!(all.contains("scheduleNextRefresh"));
        assert!(all.contains(r#"{ id: "pending", label: "PENDING""#));
        assert!(!all.contains("private @Personal"));
        assert!(!all.contains("mixed private"));
        let paul = files
            .iter()
            .find(|(p, _)| p == "tasks/paul/index.html")
            .map(|(_, body)| *body)
            .unwrap();
        assert!(paul.contains("TODAY"));
        assert!(paul.contains("DONE"));
        assert!(paul.contains("(1)"));
        assert!(paul.contains("Priority 1"));
        assert!(paul.contains("PENDING"));
        assert!(paul.contains("Pending"));
        assert!(paul.contains("finished today"));
        assert!(!paul.contains("old finished"));
        assert!(!paul.contains("mixed private"));
        let employees = files
            .iter()
            .find(|(p, _)| p == "tasks/employees/index.html")
            .map(|(_, body)| *body)
            .unwrap();
        assert!(employees.contains("employee task"));
        assert!(!employees.contains("today @Paul"));
        assert!(!employees.contains("waiting @Tanishq"));
        assert!(!employees.contains("private @Personal"));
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
    fn generated_site_is_stable_when_public_tasks_are_unchanged() {
        let tasks = todo::parse_file(
            "(A) 2026-06-01 public @Paul due:2026-06-26\n\
             private original @Personal due:2026-06-26\n",
        );
        let private_changed = todo::parse_file(
            "(A) 2026-06-01 public @Paul due:2026-06-26\n\
             private changed @Personal due:2026-07-01\n",
        );

        let first = generated_files_for_test(&generate_site(
            &tasks,
            "2026-06-26",
            Path::new("/tmp/todo.txt"),
        ));
        let second = generated_files_for_test(&generate_site(
            &tasks,
            "2026-06-26",
            Path::new("/tmp/todo.txt"),
        ));
        let third = generated_files_for_test(&generate_site(
            &private_changed,
            "2026-06-26",
            Path::new("/tmp/todo.txt"),
        ));

        assert_eq!(first, second);
        assert_eq!(first, third);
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
    fn published_project_page_renders_plan_but_never_private_evidence() {
        use crate::project_plan::{
            NodeOrigin, NodeStatus, ProjectLane, ProjectNode, ProjectPlan, ProjectStatus,
            ProposalState, SourceEvidence,
        };

        let tasks = todo::parse_file(
            "Build evaluator +MedArena @Paul uid:task-public\n\
             private discussion +MedArena @Personal uid:task-private\n",
        );
        let accepted = ProjectNode {
            id: "rubric".into(),
            title: "Draft <clinical> rubric".into(),
            task_uid: Some("task-public".into()),
            lane_id: Some("research".into()),
            start: Some("2026-07-20".into()),
            end: Some("2026-08-01".into()),
            status: NodeStatus::Active,
            origin: NodeOrigin::Ai,
            proposal_state: ProposalState::Accepted,
            source_ids: vec!["notion-secret".into()],
            ..ProjectNode::default()
        };
        let suggested = ProjectNode {
            id: "secret-suggestion".into(),
            title: "Unapproved acquisition".into(),
            proposal_state: ProposalState::Suggested,
            ..ProjectNode::default()
        };
        let project = ProjectPlan {
            id: "medarena".into(),
            name: "MedArena".into(),
            goal: "Ship a <rigorous> clinical evaluator".into(),
            start: Some("2026-07-17".into()),
            target: Some("2026-09-30".into()),
            status: ProjectStatus::Active,
            proposal_state: ProposalState::Accepted,
            publish: true,
            lanes: vec![ProjectLane {
                id: "research".into(),
                name: "Research".into(),
            }],
            nodes: vec![accepted, suggested],
            evidence_ids: vec!["notion-secret".into()],
        };
        let private_project = ProjectPlan {
            id: "private-plan".into(),
            name: "PrivatePlan".into(),
            goal: "Never publish this goal".into(),
            publish: false,
            ..ProjectPlan::default()
        };
        let catalog = ProjectCatalog {
            revision: 4,
            projects: vec![project, private_project],
            evidence: vec![SourceEvidence {
                id: "notion-secret".into(),
                provider: "notion".into(),
                title: "Confidential operating plan".into(),
                summary: "PRIVATE EVIDENCE EXCERPT".into(),
                ..SourceEvidence::default()
            }],
            ..ProjectCatalog::default()
        };
        let site = generate_site_with_projects(
            &tasks,
            "2026-07-17",
            Path::new("/tmp/todo.txt"),
            &catalog.public_projection(),
        );
        let files = generated_files_for_test(&site);
        let root = files
            .iter()
            .find(|(path, _)| path == "tasks/index.html")
            .map(|(_, body)| body)
            .unwrap();
        let project_page = files
            .iter()
            .find(|(path, _)| path == "tasks/projects/medarena/index.html")
            .map(|(_, body)| body)
            .unwrap();

        assert!(root.contains("projects/medarena/"));
        assert!(project_page.contains("Ship a &lt;rigorous&gt; clinical evaluator"));
        assert!(project_page.contains("Draft &lt;clinical&gt; rubric"));
        assert!(project_page.contains("public-timeline-edges"));
        assert!(project_page.contains("data-depends"));
        assert!(project_page.contains("Build evaluator"));
        assert!(!project_page.contains("task-public"));
        assert!(!project_page.contains("task-private"));
        assert!(!project_page.contains("private discussion"));
        assert!(!project_page.contains("Unapproved acquisition"));
        assert!(!project_page.contains("notion-secret"));
        assert!(!project_page.contains("PRIVATE EVIDENCE EXCERPT"));
        assert!(!project_page.contains("Never publish this goal"));
    }

    fn generated_files_for_test(site: &GeneratedSite) -> Vec<(String, String)> {
        site.files
            .iter()
            .map(|f| (f.rel_path.to_string_lossy().to_string(), f.body.to_string()))
            .collect()
    }
}
