//! Non-blocking TUI orchestration for AI project classification.

use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;

use crate::core::{ProjectBatchOutcome, TagOutcome};

use super::App;

pub(crate) struct PendingAiProject {
    expected_abs: usize,
    expected_raw: String,
    result: Receiver<Result<Option<String>, String>>,
}

pub(crate) struct PendingAiProjectBatch {
    expected: Vec<(usize, String)>,
    result: Receiver<Result<Vec<crate::ai_project::Assignment>, String>>,
}

pub(crate) struct PendingAiPortfolioRefresh {
    expected_revision: u64,
    result: Receiver<Result<crate::ai_project::PortfolioProposal, String>>,
}

impl App {
    /// Start project classification for one newly-created task. Explicit
    /// projects always win, and the network work runs off-thread.
    pub(crate) fn start_ai_project_for(&mut self, abs: usize) -> Result<bool, String> {
        let settings = self.prefs.ai_project.clone();
        if !settings.enabled {
            return Ok(false);
        }
        let Some(task) = self.store.tasks().get(abs) else {
            return Ok(false);
        };
        if !task.projects.is_empty() {
            return Ok(false);
        }
        let task_body = crate::ai_project::classification_text(task);
        if task_body.trim().is_empty() {
            return Ok(false);
        }
        std::env::var("OPENAI_API_KEY")
            .map_err(|_| "AI project unavailable: OPENAI_API_KEY is not set".to_string())?;

        let expected_raw = task.raw.clone();
        let existing_projects =
            crate::ai_project::project_names_for_file(self.store.tasks(), self.store.file_path());
        let (tx, rx) = channel();
        thread::spawn(move || {
            let result = crate::ai_project::classify(&settings, &task_body, &existing_projects);
            let _ = tx.send(result);
        });
        self.ai_project_jobs.push(PendingAiProject {
            expected_abs: abs,
            expected_raw,
            result: rx,
        });
        Ok(true)
    }

    /// Drain completed project classifications. Returns true when a flash or
    /// task changed and the TUI should redraw.
    pub fn poll_ai_projects(&mut self) -> bool {
        let mut changed = false;
        let mut index = 0;
        while index < self.ai_project_jobs.len() {
            let received = match self.ai_project_jobs[index].result.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    Some(Err("AI project worker disconnected".to_string()))
                }
            };
            let Some(result) = received else {
                index += 1;
                continue;
            };
            let pending = self.ai_project_jobs.remove(index);
            changed |=
                self.apply_ai_project_result(pending.expected_abs, &pending.expected_raw, result);
        }
        let batch_changed = self.poll_ai_project_batch();
        let portfolio_changed = self.poll_ai_portfolio_refresh();
        changed | batch_changed | portfolio_changed
    }

    /// Ask Terra to review the accepted portfolio, live tasks, and the short
    /// private integration summaries already stored in the catalog. The
    /// worker never writes; completion only stages reviewable suggestions.
    pub fn refresh_project_portfolio_with_ai(&mut self) {
        if self.ai_portfolio_refresh.is_some() {
            self.flash("AI portfolio refresh already running");
            return;
        }
        let settings = self.prefs.ai_project.clone();
        if !settings.enabled {
            self.flash("AI projects disabled; set ai_project = true");
            return;
        }
        if std::env::var("OPENAI_API_KEY").is_err() {
            self.flash("AI portfolio unavailable: OPENAI_API_KEY is not set");
            return;
        }

        let todo_path = self.store.file_path().to_path_buf();
        let catalog = match crate::project_plan::ProjectCatalog::load_or_default(
            &todo_path,
            self.store.tasks(),
        ) {
            Ok(catalog) => catalog,
            Err(error) => {
                self.flash(format!("AI portfolio unavailable: {error}"));
                return;
            }
        };
        if !crate::project_plan::path_for(&todo_path).exists()
            && let Err(error) = catalog.save(&todo_path)
        {
            self.flash(format!("AI portfolio unavailable: {error}"));
            return;
        }

        let expected_revision = catalog.revision;
        let tasks = self.store.tasks().to_vec();
        let today = self.store.today().to_string();
        let (tx, rx) = channel();
        thread::spawn(move || {
            let result =
                crate::ai_project::propose_portfolio(&settings, &catalog, &tasks, &today, &[]);
            let _ = tx.send(result);
        });
        self.ai_portfolio_refresh = Some(PendingAiPortfolioRefresh {
            expected_revision,
            result: rx,
        });
        self.flash("Terra reviewing projects, timelines, and source context...");
    }

    /// Ask Terra to organize every currently projectless live task as one
    /// coherent taxonomy. Invoked explicitly from the command palette; future
    /// tasks continue to use the lightweight per-task path.
    pub fn organize_projects_with_ai(&mut self) {
        if self.ai_project_batch.is_some() {
            self.flash("AI project organizer already running");
            return;
        }
        let settings = self.prefs.ai_project.clone();
        if !settings.enabled {
            self.flash("AI projects disabled; set ai_project = true");
            return;
        }
        if std::env::var("OPENAI_API_KEY").is_err() {
            self.flash("AI project unavailable: OPENAI_API_KEY is not set");
            return;
        }
        let tasks = self
            .store
            .tasks()
            .iter()
            .enumerate()
            .filter(|(_, task)| !task.done && task.projects.is_empty())
            .filter_map(|(id, task)| {
                let body = crate::ai_project::classification_text(task);
                (!body.trim().is_empty()).then_some(crate::ai_project::TaskInput { id, body })
            })
            .collect::<Vec<_>>();
        if tasks.is_empty() {
            self.flash("all live tasks already have projects");
            return;
        }
        let expected = tasks
            .iter()
            .filter_map(|task| {
                self.store
                    .tasks()
                    .get(task.id)
                    .map(|current| (task.id, current.raw.clone()))
            })
            .collect::<Vec<_>>();
        let existing_projects =
            crate::ai_project::project_names_for_file(self.store.tasks(), self.store.file_path());
        let count = tasks.len();
        let (tx, rx) = channel();
        thread::spawn(move || {
            let result = crate::ai_project::plan_existing(&settings, &tasks, &existing_projects);
            let _ = tx.send(result);
        });
        self.ai_project_batch = Some(PendingAiProjectBatch {
            expected,
            result: rx,
        });
        self.flash(format!("AI organizing {count} projectless tasks..."));
    }

    fn poll_ai_project_batch(&mut self) -> bool {
        let received = match self.ai_project_batch.as_ref() {
            Some(pending) => match pending.result.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    Some(Err("AI project organizer disconnected".to_string()))
                }
            },
            None => return false,
        };
        let Some(result) = received else {
            return false;
        };
        let pending = self
            .ai_project_batch
            .take()
            .expect("batch exists while receiving its result");
        self.apply_ai_project_batch_result(&pending.expected, result)
    }

    fn poll_ai_portfolio_refresh(&mut self) -> bool {
        let received = match self.ai_portfolio_refresh.as_ref() {
            Some(pending) => match pending.result.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    Some(Err("AI portfolio worker disconnected".to_string()))
                }
            },
            None => return false,
        };
        let Some(result) = received else {
            return false;
        };
        let pending = self
            .ai_portfolio_refresh
            .take()
            .expect("portfolio refresh exists while receiving its result");
        self.apply_ai_portfolio_result(pending.expected_revision, result)
    }

    fn apply_ai_portfolio_result(
        &mut self,
        expected_revision: u64,
        result: Result<crate::ai_project::PortfolioProposal, String>,
    ) -> bool {
        if !self.prefs.ai_project.enabled {
            return false;
        }
        let proposal = match result {
            Ok(proposal) => proposal,
            Err(error) => {
                self.flash(format!("AI portfolio refresh failed: {}", concise(&error)));
                return true;
            }
        };
        let path = self.store.file_path().to_path_buf();
        let current = match crate::project_plan::ProjectCatalog::load(&path) {
            Ok(catalog) => catalog,
            Err(error) => {
                self.flash(format!("AI portfolio refresh failed: {error}"));
                return true;
            }
        };
        if current.revision != expected_revision {
            self.flash("project portfolio changed; run AI refresh again");
            return true;
        }
        let mut preview = current;
        let preview_report = match crate::ai_project::stage_portfolio(&mut preview, &proposal, &[])
        {
            Ok(report) => report,
            Err(error) => {
                self.flash(format!(
                    "AI portfolio proposal invalid: {}",
                    concise(&error)
                ));
                return true;
            }
        };
        if !preview_report.changed() {
            self.flash("Terra found no new portfolio suggestions");
            return true;
        }

        let mut committed = crate::ai_project::PortfolioStageReport::default();
        match crate::project_plan::ProjectCatalog::update_file(
            &path,
            expected_revision,
            |catalog| {
                committed = crate::ai_project::stage_portfolio(catalog, &proposal, &[])
                    .map_err(crate::project_plan::ProjectPlanError::Validation)?;
                Ok(())
            },
        ) {
            Ok(_) => {
                self.flash(format!(
                    "Terra staged {} projects and {} timeline nodes",
                    committed.suggested_projects, committed.suggested_nodes
                ));
            }
            Err(crate::project_plan::ProjectPlanError::RevisionConflict { .. }) => {
                self.flash("project portfolio changed; run AI refresh again");
            }
            Err(error) => self.flash(format!("AI portfolio refresh failed: {error}")),
        }
        true
    }

    fn apply_ai_project_batch_result(
        &mut self,
        expected: &[(usize, String)],
        result: Result<Vec<crate::ai_project::Assignment>, String>,
    ) -> bool {
        if !self.prefs.ai_project.enabled {
            return false;
        }
        let plan = match result {
            Ok(plan) => plan,
            Err(error) => {
                self.flash(format!("AI project organizer failed: {}", concise(&error)));
                return true;
            }
        };
        let assignments = plan
            .iter()
            .filter_map(|assignment| {
                let project = assignment.project.as_ref()?;
                let expected_raw = expected
                    .iter()
                    .find(|(abs, _)| *abs == assignment.id)
                    .map(|(_, raw)| raw)?;
                let current = self.store.tasks().get(assignment.id)?;
                (current.raw == *expected_raw && current.projects.is_empty())
                    .then_some((assignment.id, project.clone()))
            })
            .collect::<Vec<_>>();
        let project_count = assignments
            .iter()
            .map(|(_, project)| project)
            .collect::<std::collections::HashSet<_>>()
            .len();
        match self.store.add_projects_bulk(&assignments) {
            ProjectBatchOutcome::Applied { count } => {
                self.recompute_visible();
                self.clamp_cursor();
                self.flash(format!(
                    "AI organized {count} tasks across {project_count} projects"
                ));
                true
            }
            ProjectBatchOutcome::Nothing => {
                self.flash("AI project plan made no changes");
                true
            }
            ProjectBatchOutcome::Aborted(reconcile) => {
                self.handle_reconcile_abort(reconcile);
                true
            }
            ProjectBatchOutcome::Error(error) => {
                self.flash(format!("AI project organizer failed: {error}"));
                true
            }
        }
    }

    fn apply_ai_project_result(
        &mut self,
        expected_abs: usize,
        expected_raw: &str,
        result: Result<Option<String>, String>,
    ) -> bool {
        if !self.prefs.ai_project.enabled {
            return false;
        }
        let project = match result {
            Ok(Some(project)) => project,
            Ok(None) => {
                self.flash("AI project: no confident match");
                return true;
            }
            Err(error) => {
                self.flash(format!("AI project failed: {}", concise(&error)));
                return true;
            }
        };

        let target = self
            .store
            .tasks()
            .get(expected_abs)
            .filter(|task| task.raw == expected_raw)
            .map(|_| expected_abs)
            .or_else(|| {
                let mut matches = self
                    .store
                    .tasks()
                    .iter()
                    .enumerate()
                    .filter(|(_, task)| task.raw == expected_raw);
                let first = matches.next().map(|(abs, _)| abs);
                if matches.next().is_none() {
                    first
                } else {
                    None
                }
            });
        let Some(abs) = target else {
            // The task was edited/deleted while classification was running.
            return false;
        };
        if !self.store.tasks()[abs].projects.is_empty() {
            // A user-added project landed while the request was in flight.
            return false;
        }

        match self.store.add_project(abs, &project) {
            TagOutcome::Added { abs, name } => {
                self.after_mutation(abs);
                self.flash(format!("AI project: +{name}"));
                true
            }
            TagOutcome::Aborted(reconcile) => {
                self.handle_reconcile_abort(reconcile);
                true
            }
            TagOutcome::InvalidName => {
                self.flash("AI project failed: invalid project name");
                true
            }
            TagOutcome::Error(error) => {
                self.flash(format!("AI project failed: {error}"));
                true
            }
            TagOutcome::Removed { .. } | TagOutcome::Unchanged | TagOutcome::OutOfRange => false,
        }
    }
}

fn concise(message: &str) -> String {
    const LIMIT: usize = 120;
    let mut chars = message.chars();
    let shortened: String = chars.by_ref().take(LIMIT).collect();
    if chars.next().is_some() {
        format!("{shortened}…")
    } else {
        shortened
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::app::test_support::build_app;

    #[test]
    fn disabled_classifier_does_not_start() {
        let mut app = build_app("Review candidate packet\n");
        assert!(
            !app.start_ai_project_for(0)
                .expect("disabled classifier should be a no-op")
        );
        assert!(app.ai_project_jobs.is_empty());
    }

    #[test]
    fn completed_classification_adds_project_without_changing_context() {
        let mut app = build_app("Review candidate packet @Paul\n");
        app.prefs.ai_project.enabled = true;
        let raw = app.tasks()[0].raw.clone();

        assert!(app.apply_ai_project_result(0, &raw, Ok(Some("Hiring".into()))));

        assert_eq!(app.tasks()[0].projects, vec!["Hiring"]);
        assert_eq!(app.tasks()[0].contexts, vec!["Paul"]);
        assert_eq!(app.flash_active(), Some("AI project: +Hiring"));
    }

    #[test]
    fn explicit_project_wins_over_in_flight_result() {
        let mut app = build_app("Read paper +Papers @Paul\n");
        app.prefs.ai_project.enabled = true;
        let raw = app.tasks()[0].raw.clone();

        assert!(!app.apply_ai_project_result(0, &raw, Ok(Some("JournalClub".into()))));

        assert_eq!(app.tasks()[0].projects, vec!["Papers"]);
    }

    #[test]
    fn edited_task_does_not_receive_stale_result() {
        let mut app = build_app("Review candidate packet @Paul\n");
        app.prefs.ai_project.enabled = true;

        assert!(!app.apply_ai_project_result(0, "old task text @Paul", Ok(Some("Hiring".into()))));
        assert!(app.tasks()[0].projects.is_empty());
    }

    #[test]
    fn long_errors_are_bounded_for_the_status_line() {
        let message = "x".repeat(200);
        let shortened = concise(&message);
        assert_eq!(shortened.chars().count(), 121);
        assert!(shortened.ends_with('…'));
    }

    #[test]
    fn batch_result_applies_only_to_unchanged_projectless_tasks() {
        let mut app = build_app("Review candidate @Paul\nRead paper +Papers @Paul\n");
        app.prefs.ai_project.enabled = true;
        let expected = vec![
            (0, app.tasks()[0].raw.clone()),
            (1, app.tasks()[1].raw.clone()),
        ];
        let plan = vec![
            crate::ai_project::Assignment {
                id: 0,
                project: Some("Hiring".into()),
            },
            crate::ai_project::Assignment {
                id: 1,
                project: Some("JournalClub".into()),
            },
        ];

        assert!(app.apply_ai_project_batch_result(&expected, Ok(plan)));

        assert_eq!(app.tasks()[0].projects, vec!["Hiring"]);
        assert_eq!(app.tasks()[1].projects, vec!["Papers"]);
        assert_eq!(
            app.flash_active(),
            Some("AI organized 1 tasks across 1 projects")
        );
    }

    #[test]
    fn portfolio_result_stages_suggestions_without_changing_tasks() {
        let mut app = build_app("Define rubric +MedMarks @Paul\n");
        app.prefs.ai_project.enabled = true;
        let catalog = crate::project_plan::ProjectCatalog::from_tasks(app.tasks());
        catalog.save(&app.file_path).unwrap();
        let proposal = crate::ai_project::PortfolioProposal {
            projects: vec![crate::ai_project::ProposedProject {
                name: "MedMarks".into(),
                goal: "Build a trusted medical-model benchmark.".into(),
                start: "2026-05-06".into(),
                target: "2026-06-01".into(),
                lanes: vec![crate::ai_project::ProposedLane {
                    id: "evaluation".into(),
                    name: "Evaluation".into(),
                }],
                nodes: vec![crate::ai_project::ProposedNode {
                    id: "validate-rubric".into(),
                    kind: crate::project_plan::NodeKind::Task,
                    title: "Validate the clinical rubric".into(),
                    lane_id: "evaluation".into(),
                    start: "2026-05-06".into(),
                    end: "2026-05-12".into(),
                    depends_on: Vec::new(),
                    evidence_ids: Vec::new(),
                }],
                evidence_ids: Vec::new(),
            }],
        };

        assert!(app.apply_ai_portfolio_result(catalog.revision, Ok(proposal)));

        let saved = crate::project_plan::ProjectCatalog::load(&app.file_path).unwrap();
        assert_eq!(saved.revision, 1);
        assert_eq!(saved.projects[0].nodes.len(), 1);
        assert_eq!(
            saved.projects[0].nodes[0].proposal_state,
            crate::project_plan::ProposalState::Suggested
        );
        assert_eq!(app.tasks()[0].projects, vec!["MedMarks"]);
        assert_eq!(
            app.flash_active(),
            Some("Terra staged 0 projects and 1 timeline nodes")
        );
    }

    #[test]
    fn stale_portfolio_result_never_overwrites_newer_catalog() {
        let mut app = build_app("Define rubric +MedMarks @Paul\n");
        app.prefs.ai_project.enabled = true;
        let mut catalog = crate::project_plan::ProjectCatalog::from_tasks(app.tasks());
        catalog.revision = 2;
        catalog.save(&app.file_path).unwrap();

        assert!(app.apply_ai_portfolio_result(
            1,
            Ok(crate::ai_project::PortfolioProposal {
                projects: Vec::new()
            })
        ));

        assert_eq!(
            crate::project_plan::ProjectCatalog::load(&app.file_path)
                .unwrap()
                .revision,
            2
        );
        assert_eq!(
            app.flash_active(),
            Some("project portfolio changed; run AI refresh again")
        );
    }
}
