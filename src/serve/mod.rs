//! In-TUI task workspace: a small token-gated HTTP endpoint exposing a responsive
//! PWA on the local network. Bound lazily — the first time the user
//! presses the share key the TUI calls [`start`], which binds a
//! listener, spawns a background thread for the accept loop, and
//! returns a [`ShareInfo`] for the QR overlay to render.
//!
//! Architecture: the server never touches `todo.txt` directly. Reads and
//! mutations cross a typed command channel into the running TUI, which applies
//! them through its durable Store. Browser changes therefore share undo,
//! reconciliation, and hierarchy semantics with terminal actions.
//!
//! Access is gated by a 64-character token embedded in the URL path
//! (`/t/<token>/...`). The token is generated once and persisted in
//! the user's `config.toml` so a phone bookmark survives a relaunch.

use std::sync::Arc;
use std::thread;

use anyhow::{Context, Result, anyhow};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

pub mod assets;
pub mod net;
pub mod qr;
pub mod tasks;

/// Public-facing handle returned to the TUI after a successful bind.
/// Contains the rendered QR text and the URL so the share overlay can
/// paint without re-running the network discovery on every frame.
#[derive(Debug, Clone)]
pub struct ShareInfo {
    pub url: String,
    pub qr: String,
    pub token: String,
    pub port: u16,
}

/// Bind the task workspace on `port` (or an OS-assigned port if 0),
/// gate it on `token`, and spawn a detached thread running the accept
/// loop. Returns a [`ShareInfo`] describing the URL the phone should
/// hit and a Unicode-block QR rendering of it.
///
/// The accept thread is detached: when the parent process exits, the
/// OS reaps it. There is no explicit shutdown — the server has no
/// state to flush, and the TUI controls its own lifetime.
pub fn start(token: String, port: u16, commands: tasks::TaskCommandSender) -> Result<ShareInfo> {
    let bind = format!("0.0.0.0:{port}");
    let server = Server::http(bind.as_str()).map_err(|e| anyhow!("bind {bind} failed: {e}"))?;
    let actual_port = match server.server_addr() {
        tiny_http::ListenAddr::IP(addr) => addr.port(),
        other => return Err(anyhow!("unexpected listen address: {other:?}")),
    };
    let lan_ip = net::discover_lan_ip();
    let url = format!("http://{lan_ip}:{actual_port}/t/{token}/");
    let qr = qr::render(&url).context("rendering QR")?;

    // Move the token and command sender into the worker. The sender is cheap to
    // clone and leaves all durable state owned by the TUI thread.
    let token_arc: Arc<str> = Arc::from(token.as_str());
    thread::Builder::new()
        .name("tuxedo-browser-workspace".into())
        .spawn(move || {
            for request in server.incoming_requests() {
                if let Err(e) = handle(request, &token_arc, &commands) {
                    eprintln!("tuxedo browser workspace: request error: {e}");
                }
            }
        })
        .context("spawning browser-workspace thread")?;

    Ok(ShareInfo {
        url,
        qr,
        token,
        port: actual_port,
    })
}

fn handle(req: Request, token: &str, commands: &tasks::TaskCommandSender) -> Result<()> {
    // Public assets first — these don't need the token because PWA installers
    // fetch them from a separate origin context that may omit the token path.
    match (req.method(), req.url()) {
        (Method::Get, "/manifest.webmanifest") => {
            return respond(
                req,
                200,
                "application/manifest+json; charset=utf-8",
                assets::MANIFEST.as_bytes().to_vec(),
            );
        }
        (Method::Get, "/icon.svg") => {
            return respond(
                req,
                200,
                "image/svg+xml; charset=utf-8",
                assets::ICON_SVG.as_bytes().to_vec(),
            );
        }
        (Method::Get, "/style.css") => {
            return respond(
                req,
                200,
                "text/css; charset=utf-8",
                assets::STYLE_CSS.as_bytes().to_vec(),
            );
        }
        (Method::Get, "/app.js") => {
            return respond(
                req,
                200,
                "text/javascript; charset=utf-8",
                assets::APP_JS.as_bytes().to_vec(),
            );
        }
        _ => {}
    }

    let path = req.url().to_string();
    let Some(rest) = strip_token_prefix(&path, token) else {
        return respond(req, 404, "text/plain; charset=utf-8", b"not found".to_vec());
    };

    match (req.method().clone(), rest.as_str()) {
        (Method::Get, "") => redirect(req, &format!("/t/{token}/")),
        (Method::Get, "/") => respond(
            req,
            200,
            "text/html; charset=utf-8",
            assets::INDEX_HTML.as_bytes().to_vec(),
        ),
        (Method::Get, "/manifest.webmanifest") => respond(
            req,
            200,
            "application/manifest+json; charset=utf-8",
            assets::MANIFEST.as_bytes().to_vec(),
        ),
        (Method::Get, "/tasks") => tasks::handle_snapshot(req, commands),
        (Method::Post, "/tasks") => tasks::handle_create(req, commands),
        (Method::Post, "/add") => tasks::handle_legacy_add(req, commands),
        (Method::Post | Method::Patch, path) if path.starts_with("/tasks/") => {
            tasks::handle_mutation(req, commands, path)
        }
        (Method::Delete, path) if path.starts_with("/tasks/") => {
            tasks::handle_delete(req, commands, path)
        }
        _ => respond(req, 404, "text/plain; charset=utf-8", b"not found".to_vec()),
    }
}

/// Match the `/t/<token>/...` prefix in constant time. Returns the remainder
/// after the token when it matches; every malformed or mismatched shape is the
/// same `None`, keeping the public 404 response indistinguishable.
fn strip_token_prefix(path: &str, token: &str) -> Option<String> {
    let rest = path.strip_prefix("/t/")?;
    let (candidate, tail) = match rest.split_once('/') {
        Some((candidate, tail)) => (candidate, format!("/{tail}")),
        None => (rest, String::new()),
    };
    net::ct_eq(candidate, token).then_some(tail)
}

fn respond(req: Request, status: u16, content_type: &str, body: Vec<u8>) -> Result<()> {
    let headers = response_headers(content_type)?;
    let len = body.len();
    let cursor = std::io::Cursor::new(body);
    let response = Response::new(StatusCode(status), headers, cursor, Some(len), None);
    req.respond(response).context("writing response")
}

fn redirect(req: Request, location: &str) -> Result<()> {
    let mut headers = response_headers("text/plain; charset=utf-8")?;
    headers.push(header("Location", location)?);
    let response = Response::new(
        StatusCode(308),
        headers,
        std::io::Cursor::new(Vec::new()),
        Some(0),
        None,
    );
    req.respond(response).context("writing redirect response")
}

fn response_headers(content_type: &str) -> Result<Vec<Header>> {
    let mut headers = vec![header("Content-Type", content_type)?];
    headers.push(header("Cache-Control", "no-store")?);
    headers.push(header("Referrer-Policy", "no-referrer")?);
    headers.push(header("X-Content-Type-Options", "nosniff")?);
    headers.push(header("X-Frame-Options", "DENY")?);
    headers.push(header("Cross-Origin-Resource-Policy", "same-origin")?);
    headers.push(header(
        "Content-Security-Policy",
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; manifest-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'",
    )?);
    Ok(headers)
}

pub(super) fn respond_json(req: Request, status: u16, value: &serde_json::Value) -> Result<()> {
    let body = serde_json::to_vec(value).context("serializing JSON response")?;
    respond(req, status, "application/json; charset=utf-8", body)
}

pub(super) fn respond_text(req: Request, status: u16, body: &str) -> Result<()> {
    respond(
        req,
        status,
        "text/plain; charset=utf-8",
        body.as_bytes().to_vec(),
    )
}

fn header(name: &str, value: &str) -> Result<Header> {
    Header::from_bytes(name.as_bytes(), value.as_bytes())
        .map_err(|_| anyhow!("invalid response header {name}"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::mpsc::Receiver;

    fn http_request(
        port: u16,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: &str,
    ) -> String {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len(),
        )
        .unwrap();
        if let Some(content_type) = content_type {
            write!(stream, "Content-Type: {content_type}\r\n").unwrap();
        }
        write!(stream, "\r\n{body}").unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    fn http_get(port: u16, path: &str) -> String {
        http_request(port, "GET", path, None, "")
    }

    fn response_body(response: &str) -> &str {
        response.split_once("\r\n\r\n").unwrap().1
    }

    fn snapshot(revision: &str) -> tasks::TaskSnapshot {
        tasks::TaskSnapshot {
            revision: revision.to_string(),
            tasks: vec![tasks::TaskView {
                index: 0,
                raw: "Call Paul @Paul".to_string(),
                depth: 0,
                done: false,
                contexts: vec!["Paul".to_string()],
            }],
            inbox: vec!["Review capture".to_string()],
            combos: vec![
                tasks::ComboView {
                    id: "work".to_string(),
                    name: "Work".to_string(),
                },
                tasks::ComboView {
                    id: "paul-personal".to_string(),
                    name: "Paul+Personal".to_string(),
                },
            ],
        }
    }

    fn start_with_worker(
        worker: impl FnOnce(Receiver<tasks::TaskCommand>) + Send + 'static,
    ) -> (ShareInfo, String, std::thread::JoinHandle<()>) {
        let (sender, receiver) = tasks::command_channel();
        let worker = std::thread::spawn(move || worker(receiver));
        let token = net::generate_token().unwrap();
        let info = start(token.clone(), 0, sender).unwrap();
        (info, token, worker)
    }

    fn answer(
        receiver: &Receiver<tasks::TaskCommand>,
        expected_revision: Option<&str>,
        expected_operation: tasks::TaskOperation,
        next_revision: &str,
    ) {
        let command = receiver.recv().unwrap();
        assert_eq!(command.expected_revision.as_deref(), expected_revision);
        assert_eq!(command.operation, expected_operation);
        command.reply.send(Ok(snapshot(next_revision))).unwrap();
    }

    #[test]
    fn strip_token_prefix_matches_exact() {
        let token = "a".repeat(64);
        assert_eq!(
            strip_token_prefix(&format!("/t/{token}/"), &token).as_deref(),
            Some("/"),
        );
        assert_eq!(
            strip_token_prefix(&format!("/t/{token}/tasks"), &token).as_deref(),
            Some("/tasks"),
        );
        assert_eq!(
            strip_token_prefix(&format!("/t/{token}"), &token).as_deref(),
            Some(""),
        );
    }

    #[test]
    fn strip_token_prefix_rejects_wrong_token() {
        let token = "a".repeat(64);
        let wrong = "b".repeat(64);
        assert_eq!(strip_token_prefix(&format!("/t/{wrong}/"), &token), None);
        assert_eq!(strip_token_prefix("/", &token), None);
        assert_eq!(strip_token_prefix("/t/", &token), None);
        assert_eq!(strip_token_prefix("/tasks", &token), None);
    }

    #[test]
    fn start_binds_and_serves() {
        let (sender, _receiver) = tasks::command_channel();
        let token = net::generate_token().unwrap();
        let info = start(token.clone(), 0, sender).unwrap();
        assert_ne!(info.port, 0);
        assert!(info.url.contains(&info.port.to_string()));
        assert!(info.url.contains(&token));
        assert!(info.qr.contains('\n'));
        assert!(std::net::TcpStream::connect(("127.0.0.1", info.port)).is_ok());
    }

    #[test]
    fn protected_app_has_security_headers_and_external_assets() {
        let (sender, _receiver) = tasks::command_channel();
        let token = net::generate_token().unwrap();
        let info = start(token.clone(), 0, sender).unwrap();
        let response = http_get(info.port, &format!("/t/{token}/"));
        let lower = response.to_ascii_lowercase();
        assert!(response.starts_with("HTTP/1.1 200"));
        assert!(lower.contains("content-security-policy:"));
        assert!(lower.contains("referrer-policy: no-referrer"));
        assert!(lower.contains("x-content-type-options: nosniff"));
        assert!(lower.contains("cache-control: no-store"));
        assert!(response.contains("/style.css"));
        assert!(response.contains("/app.js"));
        assert!(response.contains("id=\"capture\""));
        assert!(response.contains("id=\"tasks\""));
        assert!(response.contains("id=\"task-editor\""));
    }

    #[test]
    fn slashless_token_root_redirects_to_canonical_url() {
        let (sender, _receiver) = tasks::command_channel();
        let token = net::generate_token().unwrap();
        let info = start(token.clone(), 0, sender).unwrap();
        let response = http_get(info.port, &format!("/t/{token}"));
        let lower = response.to_ascii_lowercase();
        assert!(response.starts_with("HTTP/1.1 308"));
        assert!(lower.contains(&format!("location: /t/{token}/")));
        assert!(lower.contains("cache-control: no-store"));
    }

    #[test]
    fn token_mismatch_is_404_without_dispatch() {
        let (sender, receiver) = tasks::command_channel();
        let token = net::generate_token().unwrap();
        let info = start(token, 0, sender).unwrap();
        let wrong = "b".repeat(64);
        let response = http_get(info.port, &format!("/t/{wrong}/tasks"));
        assert!(response.starts_with("HTTP/1.1 404"));
        assert!(response.ends_with("not found"));
        assert!(matches!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
    }

    #[test]
    fn snapshot_route_returns_structured_state() {
        let (info, token, worker) = start_with_worker(|receiver| {
            answer(&receiver, None, tasks::TaskOperation::Snapshot, "r1");
        });
        let response = http_get(info.port, &format!("/t/{token}/tasks"));
        assert!(response.starts_with("HTTP/1.1 200"));
        let body: serde_json::Value = serde_json::from_str(response_body(&response)).unwrap();
        assert_eq!(body["revision"], "r1");
        assert_eq!(body["tasks"][0]["depth"], 0);
        assert_eq!(body["tasks"][0]["contexts"][0], "Paul");
        assert_eq!(body["combos"][0]["id"], "work");
        assert_eq!(body["combos"][0]["name"], "Work");
        worker.join().unwrap();
    }

    #[test]
    fn mutation_routes_dispatch_typed_revision_checked_operations() {
        let (info, token, worker) = start_with_worker(|receiver| {
            answer(
                &receiver,
                Some("r1"),
                tasks::TaskOperation::Add {
                    text: "Child".to_string(),
                    parent_index: Some(0),
                },
                "r2",
            );
            answer(
                &receiver,
                Some("r2"),
                tasks::TaskOperation::Edit {
                    index: 1,
                    text: "Revised child".to_string(),
                },
                "r3",
            );
            answer(
                &receiver,
                Some("r3"),
                tasks::TaskOperation::SetCompleted {
                    index: 1,
                    done: true,
                },
                "r4",
            );
            answer(
                &receiver,
                Some("r4"),
                tasks::TaskOperation::Indent {
                    index: 1,
                    parent_index: 0,
                },
                "r5",
            );
            answer(
                &receiver,
                Some("r5"),
                tasks::TaskOperation::Outdent { index: 1 },
                "r6",
            );
            answer(
                &receiver,
                Some("r6"),
                tasks::TaskOperation::Delete { index: 1 },
                "r7",
            );
        });
        let path = |suffix: &str| format!("/t/{token}/{suffix}");

        let add = http_request(
            info.port,
            "POST",
            &path("tasks"),
            Some("application/json"),
            r#"{"revision":"r1","text":"Child","parent_index":0}"#,
        );
        assert!(add.starts_with("HTTP/1.1 201"));
        let edit = http_request(
            info.port,
            "PATCH",
            &path("tasks/1"),
            Some("application/json"),
            r#"{"revision":"r2","text":"Revised child"}"#,
        );
        assert!(edit.starts_with("HTTP/1.1 200"));
        let complete = http_request(
            info.port,
            "PATCH",
            &path("tasks/1/completion"),
            Some("application/json"),
            r#"{"revision":"r3","done":true}"#,
        );
        assert!(complete.starts_with("HTTP/1.1 200"));
        let indent = http_request(
            info.port,
            "POST",
            &path("tasks/1/indent"),
            Some("application/json"),
            r#"{"revision":"r4","parent_index":0}"#,
        );
        assert!(indent.starts_with("HTTP/1.1 200"));
        let outdent = http_request(
            info.port,
            "POST",
            &path("tasks/1/outdent"),
            Some("application/json"),
            r#"{"revision":"r5"}"#,
        );
        assert!(outdent.starts_with("HTTP/1.1 200"));
        let delete = http_request(
            info.port,
            "DELETE",
            &path("tasks/1"),
            Some("application/json"),
            r#"{"revision":"r6"}"#,
        );
        assert!(delete.starts_with("HTTP/1.1 200"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(response_body(&delete)).unwrap()["revision"],
            "r7",
        );
        worker.join().unwrap();
    }

    #[test]
    fn stale_revision_is_a_conflict() {
        let (info, token, worker) = start_with_worker(|receiver| {
            let command = receiver.recv().unwrap();
            assert_eq!(command.expected_revision.as_deref(), Some("old"));
            command
                .reply
                .send(Err(tasks::TaskCommandError::Conflict))
                .unwrap();
        });
        let response = http_request(
            info.port,
            "DELETE",
            &format!("/t/{token}/tasks/4"),
            Some("application/json"),
            r#"{"revision":"old"}"#,
        );
        assert!(response.starts_with("HTTP/1.1 409"));
        assert!(response_body(&response).contains("refresh and retry"));
        worker.join().unwrap();
    }

    #[test]
    fn json_mutations_reject_other_media_types_without_dispatch() {
        let (sender, receiver) = tasks::command_channel();
        let token = net::generate_token().unwrap();
        let info = start(token.clone(), 0, sender).unwrap();
        let response = http_request(
            info.port,
            "POST",
            &format!("/t/{token}/tasks"),
            Some("text/plain"),
            r#"{"revision":"r1","text":"task"}"#,
        );
        assert!(response.starts_with("HTTP/1.1 415"));
        assert!(matches!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
    }

    #[test]
    fn embedded_assets_have_only_the_task_tree_surface() {
        assert!(assets::INDEX_HTML.contains("id=\"capture\""));
        assert!(assets::INDEX_HTML.contains("id=\"task-editor\""));
        assert!(assets::INDEX_HTML.contains("id=\"tasks\""));
        assert!(assets::INDEX_HTML.contains("id=\"connection\""));
        assert!(assets::INDEX_HTML.contains("aria-labelledby=\"editor-heading\""));
        assert!(!assets::INDEX_HTML.contains("role=\"tree\""));
        assert!(assets::INDEX_HTML.contains("src=\"/app.js\""));
        assert!(!assets::INDEX_HTML.contains("<script>"));
        assert!(!assets::INDEX_HTML.contains("<style>"));
        assert!(assets::APP_JS.contains("parent_index"));
        assert!(assets::APP_JS.contains("/completion"));
        assert!(assets::APP_JS.contains("/indent"));
        assert!(assets::APP_JS.contains("/outdent"));
        assert!(assets::APP_JS.contains("visiblePreviousSiblingIndex"));
        assert!(assets::APP_JS.contains("parent_index: parentIndex"));
        assert!(assets::APP_JS.contains("aria-pressed"));
        assert!(assets::APP_JS.contains("Tuxedo local connection offline"));
        assert!(assets::APP_JS.contains("Refreshed—reopen the task and try again."));
        assert!(!assets::APP_JS.contains("state.busy"));
        assert!(assets::STYLE_CSS.contains("--depth-step"));
        assert!(assets::STYLE_CSS.contains(".connection.offline"));
        assert!(assets::INDEX_HTML.contains("aria-label=\"Tuxedo local connection available\""));
        assert!(assets::STYLE_CSS.contains("[hidden] { display: none !important; }"));

        let legacy = [
            assets::INDEX_HTML,
            assets::APP_JS,
            assets::STYLE_CSS,
            assets::MANIFEST,
        ]
        .join("\n")
        .to_ascii_lowercase();
        for removed in [
            "/projects",
            "project-editor",
            "timeline",
            "openai",
            "gpt",
            "terra",
        ] {
            assert!(
                !legacy.contains(removed),
                "legacy asset term remains: {removed}"
            );
        }
    }

    #[test]
    fn browser_combo_predicate_covers_every_context_group() {
        for id in [
            "work",
            "paul-personal",
            "employees",
            "c-suite",
            "no-context",
        ] {
            assert!(assets::APP_JS.contains(&format!("case \"{id}\"")));
        }
        assert!(
            assets::APP_JS
                .contains("!has(\"Personal\") && !has(\"JournalClub\") && !has(\"Reading\")")
        );
        assert!(assets::APP_JS.contains("has(\"Paul\") || has(\"Personal\")"));
        assert!(
            assets::APP_JS.contains("!has(\"Paul\") && !has(\"Personal\") && !has(\"Tanishq\")")
        );
        assert!(assets::APP_JS.contains("has(\"Paul\") || has(\"Tanishq\")"));
        assert!(assets::APP_JS.contains("contexts.length === 0"));
    }

    #[test]
    fn browser_search_ands_whitespace_split_contiguous_terms() {
        assert!(assets::APP_JS.contains(".split(/\\s+/)"));
        assert!(assets::APP_JS.contains("state.queryTerms.every((term) => body.includes(term))"));
    }
}
