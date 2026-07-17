//! Durable project briefs and dependency-aware timelines.
//!
//! Tasks remain canonical todo.txt lines. Rich project metadata lives in a
//! versioned `todo.projects.json` sibling and refers to tasks by their stable
//! `uid:` token. The catalog is deliberately presentation-independent so the
//! TUI, LAN UI, static site, and one-shot CLI can share validation and writes.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::todo::{self, Task};

pub const SCHEMA_VERSION: u32 = 1;
pub const FILENAME: &str = "todo.projects.json";
const LOCK_FILENAME: &str = "todo.projects.lock";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectCatalog {
    pub schema_version: u32,
    pub revision: u64,
    pub projects: Vec<ProjectPlan>,
    pub evidence: Vec<SourceEvidence>,
}

impl Default for ProjectCatalog {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            revision: 0,
            projects: Vec::new(),
            evidence: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProjectPlan {
    pub id: String,
    /// Exact todo.txt project spelling, without the leading `+`.
    pub name: String,
    pub goal: String,
    pub start: Option<String>,
    pub target: Option<String>,
    pub status: ProjectStatus,
    /// AI-created projects remain suggestions until explicitly accepted.
    pub proposal_state: ProposalState,
    /// Static/public export is opt-in. LAN views can use `redacted_projection`.
    pub publish: bool,
    pub lanes: Vec<ProjectLane>,
    pub nodes: Vec<ProjectNode>,
    pub evidence_ids: Vec<String>,
}

impl ProjectPlan {
    /// Conservative metadata stub for a project already present in todo.txt.
    pub fn stub(name: impl Into<String>) -> Self {
        let name = name.into();
        Self {
            id: stable_project_id(&name),
            name,
            status: ProjectStatus::Active,
            proposal_state: ProposalState::Accepted,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProjectLane {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProjectNode {
    pub id: String,
    pub kind: NodeKind,
    pub title: String,
    pub task_uid: Option<String>,
    pub lane_id: Option<String>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub depends_on: Vec<String>,
    pub status: NodeStatus,
    pub origin: NodeOrigin,
    /// Suggested nodes are not materialized as todo.txt tasks until accepted.
    pub proposal_state: ProposalState,
    pub source_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SourceEvidence {
    pub id: String,
    pub provider: String,
    /// Preserve account scope explicitly when a provider has multiple accounts.
    pub account: Option<String>,
    pub external_id: Option<String>,
    pub url: Option<String>,
    pub title: String,
    /// Short local synthesis; raw documents and full emails do not belong here.
    pub summary: String,
    pub occurred_at: Option<String>,
    pub observed_at: Option<String>,
    pub visibility: EvidenceVisibility,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProjectStatus {
    Planned,
    #[default]
    Active,
    OnHold,
    Completed,
    Archived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    Suggested,
    #[default]
    Planned,
    Active,
    Blocked,
    Done,
    Dismissed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    #[default]
    Task,
    Milestone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NodeOrigin {
    #[default]
    Manual,
    Ai,
    Imported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProposalState {
    #[default]
    Accepted,
    Suggested,
    Dismissed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceVisibility {
    #[default]
    Private,
    Public,
}

/// Evidence-free catalog for browser and rendering consumers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PublicProjectCatalog {
    pub schema_version: u32,
    pub revision: u64,
    pub projects: Vec<PublicProjectPlan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PublicProjectPlan {
    pub id: String,
    pub name: String,
    pub goal: String,
    pub start: Option<String>,
    pub target: Option<String>,
    pub status: ProjectStatus,
    pub proposal_state: ProposalState,
    pub publish: bool,
    pub lanes: Vec<ProjectLane>,
    pub nodes: Vec<PublicProjectNode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PublicProjectNode {
    pub id: String,
    pub kind: NodeKind,
    pub title: String,
    pub task_uid: Option<String>,
    pub lane_id: Option<String>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub depends_on: Vec<String>,
    pub status: NodeStatus,
    pub origin: NodeOrigin,
    pub proposal_state: ProposalState,
}

#[derive(Debug)]
pub enum ProjectPlanError {
    Io(std::io::Error),
    Json(serde_json::Error),
    UnsupportedVersion(u32),
    RevisionConflict { expected: u64, actual: u64 },
    NotFound { kind: String, id: String },
    Validation(String),
}

impl fmt::Display for ProjectPlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "project catalog I/O: {error}"),
            Self::Json(error) => write!(f, "invalid project catalog JSON: {error}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported project catalog version {version}")
            }
            Self::RevisionConflict { expected, actual } => {
                write!(
                    f,
                    "project catalog changed (expected {expected}, found {actual})"
                )
            }
            Self::NotFound { kind, id } => write!(f, "{kind} not found: {id}"),
            Self::Validation(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ProjectPlanError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ProjectPlanError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<serde_json::Error> for ProjectPlanError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}

pub type Result<T> = std::result::Result<T, ProjectPlanError>;

/// Project catalog path for a todo file. Custom todo filenames intentionally
/// share the conventional sibling name only within their own directory.
pub fn path_for(todo_path: &Path) -> PathBuf {
    sibling(todo_path, FILENAME)
}

pub fn lock_path_for(todo_path: &Path) -> PathBuf {
    sibling(todo_path, LOCK_FILENAME)
}

/// Free-function form used by HTTP/CLI adapters that import operations rather
/// than the catalog type itself.
pub fn update_file<F>(todo_path: &Path, expected_revision: u64, edit: F) -> Result<ProjectCatalog>
where
    F: FnOnce(&mut ProjectCatalog) -> Result<()>,
{
    ProjectCatalog::update_file(todo_path, expected_revision, edit)
}

impl ProjectCatalog {
    /// Load the catalog. A missing file is a valid empty catalog; malformed or
    /// future-version files are reported and must never be silently replaced.
    pub fn load(todo_path: &Path) -> Result<Self> {
        Self::load_from(&path_for(todo_path))
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let body = match fs::read_to_string(path) {
            Ok(body) => body,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(error.into()),
        };
        let catalog: Self = serde_json::from_str(&body)?;
        catalog.validate()?;
        Ok(catalog)
    }

    /// Load a saved catalog, or infer conservative accepted stubs from the
    /// explicit `+project` tags when no sidecar exists yet.
    pub fn load_or_default(todo_path: &Path, tasks: &[Task]) -> Result<Self> {
        let path = path_for(todo_path);
        if path.exists() {
            return Self::load_from(&path);
        }
        Ok(Self::from_tasks(tasks))
    }

    pub fn from_tasks(tasks: &[Task]) -> Self {
        let mut names = BTreeMap::<String, String>::new();
        for task in tasks {
            for name in &task.projects {
                names
                    .entry(name.to_ascii_lowercase())
                    .or_insert_with(|| name.clone());
            }
        }
        Self {
            projects: names.into_values().map(ProjectPlan::stub).collect(),
            ..Self::default()
        }
    }

    pub fn save(&self, todo_path: &Path) -> Result<()> {
        self.save_to(&path_for(todo_path))
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        self.validate()?;
        let mut body = serde_json::to_string_pretty(self)?;
        body.push('\n');
        write_atomic(path, body.as_bytes())?;
        Ok(())
    }

    pub fn project(&self, id: &str) -> Option<&ProjectPlan> {
        self.projects.iter().find(|project| project.id == id)
    }

    pub fn project_mut(&mut self, id: &str) -> Option<&mut ProjectPlan> {
        self.projects.iter_mut().find(|project| project.id == id)
    }

    pub fn node_mut(&mut self, project_id: &str, node_id: &str) -> Option<&mut ProjectNode> {
        self.project_mut(project_id)?
            .nodes
            .iter_mut()
            .find(|node| node.id == node_id)
    }

    /// Revision-checked, validated, rollback-safe in-memory mutation.
    pub fn mutate_checked<F>(&mut self, expected_revision: u64, edit: F) -> Result<u64>
    where
        F: FnOnce(&mut ProjectCatalog) -> Result<()>,
    {
        if self.revision != expected_revision {
            return Err(ProjectPlanError::RevisionConflict {
                expected: expected_revision,
                actual: self.revision,
            });
        }
        let before = self.clone();
        if let Err(error) = edit(self) {
            *self = before;
            return Err(error);
        }
        self.schema_version = SCHEMA_VERSION;
        self.revision = match expected_revision.checked_add(1) {
            Some(revision) => revision,
            None => {
                *self = before;
                return Err(ProjectPlanError::Validation(
                    "project catalog revision overflow".to_string(),
                ));
            }
        };
        if let Err(error) = self.validate() {
            *self = before;
            return Err(error);
        }
        Ok(self.revision)
    }

    /// Lock, reload, compare-and-swap, validate, and atomically persist one
    /// catalog mutation. The returned catalog is the committed state.
    pub fn update_file<F>(todo_path: &Path, expected_revision: u64, edit: F) -> Result<Self>
    where
        F: FnOnce(&mut ProjectCatalog) -> Result<()>,
    {
        let lock_path = lock_path_for(todo_path);
        if let Some(parent) = lock_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock_path)?;
        lock.lock()?;
        let mut catalog = Self::load(todo_path)?;
        catalog.mutate_checked(expected_revision, edit)?;
        catalog.save(todo_path)?;
        Ok(catalog)
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(ProjectPlanError::UnsupportedVersion(self.schema_version));
        }
        validate_catalog(self)
    }

    /// Redacted projection for the token-authenticated LAN UI. It includes
    /// every project but never source records, source IDs, or summaries.
    pub fn redacted_projection(&self) -> PublicProjectCatalog {
        PublicProjectCatalog {
            schema_version: self.schema_version,
            revision: self.revision,
            projects: self.projects.iter().map(PublicProjectPlan::from).collect(),
        }
    }

    /// Safe static-site projection: only explicitly publishable, accepted
    /// projects, with private evidence and source links omitted.
    pub fn public_projection(&self) -> PublicProjectCatalog {
        PublicProjectCatalog {
            schema_version: self.schema_version,
            revision: self.revision,
            projects: self
                .projects
                .iter()
                .filter(|project| {
                    project.publish && project.proposal_state == ProposalState::Accepted
                })
                .map(PublicProjectPlan::for_static_site)
                .collect(),
        }
    }
}

impl From<&ProjectPlan> for PublicProjectPlan {
    fn from(project: &ProjectPlan) -> Self {
        Self::redacted(project, false)
    }
}

impl PublicProjectPlan {
    fn redacted(project: &ProjectPlan, accepted_only: bool) -> Self {
        Self {
            id: project.id.clone(),
            name: project.name.clone(),
            goal: project.goal.clone(),
            start: project.start.clone(),
            target: project.target.clone(),
            status: project.status,
            proposal_state: project.proposal_state,
            publish: project.publish,
            lanes: project.lanes.clone(),
            nodes: project
                .nodes
                .iter()
                .filter(|node| !accepted_only || node.proposal_state == ProposalState::Accepted)
                .map(PublicProjectNode::from)
                .collect(),
        }
    }

    fn for_static_site(project: &ProjectPlan) -> Self {
        let mut plan = Self::redacted(project, true);
        let visible_ids = plan
            .nodes
            .iter()
            .map(|node| node.id.clone())
            .collect::<HashSet<_>>();
        for node in &mut plan.nodes {
            node.task_uid = None;
            node.depends_on
                .retain(|dependency| visible_ids.contains(dependency));
        }
        plan
    }
}

impl From<&ProjectNode> for PublicProjectNode {
    fn from(node: &ProjectNode) -> Self {
        Self {
            id: node.id.clone(),
            kind: node.kind,
            title: node.title.clone(),
            task_uid: node.task_uid.clone(),
            lane_id: node.lane_id.clone(),
            start: node.start.clone(),
            end: node.end.clone(),
            depends_on: node.depends_on.clone(),
            status: node.status,
            origin: node.origin,
            proposal_state: node.proposal_state,
        }
    }
}

fn validate_catalog(catalog: &ProjectCatalog) -> Result<()> {
    let mut project_ids = HashSet::new();
    let mut project_names = HashSet::new();
    let mut evidence_ids = HashSet::new();
    for evidence in &catalog.evidence {
        require_identifier("evidence", &evidence.id)?;
        if !evidence_ids.insert(evidence.id.as_str()) {
            return validation(format!("duplicate evidence id {}", evidence.id));
        }
        if evidence.provider.trim().is_empty() {
            return validation(format!("evidence {} has no provider", evidence.id));
        }
        if evidence.title.trim().is_empty() {
            return validation(format!("evidence {} has no title", evidence.id));
        }
    }

    for project in &catalog.projects {
        require_identifier("project", &project.id)?;
        if !project_ids.insert(project.id.as_str()) {
            return validation(format!("duplicate project id {}", project.id));
        }
        if !todo::is_valid_tag_name(&project.name) {
            return validation(format!("invalid project name +{}", project.name));
        }
        if !project_names.insert(project.name.to_ascii_lowercase()) {
            return validation(format!("duplicate project name +{}", project.name));
        }
        validate_window(
            &format!("project {}", project.id),
            project.start.as_deref(),
            project.target.as_deref(),
        )?;
        for id in &project.evidence_ids {
            if !evidence_ids.contains(id.as_str()) {
                return validation(format!(
                    "project {} references unknown evidence {id}",
                    project.id
                ));
            }
        }
        validate_project(project, &evidence_ids)?;
    }
    Ok(())
}

fn validate_project(project: &ProjectPlan, evidence_ids: &HashSet<&str>) -> Result<()> {
    let mut lanes = HashSet::new();
    for lane in &project.lanes {
        require_identifier("lane", &lane.id)?;
        if !lanes.insert(lane.id.as_str()) {
            return validation(format!(
                "project {} has duplicate lane {}",
                project.id, lane.id
            ));
        }
        if lane.name.trim().is_empty() {
            return validation(format!("lane {} has no name", lane.id));
        }
    }

    let mut nodes = HashMap::new();
    let mut task_uids = HashSet::new();
    for node in &project.nodes {
        require_identifier("node", &node.id)?;
        if nodes.insert(node.id.as_str(), node).is_some() {
            return validation(format!(
                "project {} has duplicate node {}",
                project.id, node.id
            ));
        }
        if node.title.trim().is_empty() {
            return validation(format!("node {} has no title", node.id));
        }
        if let Some(uid) = node.task_uid.as_deref()
            && !todo::is_valid_uid(uid)
        {
            return validation(format!("node {} has invalid task uid", node.id));
        }
        if let Some(uid) = node.task_uid.as_deref()
            && !task_uids.insert(uid)
        {
            return validation(format!("project {} repeats task uid {uid}", project.id));
        }
        if let Some(lane) = node.lane_id.as_deref()
            && !lanes.contains(lane)
        {
            return validation(format!("node {} references unknown lane {lane}", node.id));
        }
        validate_window(
            &format!("node {}", node.id),
            node.start.as_deref(),
            node.end.as_deref(),
        )?;
        for id in &node.source_ids {
            if !evidence_ids.contains(id.as_str()) {
                return validation(format!("node {} references unknown evidence {id}", node.id));
            }
        }
    }

    for node in &project.nodes {
        let mut dependencies = HashSet::new();
        for dependency in &node.depends_on {
            if dependency == &node.id {
                return validation(format!("node {} cannot depend on itself", node.id));
            }
            if !dependencies.insert(dependency.as_str()) {
                return validation(format!("node {} repeats dependency {dependency}", node.id));
            }
            if !nodes.contains_key(dependency.as_str()) {
                return validation(format!(
                    "node {} references unknown dependency {dependency}",
                    node.id
                ));
            }
        }
    }
    validate_acyclic(project, &nodes)
}

fn validate_acyclic(project: &ProjectPlan, nodes: &HashMap<&str, &ProjectNode>) -> Result<()> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mark {
        Visiting,
        Done,
    }

    fn visit<'a>(
        id: &'a str,
        nodes: &HashMap<&'a str, &'a ProjectNode>,
        marks: &mut HashMap<&'a str, Mark>,
    ) -> bool {
        match marks.get(id) {
            Some(Mark::Visiting) => return false,
            Some(Mark::Done) => return true,
            None => {}
        }
        marks.insert(id, Mark::Visiting);
        let Some(node) = nodes.get(id) else {
            return false;
        };
        if node
            .depends_on
            .iter()
            .any(|dependency| !visit(dependency, nodes, marks))
        {
            return false;
        }
        marks.insert(id, Mark::Done);
        true
    }

    let mut marks = HashMap::new();
    if project
        .nodes
        .iter()
        .any(|node| !visit(&node.id, nodes, &mut marks))
    {
        return validation(format!("project {} timeline contains a cycle", project.id));
    }
    Ok(())
}

fn validate_window(label: &str, start: Option<&str>, end: Option<&str>) -> Result<()> {
    let parse = |value: &str| {
        NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .map_err(|_| ProjectPlanError::Validation(format!("{label} has invalid date {value}")))
    };
    let start = start.map(parse).transpose()?;
    let end = end.map(parse).transpose()?;
    if let (Some(start), Some(end)) = (start, end)
        && start > end
    {
        return validation(format!("{label} starts after it ends"));
    }
    Ok(())
}

fn require_identifier(kind: &str, id: &str) -> Result<()> {
    if id.is_empty()
        || !id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
    {
        return validation(format!("invalid {kind} id {id:?}"));
    }
    Ok(())
}

fn validation<T>(message: String) -> Result<T> {
    Err(ProjectPlanError::Validation(message))
}

fn stable_project_id(name: &str) -> String {
    let slug: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let slug = if slug.is_empty() { "project" } else { &slug };
    format!(
        "prj_{slug}_{:016x}",
        fnv1a64(name.to_ascii_lowercase().as_bytes())
    )
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn sibling(todo_path: &Path, name: &str) -> PathBuf {
    todo_path
        .parent()
        .map(|parent| parent.join(name))
        .unwrap_or_else(|| PathBuf::from(name))
}

fn write_atomic(path: &Path, body: &[u8]) -> std::io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| FILENAME.to_string());
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_name = format!(".{name}.tmp.{}.{}", std::process::id(), sequence);
    let temp_path = path
        .parent()
        .map(|parent| parent.join(&temp_name))
        .unwrap_or_else(|| PathBuf::from(&temp_name));
    let result = (|| {
        let mut temp = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp_path)?;
        temp.write_all(body)?;
        temp.sync_all()?;
        fs::rename(&temp_path, path)?;
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            && let Ok(directory) = File::open(parent)
        {
            let _ = directory.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp_path);
    }
    result
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("tuxedo-project-plan-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn project() -> ProjectPlan {
        ProjectPlan {
            id: "prj_alpha".into(),
            name: "Alpha".into(),
            goal: "Ship Alpha".into(),
            start: Some("2026-07-01".into()),
            target: Some("2026-09-30".into()),
            status: ProjectStatus::Active,
            proposal_state: ProposalState::Accepted,
            publish: true,
            lanes: vec![ProjectLane {
                id: "engineering".into(),
                name: "Engineering".into(),
            }],
            nodes: vec![
                ProjectNode {
                    id: "design".into(),
                    title: "Design".into(),
                    task_uid: Some("a1b2".into()),
                    lane_id: Some("engineering".into()),
                    start: Some("2026-07-01".into()),
                    end: Some("2026-07-10".into()),
                    status: NodeStatus::Done,
                    ..ProjectNode::default()
                },
                ProjectNode {
                    id: "build".into(),
                    title: "Build".into(),
                    lane_id: Some("engineering".into()),
                    depends_on: vec!["design".into()],
                    origin: NodeOrigin::Ai,
                    proposal_state: ProposalState::Suggested,
                    ..ProjectNode::default()
                },
            ],
            ..ProjectPlan::default()
        }
    }

    #[test]
    fn path_is_conventional_sibling() {
        assert_eq!(
            path_for(Path::new("/tmp/work/custom.txt")),
            PathBuf::from("/tmp/work/todo.projects.json")
        );
    }

    #[test]
    fn missing_catalog_loads_empty_current_version() {
        let todo = dir("missing").join("todo.txt");
        let catalog = ProjectCatalog::load(&todo).unwrap();
        assert_eq!(catalog.schema_version, SCHEMA_VERSION);
        assert_eq!(catalog.revision, 0);
        assert!(catalog.projects.is_empty());
    }

    #[test]
    fn infers_only_explicit_project_stubs() {
        let todo = dir("infer").join("todo.txt");
        let tasks = todo::parse_file("one +Alpha\ntwo +alpha\nthree +Beta\nfour\n");
        let catalog = ProjectCatalog::load_or_default(&todo, &tasks).unwrap();
        assert_eq!(catalog.projects.len(), 2);
        assert_eq!(catalog.projects[0].name, "Alpha");
        assert_eq!(catalog.projects[0].proposal_state, ProposalState::Accepted);
        assert!(!catalog.projects[0].publish);
    }

    #[test]
    fn saves_and_loads_atomically() {
        let root = dir("roundtrip");
        let todo = root.join("todo.txt");
        let catalog = ProjectCatalog {
            revision: 3,
            projects: vec![project()],
            ..ProjectCatalog::default()
        };
        catalog.save(&todo).unwrap();
        assert_eq!(ProjectCatalog::load(&todo).unwrap(), catalog);
        assert!(root.read_dir().unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".tmp.")
        }));
    }

    #[test]
    fn future_version_is_rejected_without_overwrite() {
        let root = dir("future");
        let todo = root.join("todo.txt");
        fs::write(path_for(&todo), r#"{"schema_version":99,"revision":1}"#).unwrap();
        assert!(matches!(
            ProjectCatalog::load(&todo),
            Err(ProjectPlanError::UnsupportedVersion(99))
        ));
    }

    #[test]
    fn cycle_is_rejected() {
        let mut project = project();
        project.nodes[0].depends_on = vec!["build".into()];
        let catalog = ProjectCatalog {
            projects: vec![project],
            ..ProjectCatalog::default()
        };
        assert!(matches!(
            catalog.validate(),
            Err(ProjectPlanError::Validation(_))
        ));
    }

    #[test]
    fn unknown_dependency_and_lane_are_rejected() {
        let mut missing_dependency = project();
        missing_dependency.nodes[1].depends_on = vec!["missing".into()];
        let catalog = ProjectCatalog {
            projects: vec![missing_dependency],
            ..ProjectCatalog::default()
        };
        assert!(catalog.validate().is_err());

        let mut missing_lane = project();
        missing_lane.nodes[0].lane_id = Some("missing".into());
        let catalog = ProjectCatalog {
            projects: vec![missing_lane],
            ..ProjectCatalog::default()
        };
        assert!(catalog.validate().is_err());
    }

    #[test]
    fn invalid_date_window_is_rejected() {
        let mut bad = project();
        bad.target = Some("2026-02-30".into());
        let catalog = ProjectCatalog {
            projects: vec![bad],
            ..ProjectCatalog::default()
        };
        assert!(catalog.validate().is_err());
    }

    #[test]
    fn checked_mutation_rolls_back_on_invalid_edit() {
        let mut catalog = ProjectCatalog {
            revision: 4,
            projects: vec![project()],
            ..ProjectCatalog::default()
        };
        let before = catalog.clone();
        let result = catalog.mutate_checked(4, |state| {
            state.projects[0].nodes[1].depends_on = vec!["missing".into()];
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(catalog, before);
    }

    #[test]
    fn checked_mutation_increments_once_and_rejects_stale_revision() {
        let mut catalog = ProjectCatalog {
            revision: 4,
            projects: vec![project()],
            ..ProjectCatalog::default()
        };
        let revision = catalog
            .mutate_checked(4, |state| {
                state.projects[0].goal = "New goal".into();
                Ok(())
            })
            .unwrap();
        assert_eq!(revision, 5);
        assert!(matches!(
            catalog.mutate_checked(4, |_| Ok(())),
            Err(ProjectPlanError::RevisionConflict {
                expected: 4,
                actual: 5
            })
        ));
    }

    #[test]
    fn update_file_is_revision_checked() {
        let root = dir("update-file");
        let todo = root.join("todo.txt");
        let catalog = ProjectCatalog {
            projects: vec![project()],
            ..ProjectCatalog::default()
        };
        catalog.save(&todo).unwrap();
        let updated = ProjectCatalog::update_file(&todo, 0, |state| {
            state.projects[0].goal = "Committed".into();
            Ok(())
        })
        .unwrap();
        assert_eq!(updated.revision, 1);
        assert_eq!(
            ProjectCatalog::load(&todo).unwrap().projects[0].goal,
            "Committed"
        );
        assert!(matches!(
            ProjectCatalog::update_file(&todo, 0, |_| Ok(())),
            Err(ProjectPlanError::RevisionConflict {
                expected: 0,
                actual: 1
            })
        ));
    }

    #[test]
    fn public_projection_is_opt_in_and_strips_sources() {
        let mut private = project();
        private.id = "prj_private".into();
        private.name = "Private".into();
        private.publish = false;
        let mut public = project();
        public.evidence_ids = vec!["source".into()];
        public.nodes[0].source_ids = vec!["source".into()];
        // Static export filters suggested nodes and must also filter an
        // accepted node's now-hidden dependency edge.
        public.nodes[1].depends_on.clear();
        public.nodes[0].depends_on = vec!["build".into()];
        let catalog = ProjectCatalog {
            projects: vec![private, public],
            evidence: vec![SourceEvidence {
                id: "source".into(),
                provider: "gmail".into(),
                title: "Secret thread".into(),
                summary: "Secret summary".into(),
                ..SourceEvidence::default()
            }],
            ..ProjectCatalog::default()
        };
        catalog.validate().unwrap();
        let projection = catalog.public_projection();
        assert_eq!(projection.projects.len(), 1);
        assert_eq!(projection.projects[0].nodes.len(), 1);
        assert!(projection.projects[0].nodes[0].task_uid.is_none());
        assert!(projection.projects[0].nodes[0].depends_on.is_empty());
        let encoded = serde_json::to_string(&projection).unwrap();
        assert!(!encoded.contains("Secret"));
        assert!(!encoded.contains("source_ids"));
    }
}
