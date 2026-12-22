//! Response shapes of the OpenCode V2 session endpoints.
//!
//! `opencode api` prints the raw response body on stdout and the HTTP
//! status line on stderr, and exits non-zero for any non-2xx status. Only
//! stdout reaches this module, and a non-zero exit is already a structured
//! error, so an encoded error document is never mistaken for a payload.
//!
//! Anything that is not exactly the documented shape — invalid JSON, a
//! missing `data`, a session without the required `location.directory`, a
//! `parentID` that is not a session id, a `SessionsResponse` without
//! `data`/`cursor` — is an error. The cleanup
//! treats every error as uncertainty and keeps the directory, so a
//! lenient parser could only ever remove a directory it failed to
//! understand.

use serde_json::Value;

use super::api::{ApiError, LocatedSession, SessionPage};

pub(super) fn project_for_directory(
    body: &str,
    directory: &std::path::Path,
) -> Result<Option<String>, ApiError> {
    let target = crate::worktree::canonical_or_self(directory);
    let matches: Vec<Project> = projects(body)?
        .into_iter()
        .filter(|p| p.canonical == target)
        .collect();
    match matches.len() {
        0 => Ok(None),
        1 if matches[0].unique => Ok(Some(matches[0].id.clone())),
        _ => {
            let safe_path: String = target
                .to_string_lossy()
                .chars()
                .filter(|character| !character.is_control())
                .collect();
            Err(ApiError::plain(&crate::worktree::bounded(&format!(
                "ambiguous project mapping for main checkout {safe_path}; worktree inventory refresh not attempted"
            ))))
        }
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct Project {
    pub id: String,
    pub canonical: std::path::PathBuf,
    #[serde(skip)]
    pub unique: bool,
    #[serde(flatten)]
    _extra: std::collections::HashMap<String, serde::de::IgnoredAny>,
}

pub(crate) fn projects(body: &str) -> Result<Vec<Project>, ApiError> {
    let mut rows: Vec<Project> = serde_json::from_str(body)
        .map_err(|error| ApiError::new("invalid project list", &error))?;
    let mut ids = std::collections::HashMap::new();
    let mut paths = std::collections::HashMap::new();
    for row in &mut rows {
        if row.id.trim().is_empty()
            || row.id.trim() != row.id
            || row.id.chars().any(char::is_control)
            || !row.canonical.is_absolute()
        {
            return Err(ApiError::plain("invalid project mapping"));
        }
        row.canonical = crate::worktree::canonical_or_self(&row.canonical);
        *ids.entry(row.id.clone()).or_insert(0usize) += 1;
        *paths.entry(row.canonical.clone()).or_insert(0usize) += 1;
    }
    for row in &mut rows {
        row.unique = ids[&row.id] == 1 && paths[&row.canonical] == 1;
    }
    Ok(rows)
}

/// Parse the body of a successful `session.get` response
/// (`{"data": {..., "location": {"directory": "..."}}}`).
pub(super) fn parse_session_get(body: &str) -> Result<LocatedSession, ApiError> {
    located_session(&require_data(body)?)
}

/// Parse the body of a successful `session.active` response
/// (`{"data": {"ses_a": {"type": "running"}, ...}}`).
///
/// The `data` object is a map from session id to the drain's state. An empty
/// object is a valid "nothing is running" answer. Anything else is an error:
/// a missing or non-object `data`, an empty key (an unusable id), a value that
/// is not an object, or a `type` that is not exactly `running`. Every error is
/// uncertainty, and the caller keeps the directory rather than reading a
/// malformed answer as an empty active set.
pub(super) fn parse_active_sessions(body: &str) -> Result<Vec<String>, ApiError> {
    let data = require_data(body)?;
    let map = data
        .as_object()
        .ok_or_else(|| ApiError::plain("session active response data is not an object"))?;
    let mut ids: Vec<String> = Vec::with_capacity(map.len());
    for (id, drain) in map {
        if id.trim().is_empty() {
            return Err(ApiError::plain(
                "session active response has an empty session id",
            ));
        }
        let kind = drain
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::plain("session active entry has no type"))?;
        if kind != "running" {
            return Err(ApiError::plain("session active entry has an unknown type"));
        }
        ids.push(id.clone());
    }
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// Parse one `session.list` response (`{"data": [...], "cursor": {...}}`).
/// Pagination completeness is judged by the caller that owns the walk,
/// because only it sees every cursor the walk has followed.
pub(super) fn parse_session_page(body: &str) -> Result<SessionPage, ApiError> {
    let object = parse_object(body)?;
    let data = object
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::plain("session list response has no data array"))?;
    let next = match object.get("cursor") {
        Some(cursor) => next_cursor(cursor)?,
        None => {
            return Err(ApiError::plain(
                "session list response has no cursor; pagination is unproven",
            ));
        }
    };
    let sessions = data
        .iter()
        .map(located_session)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(SessionPage {
        sessions,
        next_cursor: next,
    })
}

fn parse_object(body: &str) -> Result<serde_json::Map<String, Value>, ApiError> {
    let value: Value =
        serde_json::from_str(body).map_err(|error| ApiError::new("invalid JSON", &error))?;
    value
        .as_object()
        .cloned()
        .ok_or_else(|| ApiError::plain("session response is not a JSON object"))
}

fn next_cursor(cursor: &Value) -> Result<Option<String>, ApiError> {
    match cursor.get("next") {
        Some(Value::Null) | None => Ok(None),
        Some(Value::String(value)) if value.is_empty() => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(ApiError::plain("session list cursor.next is not a string")),
    }
}

/// Reduce any session document to the `(id, directory, parent)` triple the
/// occupancy check compares. `session.get`'s single `data` object and
/// `session.list`'s per-item objects carry the same required fields.
fn located_session(value: &Value) -> Result<LocatedSession, ApiError> {
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| ApiError::plain("session has no id"))?;
    let directory = value
        .get("location")
        .and_then(|location| location.get("directory"))
        .and_then(Value::as_str)
        .filter(|directory| !directory.trim().is_empty())
        .ok_or_else(|| ApiError::plain("session has no location.directory"))?;
    let parent_id = parent_id(value)?;
    Ok(LocatedSession {
        id: id.to_owned(),
        directory: directory.to_owned(),
        parent_id,
    })
}

/// Read the lineage edge of a session document.
///
/// `parentID` absent or `null` means the session is a root. A non-empty
/// `ses_…` string names the parent session. Every other shape — an empty
/// string, a string that is not a session id, or a value that is not a
/// string at all — is malformed and fails closed: a lineage the host
/// describes in a shape this crate cannot read is never treated as "this
/// session has no parent", because that would silently promote an
/// unrelated session into the directory session family.
fn parent_id(value: &Value) -> Result<Option<String>, ApiError> {
    match value.get("parentID") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(parent)) => {
            if parent.is_empty() {
                return Err(ApiError::plain("session parentID is empty"));
            }
            if !super::is_opencode_session(parent) {
                return Err(ApiError::plain("session parentID is not a session id"));
            }
            Ok(Some(parent.clone()))
        }
        Some(_) => Err(ApiError::plain("session parentID is not a string")),
    }
}

fn require_data(body: &str) -> Result<Value, ApiError> {
    parse_object(body)?
        .get("data")
        .cloned()
        .ok_or_else(|| ApiError::plain("session response has no data field"))
}
