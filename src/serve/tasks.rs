//! Typed task-command bridge and HTTP adapter for the token-gated LAN UI.
//!
//! The HTTP worker never mutates `todo.txt` itself. Each request is sent to the
//! running TUI, which applies it through the same `Store` used by keyboard and
//! mouse actions. This keeps browser changes undoable and serializes them with
//! external-file reconciliation.

use std::io::Read;
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tiny_http::Request;

use super::{respond_json, respond_text};

const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_TEXT_CHARS: usize = 10_000;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

/// Complete browser-facing state. Mutations return a fresh snapshot so the
/// client never has to guess how indices moved after a tree operation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TaskSnapshot {
    pub revision: String,
    pub tasks: Vec<TaskView>,
    pub inbox: Vec<String>,
    pub combos: Vec<ComboView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskView {
    /// Absolute index in the live task store. It is valid only for `revision`.
    pub index: usize,
    /// Canonical editable task line without structural tabs or internal
    /// bookkeeping metadata.
    pub raw: String,
    pub depth: usize,
    pub done: bool,
    pub contexts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ComboView {
    /// Stable `ContextGroup::slug()` value used by the browser predicate.
    pub id: String,
    pub name: String,
}

/// One action for the running App to reconcile and apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskOperation {
    Snapshot,
    Add {
        text: String,
        parent_index: Option<usize>,
    },
    Edit {
        index: usize,
        text: String,
    },
    SetCompleted {
        index: usize,
        done: bool,
    },
    Delete {
        index: usize,
    },
    Indent {
        index: usize,
        parent_index: usize,
    },
    Outdent {
        index: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskCommandError {
    Conflict,
    NotFound,
    Invalid(String),
    Internal(String),
}

pub type TaskCommandResult = std::result::Result<TaskSnapshot, TaskCommandError>;

/// A single request/reply envelope. `expected_revision` is absent only for a
/// read or the temporary legacy `/add` form endpoint.
#[derive(Debug)]
pub struct TaskCommand {
    pub expected_revision: Option<String>,
    pub operation: TaskOperation,
    pub reply: SyncSender<TaskCommandResult>,
}

pub type TaskCommandSender = Sender<TaskCommand>;

pub fn command_channel() -> (TaskCommandSender, Receiver<TaskCommand>) {
    channel()
}

#[derive(Debug)]
enum ApiError {
    BadRequest(String),
    Conflict,
    NotFound,
    TooLarge,
    UnsupportedMediaType,
    Unprocessable(String),
    Unavailable(String),
    Timeout,
    Internal(String),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AddPayload {
    revision: String,
    text: String,
    #[serde(default)]
    parent_index: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EditPayload {
    revision: String,
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletionPayload {
    revision: String,
    done: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RevisionPayload {
    revision: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IndentPayload {
    revision: String,
    parent_index: usize,
}

pub(super) fn handle_snapshot(req: Request, commands: &TaskCommandSender) -> Result<()> {
    finish(
        req,
        dispatch(commands, None, TaskOperation::Snapshot).map(|snapshot| (200, snapshot)),
    )
}

pub(super) fn handle_create(mut req: Request, commands: &TaskCommandSender) -> Result<()> {
    let payload: AddPayload = match read_json(&mut req) {
        Ok(payload) => payload,
        Err(error) => return api_error(req, error),
    };
    if let Err(error) = validate_revision(&payload.revision) {
        return api_error(req, error);
    }
    let text = match validate_text(payload.text) {
        Ok(text) => text,
        Err(error) => return api_error(req, error),
    };
    finish(
        req,
        dispatch(
            commands,
            Some(payload.revision),
            TaskOperation::Add {
                text,
                parent_index: payload.parent_index,
            },
        )
        .map(|snapshot| (201, snapshot)),
    )
}

pub(super) fn handle_mutation(
    mut req: Request,
    commands: &TaskCommandSender,
    route: &str,
) -> Result<()> {
    let segments = route.trim_matches('/').split('/').collect::<Vec<_>>();
    let index = match segments.as_slice() {
        ["tasks", raw] | ["tasks", raw, _] => match raw.parse::<usize>() {
            Ok(index) => index,
            Err(_) => return api_error(req, ApiError::NotFound),
        },
        _ => return api_error(req, ApiError::NotFound),
    };

    let (revision, operation) = match segments.as_slice() {
        ["tasks", _] => {
            let payload: EditPayload = match read_json(&mut req) {
                Ok(payload) => payload,
                Err(error) => return api_error(req, error),
            };
            let text = match validate_text(payload.text) {
                Ok(text) => text,
                Err(error) => return api_error(req, error),
            };
            (payload.revision, TaskOperation::Edit { index, text })
        }
        ["tasks", _, "completion"] => {
            let payload: CompletionPayload = match read_json(&mut req) {
                Ok(payload) => payload,
                Err(error) => return api_error(req, error),
            };
            (
                payload.revision,
                TaskOperation::SetCompleted {
                    index,
                    done: payload.done,
                },
            )
        }
        ["tasks", _, "indent"] => {
            let payload: IndentPayload = match read_json(&mut req) {
                Ok(payload) => payload,
                Err(error) => return api_error(req, error),
            };
            (
                payload.revision,
                TaskOperation::Indent {
                    index,
                    parent_index: payload.parent_index,
                },
            )
        }
        ["tasks", _, "outdent"] => {
            let payload: RevisionPayload = match read_json(&mut req) {
                Ok(payload) => payload,
                Err(error) => return api_error(req, error),
            };
            (payload.revision, TaskOperation::Outdent { index })
        }
        _ => return api_error(req, ApiError::NotFound),
    };
    if let Err(error) = validate_revision(&revision) {
        return api_error(req, error);
    }
    finish(
        req,
        dispatch(commands, Some(revision), operation).map(|snapshot| (200, snapshot)),
    )
}

pub(super) fn handle_delete(
    mut req: Request,
    commands: &TaskCommandSender,
    route: &str,
) -> Result<()> {
    let segments = route.trim_matches('/').split('/').collect::<Vec<_>>();
    let ["tasks", raw] = segments.as_slice() else {
        return api_error(req, ApiError::NotFound);
    };
    let Ok(index) = raw.parse::<usize>() else {
        return api_error(req, ApiError::NotFound);
    };
    let payload: RevisionPayload = match read_json(&mut req) {
        Ok(payload) => payload,
        Err(error) => return api_error(req, error),
    };
    if let Err(error) = validate_revision(&payload.revision) {
        return api_error(req, error);
    }
    finish(
        req,
        dispatch(
            commands,
            Some(payload.revision),
            TaskOperation::Delete { index },
        )
        .map(|snapshot| (200, snapshot)),
    )
}

/// Compatibility bridge for older bookmarked clients that submit the original
/// form-encoded `/add` request. New clients use revision-checked `POST /tasks`.
pub(super) fn handle_legacy_add(mut req: Request, commands: &TaskCommandSender) -> Result<()> {
    if req
        .body_length()
        .is_some_and(|length| length > MAX_BODY_BYTES)
    {
        return api_error(req, ApiError::TooLarge);
    }
    let mut body = String::new();
    if let Err(error) = req
        .as_reader()
        .take((MAX_BODY_BYTES + 1) as u64)
        .read_to_string(&mut body)
    {
        return api_error(req, ApiError::BadRequest(error.to_string()));
    }
    if body.len() > MAX_BODY_BYTES {
        return api_error(req, ApiError::TooLarge);
    }
    let Some(text) = super::net::parse_form_text(&body) else {
        return api_error(req, ApiError::BadRequest("missing text".to_string()));
    };
    let text = match validate_text(text) {
        Ok(text) => text,
        Err(error) => return api_error(req, error),
    };
    match dispatch(
        commands,
        None,
        TaskOperation::Add {
            text,
            parent_index: None,
        },
    ) {
        Ok(_) => respond_text(req, 204, ""),
        Err(error) => api_error(req, error),
    }
}

fn dispatch(
    commands: &TaskCommandSender,
    expected_revision: Option<String>,
    operation: TaskOperation,
) -> std::result::Result<TaskSnapshot, ApiError> {
    let (reply, response) = sync_channel(1);
    commands
        .send(TaskCommand {
            expected_revision,
            operation,
            reply,
        })
        .map_err(|_| ApiError::Unavailable("task command channel closed".to_string()))?;
    match response.recv_timeout(COMMAND_TIMEOUT) {
        Ok(Ok(snapshot)) => Ok(snapshot),
        Ok(Err(TaskCommandError::Conflict)) => Err(ApiError::Conflict),
        Ok(Err(TaskCommandError::NotFound)) => Err(ApiError::NotFound),
        Ok(Err(TaskCommandError::Invalid(message))) => Err(ApiError::Unprocessable(message)),
        Ok(Err(TaskCommandError::Internal(message))) => Err(ApiError::Internal(message)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(ApiError::Timeout),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(ApiError::Unavailable(
            "task command reply disconnected".to_string(),
        )),
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(req: &mut Request) -> std::result::Result<T, ApiError> {
    if !request_is_json(req) {
        return Err(ApiError::UnsupportedMediaType);
    }
    if req
        .body_length()
        .is_some_and(|length| length > MAX_BODY_BYTES)
    {
        return Err(ApiError::TooLarge);
    }
    let mut body = Vec::new();
    req.as_reader()
        .take((MAX_BODY_BYTES + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    if body.len() > MAX_BODY_BYTES {
        return Err(ApiError::TooLarge);
    }
    serde_json::from_slice(&body).map_err(|error| ApiError::BadRequest(error.to_string()))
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

fn validate_text(text: String) -> std::result::Result<String, ApiError> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err(ApiError::Unprocessable(
            "task text cannot be empty".to_string(),
        ));
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(ApiError::Unprocessable(format!(
            "task text exceeds {MAX_TEXT_CHARS} characters"
        )));
    }
    if text
        .chars()
        .any(|character| matches!(character, '\n' | '\r' | '\t') || character == '\0')
    {
        return Err(ApiError::Unprocessable(
            "task text must be a single line".to_string(),
        ));
    }
    Ok(text)
}

fn validate_revision(revision: &str) -> std::result::Result<(), ApiError> {
    if revision.is_empty()
        || revision.len() > 128
        || revision.chars().any(char::is_whitespace)
        || revision.chars().any(char::is_control)
    {
        return Err(ApiError::BadRequest("invalid revision".to_string()));
    }
    Ok(())
}

fn finish(req: Request, result: std::result::Result<(u16, TaskSnapshot), ApiError>) -> Result<()> {
    match result {
        Ok((status, snapshot)) => {
            let value = serde_json::to_value(snapshot)
                .map_err(|error| anyhow::anyhow!("serializing task snapshot: {error}"))?;
            respond_json(req, status, &value)
        }
        Err(error) => api_error(req, error),
    }
}

fn api_error(req: Request, error: ApiError) -> Result<()> {
    let (status, message) = match error {
        ApiError::BadRequest(message) => (400, message),
        ApiError::Conflict => (409, "tasks changed; refresh and retry".to_string()),
        ApiError::NotFound => (404, "not found".to_string()),
        ApiError::TooLarge => (413, "request body too large".to_string()),
        ApiError::UnsupportedMediaType => (415, "expected application/json".to_string()),
        ApiError::Unprocessable(message) => (422, message),
        ApiError::Unavailable(message) => (503, message),
        ApiError::Timeout => (504, "task command timed out".to_string()),
        ApiError::Internal(message) => (500, message),
    };
    respond_json(req, status, &json!({ "error": message }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn validates_single_line_text() {
        assert_eq!(validate_text("  call Paul  ".into()).unwrap(), "call Paul");
        assert!(validate_text("".into()).is_err());
        assert!(validate_text("one\ntwo".into()).is_err());
        assert!(validate_text("one\ttwo".into()).is_err());
    }

    #[test]
    fn command_channel_round_trips_typed_snapshot() {
        let (tx, rx) = command_channel();
        let worker = std::thread::spawn(move || {
            let command = rx.recv().unwrap();
            assert_eq!(command.operation, TaskOperation::Snapshot);
            command
                .reply
                .send(Ok(TaskSnapshot {
                    revision: "abc".into(),
                    tasks: vec![TaskView {
                        index: 0,
                        raw: "call Paul @Paul".into(),
                        depth: 0,
                        done: false,
                        contexts: vec!["Paul".into()],
                    }],
                    ..TaskSnapshot::default()
                }))
                .unwrap();
        });
        let snapshot = dispatch(&tx, None, TaskOperation::Snapshot).unwrap();
        assert_eq!(snapshot.revision, "abc");
        assert_eq!(snapshot.tasks[0].contexts, vec!["Paul"]);
        worker.join().unwrap();
    }

    #[test]
    fn command_errors_map_to_http_api_errors() {
        let (tx, rx) = command_channel();
        let worker = std::thread::spawn(move || {
            let command = rx.recv().unwrap();
            command.reply.send(Err(TaskCommandError::Conflict)).unwrap();
        });
        assert!(matches!(
            dispatch(&tx, Some("old".into()), TaskOperation::Delete { index: 2 }),
            Err(ApiError::Conflict)
        ));
        worker.join().unwrap();
    }
}
