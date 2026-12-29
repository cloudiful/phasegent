//! Complete pagination over the OpenCode instance's sessions.
//!
//! Occupancy is only usable as removal evidence when the page walk is
//! complete: every `cursor.next` followed until the server stops offering
//! one. Three things make a walk incomplete and therefore unusable, and
//! all three are rejected here rather than turned into a partial answer:
//!
//! * a failed page — the host could not answer at all;
//! * a repeated cursor — the server keeps handing back the same page, so
//!   the walk would never terminate;
//! * the page ceiling — the listing is larger than this module is willing
//!   to read, which is uncertainty, not an empty directory.
//!
//! The walk is deliberately **unfiltered**: the server is asked for every
//! session it knows and the directory comparison happens here. A
//! server-side `directory` filter is an optimisation the host may spell,
//! scope, or apply inconsistently, and a filter that silently omits a
//! row would otherwise turn "this host cannot list that session" into
//! "this directory is empty" — the exact reading a deletion cannot
//! afford. See [`ListRequest::directory`] for how "no filter" is
//! requested.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::api::{ApiError, ListRequest, LocatedSession, OpenCodeApi, SessionPage};
use crate::worktree::same_directory;

/// Ceiling on pages read for one walk. Together with [`super::api::MAX_PAGE_SIZE`]
/// this bounds both the calls and the memory a cleanup pass can spend on
/// occupancy.
pub(crate) const MAX_LIST_PAGES: usize = 25;

/// Every session the selected OpenCode instance reports, or an error
/// when that set cannot be proven complete.
///
/// No directory filter is sent, so the answer cannot be narrowed by the
/// host: what comes back is every session the instance knows, which is
/// the superset a destructive "this directory is free" claim has to be
/// checked against.
pub(crate) fn all_sessions(api: &dyn OpenCodeApi) -> Result<Vec<LocatedSession>, ApiError> {
    let mut collected: Vec<LocatedSession> = Vec::new();
    let mut followed: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_LIST_PAGES {
        let page: SessionPage = api.list(&ListRequest {
            directory: String::new(),
            cursor: cursor.clone(),
        })?;
        if page.sessions.len() > super::api::MAX_PAGE_SIZE
            || collected.len() + page.sessions.len() > 5000
        {
            return Err(ApiError::plain(
                "session list exceeded the occupancy row budget",
            ));
        }
        collected.extend(page.sessions);
        match page.next_cursor {
            None => return Ok(collected),
            Some(next) => {
                if followed.contains(&next) {
                    return Err(ApiError::plain(
                        "session list repeated a cursor; the page set is incomplete",
                    ));
                }
                followed.push(next.clone());
                cursor = Some(next);
            }
        }
    }
    Err(ApiError::plain(
        "session list did not finish within the page budget; the page set is incomplete",
    ))
}

/// Every session in the complete listing that names `directory`, or an
/// error when that set cannot be proven complete.
///
/// The client-side comparison is deliberate: the directory the host
/// reports for a session and the directory this module compares against
/// may differ in spelling (symlinks, trailing separators), so the answer
/// is reduced here rather than by a filter the host applies.
pub(crate) fn occupants_of_directory(
    api: &dyn OpenCodeApi,
    directory: &Path,
) -> Result<Vec<LocatedSession>, ApiError> {
    Ok(all_sessions(api)?
        .into_iter()
        .filter(|session| same_directory(Path::new(&session.directory), directory))
        .collect())
}

/// The bounded reason a directory hosts a session outside `own_sessions`,
/// or `None` when the complete current evidence places no foreign session in
/// it. A listing or lookup that cannot be read is uncertainty and therefore a
/// reason, never a free directory.
///
/// `foreign_sessions` are the registry-associated sessions of other tasks;
/// each is also read authoritatively so a listing that omits one cannot make a
/// live occupant disappear from the conflict decision.
pub(crate) fn foreign_occupancy_reason(
    api: &dyn OpenCodeApi,
    directory: &Path,
    own_sessions: &[String],
    foreign_sessions: &[String],
) -> Option<String> {
    let occupants = match occupants_of_directory(api, directory) {
        Ok(occupants) => occupants,
        Err(error) => {
            return Some(format!(
                "the OpenCode occupancy listing is incomplete: {}",
                crate::lifecycle::bounded(&error.message)
            ));
        }
    };
    let active: BTreeSet<String> = match api.active_sessions() {
        Ok(ids) => ids.into_iter().collect(),
        Err(error) => {
            return Some(format!(
                "the running-session query failed: {}",
                crate::lifecycle::bounded(&error.message)
            ));
        }
    };
    let mut validated_ancestors: BTreeMap<String, (bool, usize)> = BTreeMap::new();
    for occupant in occupants.into_iter().filter(|s| active.contains(&s.id)) {
        match belongs_to_own_family(api, &occupant, own_sessions, &mut validated_ancestors) {
            Ok(true) => {}
            Ok(false) => {
                return Some(format!(
                    "OpenCode session '{}' currently occupies the directory",
                    crate::lifecycle::bounded(&occupant.id)
                ));
            }
            Err(reason) => return Some(reason),
        }
    }
    let registered = foreign_sessions
        .iter()
        .map(|id| id.trim())
        .filter(|id| super::is_opencode_session(id) && !own_sessions.iter().any(|own| own == id))
        .filter(|id| !active.contains(*id));
    for id in active.iter().map(String::as_str).chain(registered) {
        match api.session(id) {
            Ok(located) if located.id != id => {
                return Some(format!(
                    "the host answered for OpenCode session '{id}' with a different session '{}'",
                    crate::lifecycle::bounded(&located.id)
                ));
            }
            Ok(located) if !Path::new(&located.directory).is_absolute() => {
                return Some(format!(
                    "OpenCode session '{id}' reported a non-absolute directory"
                ));
            }
            Ok(located)
                if active.contains(id)
                    && same_directory(Path::new(&located.directory), directory) =>
            {
                match belongs_to_own_family(api, &located, own_sessions, &mut validated_ancestors) {
                    Ok(true) => {}
                    Ok(false) => {
                        return Some(format!(
                            "OpenCode session '{}' currently occupies the directory",
                            crate::lifecycle::bounded(id)
                        ));
                    }
                    Err(reason) => return Some(reason),
                }
            }
            Ok(_) => {}
            Err(error) if error.is_session_not_found() && !active.contains(id) => {}
            Err(error) => {
                return Some(format!(
                    "OpenCode session '{id}' could not be located: {}",
                    crate::lifecycle::bounded(&error.message)
                ));
            }
        }
    }
    None
}

fn belongs_to_own_family(
    api: &dyn OpenCodeApi,
    occupant: &LocatedSession,
    own_sessions: &[String],
    validated: &mut BTreeMap<String, (bool, usize)>,
) -> Result<bool, String> {
    if own_sessions.iter().any(|own| own == &occupant.id) {
        return Ok(true);
    }
    let mut current = occupant.parent_id.clone();
    let mut visited: Vec<String> = vec![occupant.id.clone()];
    let mut path: Vec<String> = Vec::new();
    for step in 0..64 {
        let Some(parent) = current else {
            for (index, ancestor) in path.iter().enumerate() {
                validated.insert(ancestor.clone(), (false, step - index + 1));
            }
            return Ok(false);
        };
        if own_sessions.iter().any(|own| own == &parent) {
            for (index, ancestor) in path.iter().enumerate() {
                validated.insert(ancestor.clone(), (true, step - index + 1));
            }
            return Ok(true);
        }
        if visited.iter().any(|known| known == &parent) {
            return Err(format!(
                "the parent lineage of OpenCode session '{}' is cyclic",
                crate::lifecycle::bounded(&occupant.id)
            ));
        }
        if let Some(&(related, cost)) = validated.get(&parent) {
            if step + cost > 64 {
                return Err(format!(
                    "the parent lineage of OpenCode session '{}' is too long to prove",
                    crate::lifecycle::bounded(&occupant.id)
                ));
            }
            for (index, ancestor) in path.iter().enumerate() {
                validated.insert(ancestor.clone(), (related, step - index + cost));
            }
            return Ok(related);
        }
        visited.push(parent.clone());
        path.push(parent.clone());
        match api.session(&parent) {
            Ok(located) if located.id != parent => {
                return Err(format!(
                    "the host answered for parent '{parent}' with a different session '{}'",
                    crate::lifecycle::bounded(&located.id)
                ));
            }
            Ok(located) => current = located.parent_id,
            Err(error) if error.is_session_not_found() => {
                for (index, ancestor) in path.iter().enumerate() {
                    validated.insert(ancestor.clone(), (false, step - index + 1));
                }
                return Ok(false);
            }
            Err(error) => {
                return Err(format!(
                    "the parent lineage of OpenCode session '{}' could not be resolved: {}",
                    crate::lifecycle::bounded(&occupant.id),
                    crate::lifecycle::bounded(&error.message)
                ));
            }
        }
    }
    Err(format!(
        "the parent lineage of OpenCode session '{}' is too long to prove",
        crate::lifecycle::bounded(&occupant.id)
    ))
}
