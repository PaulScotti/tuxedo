use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::project_plan::{
    NodeKind, NodeOrigin, NodeStatus, ProjectCatalog, ProjectNode, ProjectPlan, ProjectPlanError,
    ProjectStatus, ProposalState,
};
use crate::ui::project::{DisplayNode, DisplayStatus, ProjectDisplay};

use super::{App, Mode, ProjectEditTarget};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectFilterRow {
    pub name: String,
    pub count: usize,
    pub suggested: bool,
}

impl App {
    /// Merge task-derived project counts with durable catalog entries. This
    /// keeps accepted projects with no open tasks visible and surfaces
    /// catalog-only AI suggestions as `◇+project` rows for supervision.
    pub fn project_filter_rows(&self) -> Vec<ProjectFilterRow> {
        let mut rows = BTreeMap::<String, ProjectFilterRow>::new();
        for task in self.tasks().iter().filter(|task| !task.done) {
            for name in &task.projects {
                let key = name.to_ascii_lowercase();
                let row = rows.entry(key).or_insert_with(|| ProjectFilterRow {
                    name: name.clone(),
                    count: 0,
                    suggested: false,
                });
                row.count += 1;
            }
        }
        if let Ok(catalog) = self.load_project_catalog() {
            for project in catalog.projects {
                if project.proposal_state == ProposalState::Dismissed
                    || project.status == ProjectStatus::Archived
                {
                    continue;
                }
                let key = project.name.to_ascii_lowercase();
                let row = rows.entry(key).or_insert_with(|| ProjectFilterRow {
                    name: project.name.clone(),
                    count: 0,
                    suggested: project.proposal_state == ProposalState::Suggested,
                });
                // Explicit task spelling wins for accepted projects; a
                // suggestion keeps its catalog spelling and diamond marker.
                if project.proposal_state == ProposalState::Suggested {
                    row.name = project.name;
                    row.suggested = true;
                }
            }
        }
        let mut rows = rows.into_values().collect::<Vec<_>>();
        rows.sort_by(|left, right| {
            left.suggested
                .cmp(&right.suggested)
                .then_with(|| right.count.cmp(&left.count))
                .then_with(|| left.name.cmp(&right.name))
        });
        rows
    }

    pub(crate) fn project_names_for_navigation(&self) -> Vec<String> {
        self.project_filter_rows()
            .into_iter()
            .map(|row| row.name)
            .collect()
    }

    pub fn project_display_for_filter(&self) -> Option<ProjectDisplay> {
        let name = self.filter().project.as_deref()?;
        let catalog = self.load_project_catalog().ok()?;
        let plan = catalog
            .projects
            .iter()
            .find(|project| project.name.eq_ignore_ascii_case(name))?;
        Some(project_display(plan, catalog.revision))
    }

    pub fn project_display_for_dashboard(&self) -> Option<ProjectDisplay> {
        let project_id = self.project_dashboard.project.as_deref()?;
        let catalog = self.load_project_catalog().ok()?;
        let plan = catalog.project(project_id)?;
        Some(project_display(plan, catalog.revision))
    }

    pub fn open_project_dashboard(&mut self) {
        let Some(name) = self.filter().project.clone() else {
            self.flash("select a project first");
            return;
        };
        let catalog = match self.load_project_catalog() {
            Ok(catalog) => catalog,
            Err(error) => {
                self.flash(format!("project brief unavailable: {error}"));
                return;
            }
        };
        let Some(project) = catalog
            .projects
            .iter()
            .find(|project| project.name.eq_ignore_ascii_case(&name))
        else {
            self.flash(format!("project brief unavailable: +{name}"));
            return;
        };
        self.project_dashboard.project = Some(project.id.clone());
        self.project_dashboard.cursor = self
            .project_dashboard
            .cursor
            .min(project.nodes.len().saturating_sub(1));
        self.project_dashboard.scroll.set(0);
        self.project_dashboard.edit_target = None;
        self.mode = Mode::ProjectDashboard;
    }

    pub fn close_project_dashboard(&mut self) {
        self.project_dashboard.edit_target = None;
        self.draft_clear();
        self.mode = Mode::Normal;
    }

    pub fn project_dashboard_cursor(&self) -> usize {
        self.project_dashboard.cursor
    }

    pub fn set_project_dashboard_cursor(&mut self, cursor: usize) {
        let len = self
            .project_display_for_dashboard()
            .map_or(0, |project| project.nodes.len());
        self.project_dashboard.cursor = cursor.min(len.saturating_sub(1));
    }

    pub fn project_dashboard_step(&mut self, delta: i32) {
        let len = self
            .project_display_for_dashboard()
            .map_or(0, |project| project.nodes.len());
        if len == 0 {
            self.project_dashboard.cursor = 0;
            return;
        }
        let current = self.project_dashboard.cursor.min(len - 1) as i32;
        self.project_dashboard.cursor = (current + delta).rem_euclid(len as i32) as usize;
    }

    pub fn project_dashboard_scroll(&self) -> u16 {
        self.project_dashboard.scroll.get()
    }

    pub fn project_dashboard_scroll_cell(&self) -> &std::cell::Cell<u16> {
        &self.project_dashboard.scroll
    }

    pub fn begin_project_goal_edit(&mut self) {
        let Some(project) = self.project_display_for_dashboard() else {
            return;
        };
        self.project_dashboard.edit_target = Some(ProjectEditTarget::Goal);
        self.draft_set_insert(project.goal);
        self.mode = Mode::ProjectEdit;
    }

    pub fn begin_project_target_edit(&mut self) {
        let Some(project) = self.project_display_for_dashboard() else {
            return;
        };
        self.project_dashboard.edit_target = Some(ProjectEditTarget::Target);
        self.draft_set_insert(project.target.unwrap_or_default());
        self.mode = Mode::ProjectEdit;
    }

    pub fn begin_project_start_edit(&mut self) {
        let Some(project) = self.project_display_for_dashboard() else {
            return;
        };
        self.project_dashboard.edit_target = Some(ProjectEditTarget::Start);
        self.draft_set_insert(project.start.unwrap_or_default());
        self.mode = Mode::ProjectEdit;
    }

    pub fn begin_project_node_edit(&mut self) {
        let Some(node) = self.current_project_node() else {
            self.begin_project_node_add();
            return;
        };
        self.project_dashboard.edit_target = Some(ProjectEditTarget::NodeTitle(node.id));
        self.draft_set_insert(node.title);
        self.mode = Mode::ProjectEdit;
    }

    pub fn begin_project_node_start_edit(&mut self) {
        let Some(node) = self.current_project_node() else {
            return;
        };
        self.project_dashboard.edit_target = Some(ProjectEditTarget::NodeStart(node.id));
        self.draft_set_insert(node.start.unwrap_or_default());
        self.mode = Mode::ProjectEdit;
    }

    pub fn begin_project_node_end_edit(&mut self) {
        let Some(node) = self.current_project_node() else {
            return;
        };
        self.project_dashboard.edit_target = Some(ProjectEditTarget::NodeEnd(node.id));
        self.draft_set_insert(node.end.unwrap_or_default());
        self.mode = Mode::ProjectEdit;
    }

    pub fn begin_project_node_add(&mut self) {
        self.project_dashboard.edit_target = Some(ProjectEditTarget::NewNode);
        self.draft_set_insert(String::new());
        self.mode = Mode::ProjectEdit;
    }

    pub fn cancel_project_edit(&mut self) {
        self.project_dashboard.edit_target = None;
        self.draft_clear();
        self.mode = Mode::ProjectDashboard;
    }

    pub fn project_edit_label(&self) -> &'static str {
        match self.project_dashboard.edit_target {
            Some(ProjectEditTarget::Goal) => "EDIT BIG PICTURE",
            Some(ProjectEditTarget::Start) => "EDIT PROJECT START (YYYY-MM-DD)",
            Some(ProjectEditTarget::Target) => "EDIT TARGET (YYYY-MM-DD)",
            Some(ProjectEditTarget::NodeTitle(_)) => "EDIT SUBTASK",
            Some(ProjectEditTarget::NodeStart(_)) => "EDIT START (YYYY-MM-DD)",
            Some(ProjectEditTarget::NodeEnd(_)) => "EDIT END (YYYY-MM-DD)",
            Some(ProjectEditTarget::NewNode) => "ADD SUBTASK",
            None => "EDIT PROJECT",
        }
    }

    pub fn save_project_edit(&mut self) {
        let Some(target) = self.project_dashboard.edit_target.clone() else {
            self.cancel_project_edit();
            return;
        };
        let value = self.draft.text().trim().to_string();
        let result = match target {
            ProjectEditTarget::Goal => self.update_active_project(move |project| {
                project.goal = value;
                Ok(())
            }),
            ProjectEditTarget::Start => self.update_active_project(move |project| {
                project.start = (!value.is_empty()).then_some(value);
                Ok(())
            }),
            ProjectEditTarget::Target => self.update_active_project(move |project| {
                project.target = (!value.is_empty()).then_some(value);
                Ok(())
            }),
            ProjectEditTarget::NodeTitle(node_id) => {
                if value.is_empty() {
                    self.flash("subtask title cannot be empty");
                    return;
                }
                self.update_active_project(move |project| {
                    let node = find_node_mut(project, &node_id)?;
                    node.title = value;
                    Ok(())
                })
            }
            ProjectEditTarget::NodeStart(node_id) => self.update_active_project(move |project| {
                let node = find_node_mut(project, &node_id)?;
                node.start = (!value.is_empty()).then_some(value);
                Ok(())
            }),
            ProjectEditTarget::NodeEnd(node_id) => self.update_active_project(move |project| {
                let node = find_node_mut(project, &node_id)?;
                node.end = (!value.is_empty()).then_some(value);
                Ok(())
            }),
            ProjectEditTarget::NewNode => {
                if value.is_empty() {
                    self.flash("subtask title cannot be empty");
                    return;
                }
                self.update_active_project(move |project| {
                    project.nodes.push(ProjectNode {
                        id: new_node_id(project),
                        title: value,
                        status: NodeStatus::Planned,
                        origin: NodeOrigin::Manual,
                        proposal_state: ProposalState::Accepted,
                        ..ProjectNode::default()
                    });
                    Ok(())
                })
            }
        };
        if result {
            self.project_dashboard.edit_target = None;
            self.draft_clear();
            self.mode = Mode::ProjectDashboard;
            self.set_project_dashboard_cursor(self.project_dashboard.cursor);
        }
    }

    pub fn make_project_node_parallel(&mut self) {
        let Some(node) = self.current_project_node() else {
            return;
        };
        let node_id = node.id;
        if self.update_active_project(move |project| {
            find_node_mut(project, &node_id)?.depends_on.clear();
            Ok(())
        }) {
            self.flash("subtask is parallel");
        }
    }

    pub fn chain_project_node_after_previous(&mut self) {
        let cursor = self.project_dashboard.cursor;
        if cursor == 0 {
            self.flash("first subtask has no predecessor");
            return;
        }
        let Some(project) = self.project_display_for_dashboard() else {
            return;
        };
        let Some(node) = project.nodes.get(cursor) else {
            return;
        };
        let Some(previous) = project.nodes.get(cursor - 1) else {
            return;
        };
        let node_id = node.id.clone();
        let previous_id = previous.id.clone();
        if self.update_active_project(move |project| {
            find_node_mut(project, &node_id)?.depends_on = vec![previous_id];
            Ok(())
        }) {
            self.flash("subtask chained after previous");
        }
    }

    pub fn accept_project_suggestion(&mut self) {
        let Some(project) = self.project_display_for_dashboard() else {
            return;
        };
        if !project.suggested {
            self.flash("project is already accepted");
            return;
        }
        if self.update_active_project(|project| {
            project.proposal_state = ProposalState::Accepted;
            Ok(())
        }) {
            self.flash("project suggestion accepted");
        }
    }

    pub fn dismiss_project_suggestion(&mut self) {
        let Some(project) = self.project_display_for_dashboard() else {
            return;
        };
        if !project.suggested {
            self.flash("only suggested projects can be dismissed here");
            return;
        }
        if self.update_active_project(|project| {
            project.proposal_state = ProposalState::Dismissed;
            Ok(())
        }) {
            self.close_project_dashboard();
            self.set_project_filter(None);
            self.flash("project suggestion dismissed");
        }
    }

    pub fn accept_project_node_suggestion(&mut self) {
        let Some(node) = self.current_project_node() else {
            return;
        };
        if node.status != DisplayStatus::Suggested {
            self.flash("selected subtask is not a suggestion");
            return;
        }
        let node_id = node.id;
        if self.update_active_project(move |project| {
            let node = find_node_mut(project, &node_id)?;
            node.proposal_state = ProposalState::Accepted;
            if node.status == NodeStatus::Suggested {
                node.status = NodeStatus::Planned;
            }
            Ok(())
        }) {
            self.flash("subtask suggestion accepted");
        }
    }

    pub fn dismiss_project_node_suggestion(&mut self) {
        let Some(node) = self.current_project_node() else {
            return;
        };
        if node.status != DisplayStatus::Suggested {
            self.flash("selected subtask is not a suggestion");
            return;
        }
        let node_id = node.id;
        if self.update_active_project(move |project| {
            {
                let node = find_node_mut(project, &node_id)?;
                node.proposal_state = ProposalState::Dismissed;
                node.status = NodeStatus::Dismissed;
            }
            for dependent in &mut project.nodes {
                dependent
                    .depends_on
                    .retain(|dependency| dependency != &node_id);
            }
            Ok(())
        }) {
            self.set_project_dashboard_cursor(self.project_dashboard.cursor);
            self.flash("subtask suggestion dismissed");
        }
    }

    fn current_project_node(&self) -> Option<DisplayNode> {
        self.project_display_for_dashboard()?
            .nodes
            .get(self.project_dashboard.cursor)
            .cloned()
    }

    fn load_project_catalog(&self) -> Result<ProjectCatalog, ProjectPlanError> {
        let mut catalog = ProjectCatalog::load_or_default(&self.file_path, self.tasks())?;
        // A saved sidecar can lag a newly-created explicit +project. Merge a
        // conservative in-memory stub so the first click still has a
        // dashboard; the stub is persisted only if the user edits it.
        for stub in ProjectCatalog::from_tasks(self.tasks()).projects {
            if !catalog
                .projects
                .iter()
                .any(|project| project.name.eq_ignore_ascii_case(&stub.name))
            {
                catalog.projects.push(stub);
            }
        }
        Ok(catalog)
    }

    fn update_active_project(
        &mut self,
        edit: impl FnOnce(&mut ProjectPlan) -> Result<(), ProjectPlanError>,
    ) -> bool {
        let Some(project_id) = self.project_dashboard.project.clone() else {
            return false;
        };
        let catalog = match self.load_project_catalog() {
            Ok(catalog) => catalog,
            Err(error) => {
                self.flash(format!("project save failed: {error}"));
                return false;
            }
        };
        let Some(seed) = catalog.project(&project_id).cloned() else {
            self.flash("project save failed: project disappeared");
            return false;
        };
        let expected_revision = catalog.revision;
        let path = self.file_path.clone();
        match ProjectCatalog::update_file(&path, expected_revision, move |current| {
            if current.project(&project_id).is_none() {
                current.projects.push(seed);
            }
            let project =
                current
                    .project_mut(&project_id)
                    .ok_or_else(|| ProjectPlanError::NotFound {
                        kind: "project".to_string(),
                        id: project_id.clone(),
                    })?;
            edit(project)
        }) {
            Ok(_) => true,
            Err(ProjectPlanError::RevisionConflict { .. }) => {
                self.flash("project changed elsewhere; review and retry");
                false
            }
            Err(error) => {
                self.flash(format!("project save failed: {error}"));
                false
            }
        }
    }
}

fn project_display(project: &ProjectPlan, revision: u64) -> ProjectDisplay {
    let mut sources = project.evidence_ids.iter().collect::<HashSet<_>>();
    for node in &project.nodes {
        sources.extend(node.source_ids.iter());
    }
    ProjectDisplay {
        name: project.name.clone(),
        goal: project.goal.clone(),
        suggested: project.proposal_state == ProposalState::Suggested,
        start: project.start.clone(),
        target: project.target.clone(),
        source_count: sources.len(),
        revision,
        nodes: project
            .nodes
            .iter()
            .filter(|node| {
                node.proposal_state != ProposalState::Dismissed
                    && node.status != NodeStatus::Dismissed
            })
            .map(|node| DisplayNode {
                id: node.id.clone(),
                title: node.title.clone(),
                start: node.start.clone(),
                end: node.end.clone(),
                milestone: node.kind == NodeKind::Milestone,
                dependency_count: node.depends_on.len(),
                status: display_status(node),
            })
            .collect(),
    }
}

fn display_status(node: &ProjectNode) -> DisplayStatus {
    if node.proposal_state == ProposalState::Suggested || node.status == NodeStatus::Suggested {
        return DisplayStatus::Suggested;
    }
    match node.status {
        NodeStatus::Suggested => DisplayStatus::Suggested,
        NodeStatus::Planned => DisplayStatus::Planned,
        NodeStatus::Active => DisplayStatus::Active,
        NodeStatus::Blocked => DisplayStatus::Blocked,
        NodeStatus::Done => DisplayStatus::Done,
        NodeStatus::Dismissed => DisplayStatus::Skipped,
    }
}

fn find_node_mut<'a>(
    project: &'a mut ProjectPlan,
    node_id: &str,
) -> Result<&'a mut ProjectNode, ProjectPlanError> {
    project
        .nodes
        .iter_mut()
        .find(|node| node.id == node_id)
        .ok_or_else(|| ProjectPlanError::NotFound {
            kind: "node".to_string(),
            id: node_id.to_string(),
        })
}

fn new_node_id(project: &ProjectPlan) -> String {
    static FALLBACK: AtomicU64 = AtomicU64::new(0);
    let mut bytes = [0_u8; 8];
    let suffix = if getrandom::getrandom(&mut bytes).is_ok() {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    } else {
        format!(
            "{:x}{:x}",
            std::process::id(),
            FALLBACK.fetch_add(1, Ordering::Relaxed)
        )
    };
    let mut id = format!("node_{suffix}");
    while project.nodes.iter().any(|node| node.id == id) {
        id.push('x');
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::build_app;

    fn build_suggested_project() -> App {
        let mut app = build_app("uncategorized task\n");
        let mut project = ProjectPlan::stub("Future");
        project.proposal_state = ProposalState::Suggested;
        project.nodes.push(ProjectNode {
            id: "suggested_node".into(),
            title: "AI proposed next step".into(),
            status: NodeStatus::Suggested,
            origin: NodeOrigin::Ai,
            proposal_state: ProposalState::Suggested,
            ..ProjectNode::default()
        });
        project.nodes.push(ProjectNode {
            id: "dependent_node".into(),
            title: "Follow the reviewed suggestion".into(),
            depends_on: vec!["suggested_node".into()],
            ..ProjectNode::default()
        });
        ProjectCatalog {
            projects: vec![project],
            ..ProjectCatalog::default()
        }
        .save(&app.file_path)
        .expect("save suggested project fixture");
        app.set_project_filter(Some("Future".into()));
        app.open_project_dashboard();
        app
    }

    #[test]
    fn filter_rows_include_catalog_only_suggestion() {
        let app = build_app("one +Existing\n");
        let mut catalog = ProjectCatalog::from_tasks(app.tasks());
        let mut suggested = ProjectPlan::stub("Future");
        suggested.proposal_state = ProposalState::Suggested;
        catalog.projects.push(suggested);
        catalog
            .save(&app.file_path)
            .expect("save catalog-only project fixture");

        let rows = app.project_filter_rows();
        assert!(
            rows.iter()
                .any(|row| row.name == "Existing" && row.count == 1)
        );
        assert!(
            rows.iter()
                .any(|row| row.name == "Future" && row.count == 0 && row.suggested)
        );
    }

    #[test]
    fn project_edits_use_revision_checked_sidecar() {
        let mut app = build_app("one +Existing\n");
        app.set_project_filter(Some("Existing".into()));
        app.open_project_dashboard();
        app.begin_project_goal_edit();
        app.draft_set_insert("Ship the important outcome".into());
        app.save_project_edit();

        let catalog = ProjectCatalog::load(&app.file_path).expect("reload edited project");
        assert_eq!(catalog.projects[0].goal, "Ship the important outcome");
        assert_eq!(catalog.revision, 1);
        assert_eq!(app.mode, Mode::ProjectDashboard);
    }

    #[test]
    fn dependency_controls_are_sequential_or_parallel() {
        let mut app = build_app("one +Existing\n");
        let mut catalog = ProjectCatalog::from_tasks(app.tasks());
        catalog.projects[0].nodes = vec![
            ProjectNode {
                id: "a".into(),
                title: "A".into(),
                ..ProjectNode::default()
            },
            ProjectNode {
                id: "b".into(),
                title: "B".into(),
                ..ProjectNode::default()
            },
        ];
        catalog
            .save(&app.file_path)
            .expect("save dependency fixture");
        app.set_project_filter(Some("Existing".into()));
        app.open_project_dashboard();
        app.set_project_dashboard_cursor(1);
        app.chain_project_node_after_previous();
        let chained = ProjectCatalog::load(&app.file_path).expect("reload chained project");
        assert_eq!(chained.projects[0].nodes[1].depends_on, vec!["a"]);

        app.make_project_node_parallel();
        let parallel = ProjectCatalog::load(&app.file_path).expect("reload parallel project");
        assert!(parallel.projects[0].nodes[1].depends_on.is_empty());
    }

    #[test]
    fn suggested_project_and_node_can_be_accepted_independently() {
        let mut app = build_suggested_project();
        app.accept_project_node_suggestion();
        app.accept_project_suggestion();

        let catalog = ProjectCatalog::load(&app.file_path).expect("reload accepted suggestions");
        assert_eq!(catalog.revision, 2);
        assert_eq!(catalog.projects[0].proposal_state, ProposalState::Accepted);
        assert_eq!(
            catalog.projects[0].nodes[0].proposal_state,
            ProposalState::Accepted
        );
        assert_eq!(catalog.projects[0].nodes[0].status, NodeStatus::Planned);
    }

    #[test]
    fn dismissing_suggestions_removes_them_from_the_supervised_views() {
        let mut app = build_suggested_project();
        app.dismiss_project_node_suggestion();
        assert_eq!(
            app.project_display_for_dashboard()
                .expect("dashboard stays open")
                .nodes
                .len(),
            1
        );

        app.dismiss_project_suggestion();
        let catalog = ProjectCatalog::load(&app.file_path).expect("reload dismissed suggestions");
        assert_eq!(catalog.revision, 2);
        assert_eq!(catalog.projects[0].proposal_state, ProposalState::Dismissed);
        assert_eq!(catalog.projects[0].nodes[0].status, NodeStatus::Dismissed);
        assert!(catalog.projects[0].nodes[1].depends_on.is_empty());
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.filter().project, None);
        assert!(app.project_filter_rows().is_empty());
    }
}
