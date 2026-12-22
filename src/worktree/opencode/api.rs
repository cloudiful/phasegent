//! Injectable boundary over the OpenCode V2 session API (issue 747 P1).
//!
//! Session operations and worktree inventory reconciliation cover the cleanup contract; nothing else is
//! reachable from this module:
//!
//! * [`OpenCodeApi::session`] — the authoritative directory the host
//!   reports for one session. A missing session is *uncertainty*, never
//!   evidence that a directory is free: the selected instance may simply
//!   not own it. The same answer carries the session's lineage edge
//!   (`parentID`), which is what proves that a descendant belongs to the
//!   same directory session family as its root.
//! * [`OpenCodeApi::list`] — one page of sessions for a directory. The
//!   caller must follow `next_cursor` to exhaustion before treating the
//!   result as occupancy evidence.
//! * [`OpenCodeApi::move_session`] — the session-mutating call. Accepting it
//!   is not proof that the session relocated, so the caller re-reads the
//!   location afterwards.
//! * [`OpenCodeApi::active_sessions`] — the foreground session drains the
//!   connected service currently owns (issue 928 P1). It is the running-state
//!   authority for `worktree prune`: an id absent from the answer is inactive,
//!   so a historical record that still points at a directory never blocks its
//!   removal. A host that cannot answer returns an error, which a caller must
//!   treat as unknown, never as an empty active set.
//!
//! [`ProcessOpenCodeApi`] is the production implementation; tests inject
//! their own, so no test ever moves a real session.

use std::path::{Path, PathBuf};

use super::parse::{parse_active_sessions, parse_session_get, parse_session_page};
use super::process::run_bounded;

/// Page size requested from `session.list`. Bounding the page keeps one
/// response small enough to parse from a single bounded read.
pub(crate) const MAX_PAGE_SIZE: usize = 1000;

/// One session reduced to the fields the occupancy check compares.
/// `id` identifies the registry association, `directory` is the host's
/// authoritative answer about where the session actually is, and
/// `parent_id` is the lineage edge the host reports for the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocatedSession {
    pub(crate) id: String,
    pub(crate) directory: String,
    /// The session this one descends from, as the host reports it. `None`
    /// means the session is a root: it has no parent session.
    pub(crate) parent_id: Option<String>,
}

/// One `session.list` page plus the opaque cursor of the next page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionPage {
    pub(crate) sessions: Vec<LocatedSession>,
    /// `None` once the server reported the final page. A `Some` cursor the
    /// caller cannot follow makes the page set incomplete.
    pub(crate) next_cursor: Option<String>,
}

/// Query parameters for one `session.list` call.
///
/// An empty `directory` means *no directory filter*: the caller wants
/// every session the instance knows. Sending an empty value instead would
/// be a filter that matches nothing, which reads as an empty result — the
/// one reading a cleanup must never infer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListRequest {
    pub(crate) directory: String,
    pub(crate) cursor: Option<String>,
}

/// A bounded, never-panicking failure of one API interaction. The message
/// is short enough to embed in a stderr warning and names the failure kind
/// so an operator can tell "the host said no" from "we could not read the
/// host's answer".
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApiError {
    pub(crate) message: String,
    /// The host answered authoritatively that the exact session does not
    /// exist. This is the only failure a caller may treat as absence; every
    /// transport, authentication, and malformed answer stays uncertainty.
    not_found: bool,
}

impl ApiError {
    pub(crate) fn plain(message: &str) -> Self {
        Self {
            message: crate::worktree::bounded(message),
            not_found: false,
        }
    }

    pub(crate) fn new(kind: &str, detail: &dyn std::fmt::Display) -> Self {
        Self {
            message: crate::worktree::bounded(&format!("{kind}: {detail}")),
            not_found: false,
        }
    }

    pub(crate) fn session_not_found(operation: &str) -> Self {
        Self {
            message: crate::worktree::bounded(&format!("{operation}: SessionNotFoundError")),
            not_found: true,
        }
    }

    pub(crate) fn is_session_not_found(&self) -> bool {
        self.not_found
    }
}

impl From<String> for ApiError {
    fn from(message: String) -> Self {
        Self::plain(&message)
    }
}

/// The injectable API surface the cleanup drives.
pub(crate) trait OpenCodeApi {
    fn inventory(&self) -> Option<&dyn Inventory> {
        None
    }

    /// `GET /api/session/{id}`.
    fn session(&self, id: &str) -> Result<LocatedSession, ApiError>;

    fn session_batch(&self, ids: &[String]) -> Vec<SessionRead> {
        ids.iter().map(|id| timed_read(self, id)).collect()
    }

    fn preview_listing(&self) -> Option<Result<Vec<LocatedSession>, ApiError>> {
        None
    }

    /// `GET /api/session?[directory=...]&cursor=...`; no `directory`
    /// parameter at all when the request asks for the unfiltered listing.
    fn list(&self, request: &ListRequest) -> Result<SessionPage, ApiError>;

    /// `POST /api/session/{id}/move`.
    fn move_session(&self, id: &str, directory: &Path) -> Result<(), ApiError>;

    fn refresh_repository_worktrees(&self, _main_checkout: &Path) -> Result<(), ApiError> {
        Err(ApiError::plain(
            "this host does not support worktree inventory refresh",
        ))
    }

    /// `GET /api/session/active`: the ids of the foreground session drains the
    /// connected service currently owns. Ids absent from the answer are
    /// inactive. A host that does not implement the query — or any other host
    /// that cannot answer — returns an error, and the caller must keep the
    /// directory rather than read the failure as an empty active set.
    fn active_sessions(&self) -> Result<Vec<String>, ApiError> {
        Err(ApiError::plain(
            "this host does not support the running-session query",
        ))
    }
}

/// Production boundary: the installed `opencode` client, reached through
/// its own service discovery and authentication. Arguments are passed as
/// an argv array and the JSON body as a serialized `--data` value, so
/// nothing is ever interpreted by a shell.
pub(crate) struct ProcessOpenCodeApi {
    program: PathBuf,
}

impl ProcessOpenCodeApi {
    pub(crate) fn new() -> Self {
        Self {
            program: PathBuf::from("opencode"),
        }
    }

    fn get(&self, operation: &str, params: &[(&str, String)]) -> Result<String, ApiError> {
        let mut args = vec!["api".to_owned(), operation.to_owned()];
        for (key, value) in params {
            args.push("--param".to_owned());
            args.push(format!("{key}={value}"));
        }
        let output = run_bounded(&self.program, &args)?;
        check_status(operation, output.status, &output.stdout)
    }
}

/// A non-2xx response exits non-zero and prints an encoded error document
/// (`{"_tag": "SessionNotFoundError", ...}`). Surfacing the tag keeps the
/// bounded warning specific enough for an operator to tell a missing
/// session from a transport problem.
fn check_status(operation: &str, status: i32, body: &str) -> Result<String, ApiError> {
    if status == 0 {
        return Ok(body.to_owned());
    }
    let detail = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("_tag")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| format!("exit status {status}"));
    if detail == "SessionNotFoundError" {
        return Err(ApiError::session_not_found(operation));
    }
    Err(ApiError::new(operation, &detail))
}

impl Default for ProcessOpenCodeApi {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) trait Inventory: Sync {
    fn projects(&self) -> Result<String, ApiError>;
    fn worktrees(&self, id: &str) -> Result<String, ApiError>;
    fn refresh(&self, id: &str) -> Result<(), ApiError>;
}

pub(crate) type SessionRead = (Result<LocatedSession, ApiError>, std::time::Duration);

fn timed_read(api: &(impl OpenCodeApi + ?Sized), id: &str) -> SessionRead {
    let start = std::time::Instant::now();
    (api.session(id), start.elapsed())
}

impl OpenCodeApi for ProcessOpenCodeApi {
    fn session_batch(&self, ids: &[String]) -> Vec<SessionRead> {
        if ids.len() < 2 {
            return ids.iter().map(|id| timed_read(self, id)).collect();
        }
        std::thread::scope(|scope| {
            let mut reads = Vec::with_capacity(ids.len());
            for chunk in ids.chunks(4) {
                let workers: Vec<_> = chunk
                    .iter()
                    .map(|id| {
                        std::thread::Builder::new()
                            .spawn_scoped(scope, move || timed_read(self, id))
                    })
                    .collect();
                for worker in workers {
                    reads.push(worker.ok().and_then(|w| w.join().ok()).unwrap_or_else(|| {
                        (
                            Err(ApiError::plain("session lookup worker failed")),
                            std::time::Duration::ZERO,
                        )
                    }));
                }
            }
            reads
        })
    }
    fn inventory(&self) -> Option<&dyn Inventory> {
        Some(self)
    }

    fn session(&self, id: &str) -> Result<LocatedSession, ApiError> {
        let body = self.get("session.get", &[("sessionID", id.to_owned())])?;
        parse_session_get(&body)
    }

    fn list(&self, request: &ListRequest) -> Result<SessionPage, ApiError> {
        let body = self.get("session.list", &request_params(request))?;
        parse_session_page(&body)
    }

    fn move_session(&self, id: &str, directory: &Path) -> Result<(), ApiError> {
        let body = serde_json::json!({ "directory": directory.to_string_lossy() });
        let data = serde_json::to_string(&body)
            .map_err(|error| ApiError::new("could not serialize move request", &error))?;
        let output = run_bounded(
            &self.program,
            &[
                "api".to_owned(),
                "session.move".to_owned(),
                "--param".to_owned(),
                format!("sessionID={id}"),
                "--data".to_owned(),
                data,
            ],
        )?;
        // A 204 prints no body; only the exit status proves acceptance,
        // and acceptance is still not proof that the session relocated.
        check_status("session.move", output.status, &output.stdout).map(|_| ())
    }

    fn refresh_repository_worktrees(&self, main_checkout: &Path) -> Result<(), ApiError> {
        if !main_checkout.is_absolute() || !main_checkout.is_dir() {
            return Err(ApiError::plain(
                "main checkout is not an existing absolute directory",
            ));
        }
        let projects = self.get("project.list", &[])?;
        let (ids, ambiguous) = super::parse::projects_for_directory(&projects, main_checkout)?;
        let mut errors: Vec<String> = Vec::new();
        if ambiguous {
            let safe_path: String = main_checkout
                .to_string_lossy()
                .chars()
                .filter(|character| !character.is_control())
                .collect();
            errors.push(format!(
                "ambiguous project mapping for main checkout {safe_path}; repeated project id was not refreshed"
            ));
        }
        for id in &ids {
            if let Err(error) = self.refresh(id) {
                errors.push(error.message);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(ApiError::plain(&crate::worktree::bounded(
                &errors.join("; "),
            )))
        }
    }

    fn active_sessions(&self) -> Result<Vec<String>, ApiError> {
        let body = self.get("session.active", &[])?;
        parse_active_sessions(&body)
    }
}

impl Inventory for ProcessOpenCodeApi {
    fn projects(&self) -> Result<String, ApiError> {
        self.get("project.list", &[])
    }

    fn worktrees(&self, id: &str) -> Result<String, ApiError> {
        self.get("worktree.list", &[("projectID", id.to_owned())])
    }

    fn refresh(&self, id: &str) -> Result<(), ApiError> {
        let data = serde_json::json!({"projectID": id}).to_string();
        let output = run_bounded(
            &self.program,
            &[
                "api".to_owned(),
                "worktree.refresh".to_owned(),
                "--data".to_owned(),
                data,
            ],
        )?;
        check_status("worktree.refresh", output.status, &output.stdout).map(|_| ())
    }
}

fn request_params(request: &ListRequest) -> Vec<(&'static str, String)> {
    let mut params = vec![("limit", MAX_PAGE_SIZE.to_string())];
    if !request.directory.is_empty() {
        params.push(("directory", request.directory.clone()));
    }
    if let Some(cursor) = request.cursor.clone() {
        params.push(("cursor", cursor));
    }
    params
}

#[cfg(test)]
mod tests {
    use super::check_status;

    #[test]
    fn only_the_exact_session_not_found_tag_is_typed_absence() {
        let missing = check_status(
            "session.get",
            1,
            r#"{"_tag":"SessionNotFoundError","message":"missing"}"#,
        )
        .expect_err("non-2xx");
        assert!(missing.is_session_not_found());
        let transport = check_status("session.get", 1, "gateway failed").expect_err("non-2xx");
        assert!(!transport.is_session_not_found());
        let malformed =
            check_status("session.list", 1, r#"{"_tag":"OtherError"}"#).expect_err("non-2xx");
        assert!(!malformed.is_session_not_found());
    }
}
