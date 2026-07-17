//! Token-gated project catalog API for the local PWA.
//!
//! The API deliberately exposes an editorial projection: project goals,
//! lanes, and timeline nodes are available, while integration evidence and
//! per-node source identifiers never cross the HTTP boundary. Writes carry a
//! catalog revision so an old browser tab cannot silently overwrite a newer
//! TUI or browser edit.

use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use tiny_http::Request;

use crate::project_plan::{
    NodeKind, NodeOrigin, ProjectCatalog, ProjectLane, ProjectNode, ProjectPlanError, ProposalState,
};

use super::respond_json;

const MAX_PATCH_BYTES: usize = 64 * 1024;
const MAX_GOAL_CHARS: usize = 8_000;
const MAX_TITLE_CHARS: usize = 500;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectPatch {
    revision: u64,
    goal: String,
    start: Option<String>,
    target: Option<String>,
    publish: bool,
    proposal_state: Option<ProposalState>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NodePatch {
    revision: u64,
    title: String,
    lane_id: String,
    start: Option<String>,
    end: Option<String>,
    status: crate::project_plan::NodeStatus,
    depends_on: Vec<String>,
    proposal_state: Option<ProposalState>,
}

#[derive(Debug)]
enum ApiError {
    BadRequest(String),
    Conflict,
    NotFound,
    TooLarge,
    UnsupportedMediaType,
    Unprocessable(String),
    Internal(String),
}

pub(super) fn handle_list(req: Request, todo_path: &Path) -> Result<()> {
    match ProjectCatalog::load(todo_path) {
        Ok(catalog) => match catalog_json(&catalog) {
            Ok(value) => respond_json(req, 200, &value),
            Err(error) => api_error(req, ApiError::Internal(error.to_string())),
        },
        Err(error) => api_error(req, ApiError::Internal(error.to_string())),
    }
}

pub(super) fn handle_patch(mut req: Request, todo_path: &Path, route: &str) -> Result<()> {
    if !request_is_json(&req) {
        return api_error(req, ApiError::UnsupportedMediaType);
    }
    let body = match read_limited_body(&mut req) {
        Ok(body) => body,
        Err(error) => return api_error(req, error),
    };
    let segments = route.trim_matches('/').split('/').collect::<Vec<_>>();
    match segments.as_slice() {
        ["projects", project_id] => {
            let patch: ProjectPatch = match serde_json::from_slice(&body) {
                Ok(patch) => patch,
                Err(error) => return api_error(req, ApiError::BadRequest(error.to_string())),
            };
            match patch_project(todo_path, project_id, patch) {
                Ok(revision) => respond_json(req, 200, &json!({ "revision": revision })),
                Err(error) => api_error(req, error),
            }
        }
        ["projects", project_id, "nodes", node_id] => {
            let patch: NodePatch = match serde_json::from_slice(&body) {
                Ok(patch) => patch,
                Err(error) => return api_error(req, ApiError::BadRequest(error.to_string())),
            };
            match patch_node(todo_path, project_id, node_id, patch) {
                Ok(revision) => respond_json(req, 200, &json!({ "revision": revision })),
                Err(error) => api_error(req, error),
            }
        }
        _ => api_error(req, ApiError::NotFound),
    }
}

pub(super) fn handle_create(mut req: Request, todo_path: &Path, route: &str) -> Result<()> {
    if !request_is_json(&req) {
        return api_error(req, ApiError::UnsupportedMediaType);
    }
    let body = match read_limited_body(&mut req) {
        Ok(body) => body,
        Err(error) => return api_error(req, error),
    };
    let segments = route.trim_matches('/').split('/').collect::<Vec<_>>();
    let ["projects", project_id, "nodes"] = segments.as_slice() else {
        return api_error(req, ApiError::NotFound);
    };
    let patch: NodePatch = match serde_json::from_slice(&body) {
        Ok(patch) => patch,
        Err(error) => return api_error(req, ApiError::BadRequest(error.to_string())),
    };
    match create_node(todo_path, project_id, patch) {
        Ok((revision, node_id)) => respond_json(
            req,
            201,
            &json!({ "revision": revision, "node_id": node_id }),
        ),
        Err(error) => api_error(req, error),
    }
}

fn patch_project(todo_path: &Path, project_id: &str, patch: ProjectPatch) -> Result<u64, ApiError> {
    if patch.goal.chars().count() > MAX_GOAL_CHARS {
        return Err(ApiError::Unprocessable(format!(
            "goal exceeds {MAX_GOAL_CHARS} characters"
        )));
    }
    validate_date("start", patch.start.as_deref())?;
    validate_date("target", patch.target.as_deref())?;
    if let (Some(start), Some(target)) = (patch.start.as_deref(), patch.target.as_deref())
        && start > target
    {
        return Err(ApiError::Unprocessable(
            "project start must not be after target".to_string(),
        ));
    }
    mutate_catalog(todo_path, patch.revision, |catalog| {
        let Some(project) = catalog
            .projects
            .iter_mut()
            .find(|project| project.id == project_id)
        else {
            return Err(ProjectPlanError::NotFound {
                kind: "project".to_string(),
                id: project_id.to_string(),
            });
        };
        project.goal = patch.goal.trim().to_string();
        project.start = patch.start.filter(|value| !value.is_empty());
        project.target = patch.target.filter(|value| !value.is_empty());
        project.publish = patch.publish;
        if let Some(proposal_state) = patch.proposal_state {
            project.proposal_state = proposal_state;
        }
        Ok(())
    })
}

fn patch_node(
    todo_path: &Path,
    project_id: &str,
    node_id: &str,
    patch: NodePatch,
) -> Result<u64, ApiError> {
    let title = patch.title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
        return Err(ApiError::Unprocessable(format!(
            "title must contain 1 to {MAX_TITLE_CHARS} characters"
        )));
    }
    validate_date("start", patch.start.as_deref())?;
    validate_date("end", patch.end.as_deref())?;
    if let (Some(start), Some(end)) = (patch.start.as_deref(), patch.end.as_deref())
        && start > end
    {
        return Err(ApiError::Unprocessable(
            "node start must not be after end".to_string(),
        ));
    }
    mutate_catalog(todo_path, patch.revision, |catalog| {
        let Some(project) = catalog
            .projects
            .iter_mut()
            .find(|project| project.id == project_id)
        else {
            return Err(ProjectPlanError::NotFound {
                kind: "project".to_string(),
                id: project_id.to_string(),
            });
        };
        ensure_default_lane(project, &patch.lane_id);
        if !project.lanes.iter().any(|lane| lane.id == patch.lane_id) {
            return Err(ProjectPlanError::Validation("unknown lane".to_string()));
        }
        let node_ids = project
            .nodes
            .iter()
            .map(|node| node.id.as_str())
            .collect::<std::collections::HashSet<_>>();
        if patch
            .depends_on
            .iter()
            .any(|dependency| dependency == node_id || !node_ids.contains(dependency.as_str()))
        {
            return Err(ProjectPlanError::Validation(
                "dependency must name another node in this project".to_string(),
            ));
        }
        let Some(node) = project.nodes.iter_mut().find(|node| node.id == node_id) else {
            return Err(ProjectPlanError::NotFound {
                kind: "node".to_string(),
                id: node_id.to_string(),
            });
        };
        node.title = title.to_string();
        node.lane_id = Some(patch.lane_id);
        node.start = patch.start.filter(|value| !value.is_empty());
        node.end = patch.end.filter(|value| !value.is_empty());
        node.status = patch.status;
        node.depends_on = patch.depends_on;
        if let Some(proposal_state) = patch.proposal_state {
            node.proposal_state = proposal_state;
        }
        Ok(())
    })
}

fn create_node(
    todo_path: &Path,
    project_id: &str,
    patch: NodePatch,
) -> Result<(u64, String), ApiError> {
    let title = patch.title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
        return Err(ApiError::Unprocessable(format!(
            "title must contain 1 to {MAX_TITLE_CHARS} characters"
        )));
    }
    validate_date("start", patch.start.as_deref())?;
    validate_date("end", patch.end.as_deref())?;
    if let (Some(start), Some(end)) = (patch.start.as_deref(), patch.end.as_deref())
        && start > end
    {
        return Err(ApiError::Unprocessable(
            "node start must not be after end".to_string(),
        ));
    }
    let mut created_id = String::new();
    let revision = mutate_catalog(todo_path, patch.revision, |catalog| {
        let Some(project) = catalog
            .projects
            .iter_mut()
            .find(|project| project.id == project_id)
        else {
            return Err(ProjectPlanError::NotFound {
                kind: "project".to_string(),
                id: project_id.to_string(),
            });
        };
        ensure_default_lane(project, &patch.lane_id);
        if !project.lanes.iter().any(|lane| lane.id == patch.lane_id) {
            return Err(ProjectPlanError::Validation("unknown lane".to_string()));
        }
        if patch
            .depends_on
            .iter()
            .any(|dependency| !project.nodes.iter().any(|node| node.id == *dependency))
        {
            return Err(ProjectPlanError::Validation(
                "dependency must name a node in this project".to_string(),
            ));
        }
        created_id = unique_node_id(title, &project.nodes);
        project.nodes.push(ProjectNode {
            id: created_id.clone(),
            kind: NodeKind::Task,
            title: title.to_string(),
            task_uid: None,
            lane_id: Some(patch.lane_id),
            start: patch.start.filter(|value| !value.is_empty()),
            end: patch.end.filter(|value| !value.is_empty()),
            depends_on: patch.depends_on,
            status: patch.status,
            origin: NodeOrigin::Manual,
            proposal_state: patch.proposal_state.unwrap_or(ProposalState::Accepted),
            source_ids: Vec::new(),
        });
        Ok(())
    })?;
    Ok((revision, created_id))
}

fn ensure_default_lane(project: &mut crate::project_plan::ProjectPlan, requested_lane: &str) {
    if project.lanes.is_empty() && requested_lane == "plan" {
        project.lanes.push(ProjectLane {
            id: "plan".to_string(),
            name: "Plan".to_string(),
        });
    }
}

fn unique_node_id(title: &str, nodes: &[ProjectNode]) -> String {
    let base = title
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
    let base = if base.is_empty() { "task" } else { &base };
    let mut candidate = base.to_string();
    let mut suffix = 2usize;
    while nodes.iter().any(|node| node.id == candidate) {
        candidate = format!("{base}-{suffix}");
        suffix += 1;
    }
    candidate
}

fn mutate_catalog(
    todo_path: &Path,
    expected_revision: u64,
    mutation: impl FnOnce(&mut ProjectCatalog) -> Result<(), ProjectPlanError>,
) -> Result<u64, ApiError> {
    ProjectCatalog::update_file(todo_path, expected_revision, mutation)
        .map(|catalog| catalog.revision)
        .map_err(project_error)
}

fn project_error(error: ProjectPlanError) -> ApiError {
    match error {
        ProjectPlanError::RevisionConflict { .. } => ApiError::Conflict,
        ProjectPlanError::NotFound { .. } => ApiError::NotFound,
        ProjectPlanError::Validation(message) => ApiError::Unprocessable(message),
        other => ApiError::Internal(other.to_string()),
    }
}

fn validate_date(field: &str, value: Option<&str>) -> Result<(), ApiError> {
    if let Some(value) = value
        && NaiveDate::parse_from_str(value, "%Y-%m-%d").is_err()
    {
        return Err(ApiError::Unprocessable(format!(
            "{field} must be YYYY-MM-DD"
        )));
    }
    Ok(())
}

fn read_limited_body(req: &mut Request) -> Result<Vec<u8>, ApiError> {
    if req
        .body_length()
        .is_some_and(|length| length > MAX_PATCH_BYTES)
    {
        return Err(ApiError::TooLarge);
    }
    let mut body = Vec::new();
    req.as_reader()
        .take((MAX_PATCH_BYTES + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    if body.len() > MAX_PATCH_BYTES {
        return Err(ApiError::TooLarge);
    }
    Ok(body)
}

fn request_is_json(req: &Request) -> bool {
    req.headers().iter().any(|header| {
        header.field.equiv("Content-Type")
            && header
                .value
                .as_str()
                .split(';')
                .next()
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
    })
}

/// Serialize only the fields the editor needs. Catalog evidence, project
/// evidence IDs, and node source IDs are intentionally absent.
fn catalog_json(catalog: &ProjectCatalog) -> Result<Value> {
    serde_json::to_value(catalog.redacted_projection())
        .context("serializing redacted project catalog")
}

fn api_error(req: Request, error: ApiError) -> Result<()> {
    let (status, message) = match error {
        ApiError::BadRequest(message) => (400, message),
        ApiError::Conflict => (
            409,
            "project catalog changed; refresh and retry".to_string(),
        ),
        ApiError::NotFound => (404, "not found".to_string()),
        ApiError::TooLarge => (413, "request body too large".to_string()),
        ApiError::UnsupportedMediaType => (415, "expected application/json".to_string()),
        ApiError::Unprocessable(message) => (422, message),
        ApiError::Internal(message) => (500, message),
    };
    respond_json(req, status, &json!({ "error": message }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::project_plan::{EvidenceVisibility, NodeStatus, ProjectPlan, SourceEvidence};

    fn seeded_catalog(tag: &str) -> (std::path::PathBuf, ProjectCatalog) {
        let dir = std::env::temp_dir().join(format!(
            "tuxedo-serve-projects-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let todo_path = dir.join("todo.txt");
        std::fs::write(&todo_path, "Build evaluator +MedArena\n").unwrap();
        let mut project = ProjectPlan::stub("MedArena");
        project.id = "medarena".into();
        project.goal = "Ship an evaluator".into();
        project.lanes.push(ProjectLane {
            id: "research".into(),
            name: "Research".into(),
        });
        project.evidence_ids.push("notion-secret".into());
        project.nodes.push(ProjectNode {
            id: "rubric".into(),
            title: "Draft rubric".into(),
            lane_id: Some("research".into()),
            source_ids: vec!["notion-secret".into()],
            ..ProjectNode::default()
        });
        let catalog = ProjectCatalog {
            revision: 3,
            projects: vec![project],
            evidence: vec![SourceEvidence {
                id: "notion-secret".into(),
                provider: "notion".into(),
                account: Some("admin@sophont.med".into()),
                external_id: Some("page-secret".into()),
                url: Some("https://notion.example/secret".into()),
                title: "Confidential roadmap".into(),
                summary: "PRIVATE EVIDENCE EXCERPT".into(),
                visibility: EvidenceVisibility::Private,
                ..SourceEvidence::default()
            }],
            ..ProjectCatalog::default()
        };
        catalog.save(&todo_path).unwrap();
        (todo_path, catalog)
    }

    #[test]
    fn validates_dates_and_patch_limits() {
        assert!(validate_date("start", Some("2026-07-17")).is_ok());
        assert!(validate_date("start", Some("soon")).is_err());
        assert!(validate_date("start", None).is_ok());
    }

    #[test]
    fn lan_projection_redacts_integration_evidence() {
        let (_, catalog) = seeded_catalog("redaction");
        let body = catalog_json(&catalog).unwrap().to_string();
        assert!(body.contains("MedArena"));
        assert!(body.contains("Draft rubric"));
        assert!(!body.contains("notion-secret"));
        assert!(!body.contains("admin@sophont.med"));
        assert!(!body.contains("page-secret"));
        assert!(!body.contains("PRIVATE EVIDENCE EXCERPT"));
        assert!(!body.contains("notion.example"));
    }

    #[test]
    fn create_node_is_revision_checked_and_preserves_evidence() {
        let (todo_path, _) = seeded_catalog("create-node");
        let patch = NodePatch {
            revision: 3,
            title: "Run physician pilot".into(),
            lane_id: "research".into(),
            start: Some("2026-08-01".into()),
            end: Some("2026-08-14".into()),
            status: NodeStatus::Planned,
            depends_on: vec!["rubric".into()],
            proposal_state: None,
        };
        let (revision, node_id) = create_node(&todo_path, "medarena", patch).unwrap();
        assert_eq!(revision, 4);
        assert_eq!(node_id, "run-physician-pilot");
        let saved = ProjectCatalog::load(&todo_path).unwrap();
        let node = saved
            .project("medarena")
            .unwrap()
            .nodes
            .iter()
            .find(|node| node.id == node_id)
            .unwrap();
        assert_eq!(node.depends_on, vec!["rubric"]);
        assert_eq!(node.origin, NodeOrigin::Manual);
        assert_eq!(node.proposal_state, ProposalState::Accepted);
        assert_eq!(saved.evidence[0].summary, "PRIVATE EVIDENCE EXCERPT");

        let stale = NodePatch {
            revision: 3,
            title: "Stale write".into(),
            lane_id: "research".into(),
            start: None,
            end: None,
            status: NodeStatus::Planned,
            depends_on: Vec::new(),
            proposal_state: None,
        };
        assert!(matches!(
            create_node(&todo_path, "medarena", stale),
            Err(ApiError::Conflict)
        ));
    }

    #[test]
    fn project_patch_can_accept_suggestion_without_dropping_sources() {
        let (todo_path, _) = seeded_catalog("accept-project");
        let revision = patch_project(
            &todo_path,
            "medarena",
            ProjectPatch {
                revision: 3,
                goal: "Launch the physician-validated evaluator".into(),
                start: Some("2026-07-17".into()),
                target: Some("2026-09-30".into()),
                publish: true,
                proposal_state: Some(ProposalState::Accepted),
            },
        )
        .unwrap();
        assert_eq!(revision, 4);
        let saved = ProjectCatalog::load(&todo_path).unwrap();
        let project = saved.project("medarena").unwrap();
        assert!(project.publish);
        assert_eq!(project.goal, "Launch the physician-validated evaluator");
        assert_eq!(project.evidence_ids, vec!["notion-secret"]);
        assert_eq!(saved.evidence.len(), 1);
    }
}
