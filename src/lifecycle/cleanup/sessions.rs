//! The shared family assessment: which sessions belong to one candidate
//! directory's session family, and which of them may be returned to the
//! repository's verified main checkout.
//!
//! A registry association says where a session *was* when the worktree was
//! acquired; the
//! host says where a session *is* and which session it descends from. The
//! cleanup therefore never asks "is this session free?" but "does this
//! session belong to the family this directory's associations describe?".
//!
//! * The **roots** of a family are the distinct `ses_` sessions the
//!   registry rows associate with the candidate directory. Nothing else is
//!   ever promoted into a root: an occupant id is evidence about an
//!   occupant, never about the family.
//! * A **related** session is a root, or a session whose authoritative
//!   `parentID` chain reaches a root. The parent may live anywhere — only
//!   the lineage edge matters — and the chain is read from the host, bounded
//!   to [`MAX_PARENT_EDGES`] edges, checked for cycles, and every answer
//!   must name the session that was asked for and report a usable absolute
//!   location. An unknown, deleted, mismatched, cyclic, or foreign chain is
//!   never accepted: it keeps the directory.
//! * An occupant that is not related is somebody else's session. It is never
//!   moved, and it keeps the directory.
//! * A related occupant that is *running* keeps the directory, with exactly
//!   one exception: the close chain may finish its own session, so a closing
//!   id that is already an exact registered root is exempt in
//!   [`CleanupMode::Close`] and nowhere else. A supplied closing id is never
//!   promoted into the family.
//!
//! The same assessment powers `issue close`, `worktree prune --remove`, and
//! the `worktree prune` preview, so a preview reports exactly the blockers
//! the removal stage would meet and never promises a move it cannot prove.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::CleanupMode;
use super::target::TargetResolver;
use super::wait::MovePolicy;
use crate::worktree::host::{
    ApiError, HostApi, LocatedSession, all_sessions, occupants_of_directory, owns_session,
};
use crate::worktree::same_directory;

/// The maximum number of parent edges one lineage may have. A longer chain
/// is uncertainty, not a family: the traversal stops and keeps the
/// directory.
pub(crate) const MAX_PARENT_EDGES: usize = 64;

/// The outcome of the shared family assessment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FamilyOutcome {
    /// The read-only report pass sees no registered OpenCode association;
    /// the directory keeps without a host probe.
    Unmanaged,
    /// No session of the family is hosted in the directory.
    Vacant,
    /// The family's idle sessions were returned to the verified main
    /// checkout and the directory may be removed.
    Released { sessions: Vec<String> },
    /// A preview: the family *would* be returned; nothing was moved.
    Releasable { sessions: Vec<String> },
    /// The directory must be kept, with the bounded reason that decided it.
    Keep(String),
}

impl FamilyOutcome {
    /// The keep reason, or `None` when removal may proceed.
    pub(crate) fn keep_reason(&self) -> Option<String> {
        match self {
            Self::Unmanaged | Self::Vacant | Self::Released { .. } | Self::Releasable { .. } => {
                None
            }
            Self::Keep(reason) => Some(reason.clone()),
        }
    }
}

/// Assess one candidate directory and, when the mode allows it, return the
/// family's idle sessions to the verified main checkout.
///
/// `associated` are the `ses_` sessions the registry rows point at
/// `directory`; they are the family's roots and nothing else is. `closing` is
/// the close chain's own session; in [`CleanupMode::Close`] it earns the
/// running exemption only when it is already one of those exact roots. An
/// unrelated closing id never becomes a root, is never exempt, and is never
/// moved.
pub(crate) fn finalize_family(
    api: &dyn HostApi,
    mode: CleanupMode,
    target: &TargetResolver<'_>,
    directory: &Path,
    associated: &[String],
    closing: Option<&str>,
) -> FamilyOutcome {
    finalize_family_with(
        api,
        mode,
        target,
        directory,
        associated,
        closing,
        MovePolicy::NoWait,
    )
}

/// [`finalize_family`] with an explicit move-confirmation policy. Only an
/// actual prune passes [`MovePolicy::Bounded`]; every other caller keeps the
/// historical immediate read.
#[allow(clippy::too_many_arguments)]
pub(crate) fn finalize_family_with(
    api: &dyn HostApi,
    mode: CleanupMode,
    target: &TargetResolver<'_>,
    directory: &Path,
    associated: &[String],
    closing: Option<&str>,
    confirmation: MovePolicy<'_>,
) -> FamilyOutcome {
    finalize_family_with_post_verify(
        api,
        mode,
        target,
        directory,
        associated,
        closing,
        confirmation,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn finalize_family_with_post_verify(
    api: &dyn HostApi,
    mode: CleanupMode,
    target: &TargetResolver<'_>,
    directory: &Path,
    associated: &[String],
    closing: Option<&str>,
    confirmation: MovePolicy<'_>,
    post_verify_follows: bool,
) -> FamilyOutcome {
    let roots = root_sessions(associated);
    let close_root = close_root(mode, closing);
    // The read-only report pass must not start an API conversation at all;
    // over-reporting a keep is its documented bias.
    if mode == CleanupMode::Report {
        return match roots.is_empty() {
            true => FamilyOutcome::Unmanaged,
            false => FamilyOutcome::Keep(format!(
                "an OpenCode session association points here ({}); occupancy is not probed in report mode",
                roots.join(", ")
            )),
        };
    }
    // Only the read-only report pass skips the host. Every destructive mode,
    // including a candidate with no registered `ses_` association, enumerates
    // the complete listing: an occupant no registry row names is somebody
    // else's session and keeps the directory.
    if roots.is_empty() && !mode.enumerates_unmanaged_candidates() {
        return FamilyOutcome::Unmanaged;
    }
    // The registry's associated sessions are the family roots and nothing
    // else. A supplied closing session is never appended: an unrelated id,
    // idle or running, is an occupant this directory does not own. Only an
    // exact registered root is exempt from the running check and eligible to
    // move; every other occupant must prove current lineage.
    let family = roots;
    let close_root = close_root.filter(|root| family.iter().any(|known| known == root));
    // Every root must answer for itself. A transport failure, a mismatched id,
    // or a relative location is uncertainty and keeps the directory; only the
    // host's typed "no such session" can become absence, and the complete
    // unfiltered listing below then tests whether that absence is real.
    let located_roots = match locate_roots(api, &family) {
        Ok(located) => located,
        Err(reason) => return FamilyOutcome::Keep(reason),
    };
    // One complete, unfiltered listing answers both questions: it is the
    // superset a "this directory is free" claim is checked against, and the
    // same rows are then filtered by candidate path for occupant handling.
    let listing = match (mode == CleanupMode::Preview)
        .then(|| api.preview_listing())
        .flatten()
        .unwrap_or_else(|| all_sessions(api))
    {
        Ok(listing) => listing,
        Err(error) => return FamilyOutcome::Keep(incomplete(&error)),
    };
    // An authoritative "no such session" is absence only while the complete
    // current listing agrees. A listing that names the missing id anywhere is
    // a contradiction and keeps the directory, even when the host reports its
    // directory as another path.
    for id in &located_roots.absent {
        if listing.iter().any(|session| session.id == *id) {
            return FamilyOutcome::Keep(format!(
                "OpenCode session '{id}' is listed by the host but reported as non-existent"
            ));
        }
    }
    let occupants: Vec<LocatedSession> = listing
        .into_iter()
        .filter(|session| same_directory(Path::new(&session.directory), directory))
        .collect();
    // The listing finds occupants this crate never asked about; the roots'
    // own answers keep the ones the listing forgot. Either source alone is
    // an occupant, so a disagreement costs a directory, never a session.
    // The listing also carries each occupant's lineage edge, so the ancestry
    // of an occupant never costs an extra lookup of its own.
    let mut hosted: Vec<(String, Option<String>)> = occupants
        .iter()
        .map(|occupant| (occupant.id.clone(), occupant.parent_id.clone()))
        .collect();
    for root in &located_roots.located {
        if same_directory(Path::new(&root.directory), directory) {
            hosted.push((root.id.clone(), None));
        }
    }
    hosted.sort();
    hosted.dedup_by(|left, right| left.0 == right.0);
    // A root the listing places here while its own answer places it
    // elsewhere is a disagreement, and a disagreement costs a directory.
    for root in &located_roots.located {
        let listed_here = occupants.iter().any(|occupant| occupant.id == root.id);
        if listed_here && !same_directory(Path::new(&root.directory), directory) {
            return FamilyOutcome::Keep(format!(
                "OpenCode session '{}' is listed here but the host places it elsewhere",
                root.id
            ));
        }
    }
    // The running evidence is the authority on "idle". A host that cannot
    // answer keeps the directory rather than reading as an empty answer.
    // The check is shared with the per-move re-verification so both callers
    // apply exactly one running policy.
    if mode.reads_running_state()
        && let Err(reason) = running_blocker(api, directory, close_root.as_deref(), None, &[])
    {
        return FamilyOutcome::Keep(reason);
    }
    if hosted.is_empty() {
        return FamilyOutcome::Vacant;
    }
    // The verification pass never moves a session and never accepts a
    // present occupant, so a hosted session settles the directory here: the
    // lineage traversal below would only serve a move this pass may not
    // request. The listing, the own-root answers, the contradiction check and
    // the running check above still decide the reason.
    if mode == CleanupMode::Verify {
        let ids: Vec<String> = hosted.iter().map(|(id, _)| id.clone()).collect();
        return FamilyOutcome::Keep(hosted_reason(&ids));
    }
    // Every occupant must be proven to belong to the family before anything
    // may be moved.
    let mut movable: Vec<String> = Vec::with_capacity(hosted.len());
    let mut validated_ancestors: BTreeMap<String, (bool, usize)> = BTreeMap::new();
    for (id, parent) in &hosted {
        let related = if family.iter().any(|root| root == id) {
            true
        } else {
            match lineage_cached(
                api,
                id,
                parent.as_deref(),
                &family,
                &mut validated_ancestors,
            ) {
                Ok(related) => related,
                Err(reason) => return FamilyOutcome::Keep(reason),
            }
        };
        if !related {
            return FamilyOutcome::Keep(format!(
                "OpenCode session '{id}' is hosted here and is not associated with this repository"
            ));
        }
        movable.push(id.clone());
    }
    // The reconciliation pass never moves a session: a directory that still
    // hosts one of ours waits for a later pass.
    if mode == CleanupMode::Sync {
        let ids: Vec<String> = hosted.iter().map(|(id, _)| id.clone()).collect();
        return FamilyOutcome::Keep(hosted_reason(&ids));
    }
    if !mode.may_move_sessions() {
        // The preview proposes moving the family, so it must prove the same
        // target the removal would move to: an unverifiable main checkout is
        // the blocker the removal would meet, reported with the same keep
        // reason and zero mutations.
        if !movable.is_empty() {
            return match target.get().resolve() {
                Ok(_) => FamilyOutcome::Releasable { sessions: movable },
                Err(reason) => FamilyOutcome::Keep(format!(
                    "no verified main checkout to move the associated OpenCode session to: {reason}"
                )),
            };
        }
        return FamilyOutcome::Releasable { sessions: movable };
    }
    release_family(
        api,
        target,
        directory,
        movable,
        &family,
        close_root.as_deref(),
        confirmation,
        mode == CleanupMode::Prune && post_verify_follows,
    )
}

/// Return the family's idle sessions to the verified main checkout and prove
/// that the directory is free afterwards.
///
/// Each move is re-verified immediately before it is requested: the exact
/// session must still be a member of this directory's session family, must
/// still sit in the candidate (or already at the main checkout, in which
/// case it needs no move), and must not be running — checked together with
/// every other candidate occupant and with the sessions already returned by
/// this pass. The host operations are not globally atomic; the check only
/// catches changes observed before the next mutation.
#[allow(clippy::too_many_arguments)]
fn release_family(
    api: &dyn HostApi,
    target: &TargetResolver<'_>,
    directory: &Path,
    movable: Vec<String>,
    family: &[String],
    close_root: Option<&str>,
    confirmation: MovePolicy<'_>,
    skip_terminal_occupancy: bool,
) -> FamilyOutcome {
    let destination = match target.get().resolve() {
        Ok(path) => path.to_path_buf(),
        Err(reason) => {
            return FamilyOutcome::Keep(format!(
                "no verified main checkout to move the associated OpenCode session to: {reason}"
            ));
        }
    };
    let mut accepted: Vec<String> = Vec::with_capacity(movable.len());
    let mut pending: Vec<String> = Vec::with_capacity(movable.len());
    // Stage A: prove and request every safe sibling before waiting for any
    // accepted request to land.
    for id in &movable {
        // The exact session, as the host answers for it now.
        let located = match api.session(id) {
            Ok(located) if located.id != *id => {
                return FamilyOutcome::Keep(format!(
                    "the host answered for OpenCode session '{id}' with a different session '{}'",
                    crate::lifecycle::bounded(&located.id)
                ));
            }
            Ok(located) if !Path::new(&located.directory).is_absolute() => {
                return FamilyOutcome::Keep(format!(
                    "the host answered for OpenCode session '{id}' with a non-absolute location '{}'",
                    crate::lifecycle::bounded(&located.directory)
                ));
            }
            Ok(located) => located,
            Err(error) => {
                return FamilyOutcome::Keep(format!(
                    "OpenCode session '{id}' could not be located before its move: {}",
                    crate::lifecycle::bounded(&error.message)
                ));
            }
        };
        // The family proof must still hold for this exact session. A root is
        // proven by identity; a descendant is re-proven through its current
        // lineage edge.
        if !family.iter().any(|root| root == id) {
            match lineage(api, id, located.parent_id.as_deref(), family) {
                Ok(true) => {}
                Ok(false) => {
                    return FamilyOutcome::Keep(format!(
                        "OpenCode session '{id}' is no longer part of this directory's session family"
                    ));
                }
                Err(reason) => return FamilyOutcome::Keep(reason),
            }
        }
        // The session must still be where it was to be returned from. One
        // that already reached the main checkout needs no request; one that
        // moved anywhere else is not reclaimed from unrelated work.
        if same_directory(Path::new(&located.directory), &destination) {
            continue;
        }
        if !same_directory(Path::new(&located.directory), directory) {
            return FamilyOutcome::Keep(format!(
                "OpenCode session '{id}' is now in '{}', not the directory it was to be returned from",
                crate::lifecycle::bounded(&located.directory)
            ));
        }
        // Fresh running evidence for every candidate occupant, the intended
        // session, and everything this pass already requested: a session that
        // started running after an earlier request blocks the next one.
        if let Err(reason) = running_blocker(api, directory, close_root, Some(id), &accepted) {
            return FamilyOutcome::Keep(reason);
        }
        if let Err(error) = api.move_session(id, &destination) {
            return FamilyOutcome::Keep(format!(
                "moving the OpenCode session '{id}' failed: {}",
                crate::lifecycle::bounded(&error.message)
            ));
        }
        accepted.push(id.clone());
        // Acceptance is not relocation. Observe immediately, without starting
        // the wait budget: pending continues to the next sibling, while an
        // unsafe answer stops new requests and leaves accepted moves in place.
        match confirmation.observe_request(api, id, directory, &destination) {
            crate::lifecycle::cleanup::wait::RequestOutcome::Confirmed => {}
            crate::lifecycle::cleanup::wait::RequestOutcome::Pending => pending.push(id.clone()),
            crate::lifecycle::cleanup::wait::RequestOutcome::Unsafe(reason) => {
                return FamilyOutcome::Keep(reason);
            }
        }
    }
    // Stage B: one shared wait phase for all pending accepted requests.
    if let Err(reason) =
        confirmation.wait_pending(api, &mut pending, directory, &destination, || {
            running_blocker(api, directory, close_root, None, &accepted)
        })
    {
        return FamilyOutcome::Keep(reason);
    }
    // One successful lookup is not a vacated directory: a fresh complete
    // listing and the family's own answers must agree that nothing of ours
    // is hosted here any more.
    if !skip_terminal_occupancy {
        match occupants_of_directory(api, directory) {
            Ok(occupants) if !occupants.is_empty() => {
                return FamilyOutcome::Keep(format!(
                    "{} session(s) are still hosted here",
                    occupants.len()
                ));
            }
            Ok(_) => {}
            Err(error) => return FamilyOutcome::Keep(incomplete(&error)),
        }
        match locate_roots(api, family) {
            Ok(located) => {
                if let Some(root) = located
                    .located
                    .iter()
                    .find(|root| same_directory(Path::new(&root.directory), directory))
                {
                    return FamilyOutcome::Keep(format!(
                        "OpenCode session '{}' is still hosted here after the move request",
                        root.id
                    ));
                }
            }
            Err(reason) => return FamilyOutcome::Keep(reason),
        }
    }
    // The directory must still be free of running occupancy, and a session
    // this pass requested must not have started running either.
    if let Err(reason) = running_blocker(api, directory, close_root, None, &accepted) {
        return FamilyOutcome::Keep(reason);
    }
    FamilyOutcome::Released { sessions: movable }
}

/// The single running policy every phase of the shared assessment uses.
///
/// `close_root` is the exact closing session and is `Some` only in
/// [`CleanupMode::Close`]; every other mode passes `None`, so the exemption
/// cannot leak into prune or the preview. `intended` is the session about to
/// be moved, and `already_returned` are the sessions this pass relocated
/// earlier. Any host answer that cannot be read fails closed here, before the
/// next mutation.
fn running_blocker(
    api: &dyn HostApi,
    directory: &Path,
    close_root: Option<&str>,
    intended: Option<&str>,
    already_returned: &[String],
) -> Result<(), String> {
    let running = running_sessions(api)?;
    for (id, reported) in &running {
        if close_root == Some(id.as_str()) {
            continue;
        }
        if intended == Some(id.as_str()) {
            return Err(format!(
                "running OpenCode session '{id}' is the session about to be moved"
            ));
        }
        if already_returned.iter().any(|returned| returned == id) {
            return Err(format!(
                "running OpenCode session '{id}' started running after it was returned"
            ));
        }
        if same_directory(Path::new(reported), directory) {
            return Err(format!(
                "running OpenCode session '{id}' currently occupies this directory"
            ));
        }
    }
    Ok(())
}

/// The distinct `ses_` sessions the registry rows associate with one
/// directory. They are the family's roots and nothing else is.
pub(crate) fn root_sessions(associated: &[String]) -> Vec<String> {
    let mut roots: Vec<String> = associated
        .iter()
        .map(|session| session.trim().to_owned())
        .filter(|session| owns_session(session))
        .collect();
    roots.sort();
    roots.dedup();
    roots
}

/// The close chain's own session, which is a root of the family in
/// [`CleanupMode::Close`] only.
fn close_root(mode: CleanupMode, closing: Option<&str>) -> Option<String> {
    if mode != CleanupMode::Close {
        return None;
    }
    closing
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .filter(|id| owns_session(id))
        .map(str::to_owned)
}

/// Prove that `id` descends from one of the family's roots.
///
/// `start` is the lineage edge the occupancy listing reported for the
/// occupant. The chain is then read from the host, one authoritative answer
/// per edge. A chain that ends at a session outside the family is a foreign
/// chain, and an unknown, mismatched, cyclic, or over-long chain is
/// uncertainty: both keep the directory.
fn lineage(
    api: &dyn HostApi,
    id: &str,
    start: Option<&str>,
    family: &[String],
) -> Result<bool, String> {
    lineage_cached(api, id, start, family, &mut BTreeMap::new())
}

fn lineage_cached(
    api: &dyn HostApi,
    id: &str,
    start: Option<&str>,
    family: &[String],
    validated: &mut BTreeMap<String, (bool, usize)>,
) -> Result<bool, String> {
    let mut parent = match start {
        None => return Ok(false),
        Some(parent) => parent.to_owned(),
    };
    let mut visited: BTreeSet<String> = BTreeSet::new();
    visited.insert(id.to_owned());
    let mut path: Vec<String> = Vec::new();
    for step in 0..MAX_PARENT_EDGES {
        if !owns_session(&parent) {
            return Err(format!(
                "the parent lineage of OpenCode session '{id}' names an unusable parent '{parent}'"
            ));
        }
        if family.iter().any(|root| root == &parent) {
            for (index, ancestor) in path.iter().enumerate() {
                validated.insert(ancestor.clone(), (true, step - index + 1));
            }
            return Ok(true);
        }
        if visited.contains(&parent) {
            return Err(format!(
                "the parent lineage of OpenCode session '{id}' is cyclic"
            ));
        }
        if let Some(&(related, cost)) = validated.get(&parent) {
            if step + cost > MAX_PARENT_EDGES {
                return Err(format!(
                    "the parent lineage of OpenCode session '{id}' exceeds the {MAX_PARENT_EDGES}-edge limit"
                ));
            }
            for (index, ancestor) in path.iter().enumerate() {
                validated.insert(ancestor.clone(), (related, step - index + cost));
            }
            return Ok(related);
        }
        if !visited.insert(parent.clone()) {
            return Err(format!(
                "the parent lineage of OpenCode session '{id}' is cyclic"
            ));
        }
        path.push(parent.clone());
        let located = match api.session(&parent) {
            Ok(located) => located,
            Err(error) => {
                return Err(format!(
                    "the parent '{parent}' of OpenCode session '{id}' could not be located: {}",
                    crate::lifecycle::bounded(&error.message)
                ));
            }
        };
        if located.id != parent {
            return Err(format!(
                "the host answered for parent '{parent}' of OpenCode session '{id}' with a different session '{}'",
                crate::lifecycle::bounded(&located.id)
            ));
        }
        if !Path::new(&located.directory).is_absolute() {
            return Err(format!(
                "the host answered for parent '{parent}' of OpenCode session '{id}' with a non-absolute location '{}'",
                crate::lifecycle::bounded(&located.directory)
            ));
        }
        parent = match located.parent_id {
            None => {
                for (index, ancestor) in path.iter().enumerate() {
                    validated.insert(ancestor.clone(), (false, step - index + 1));
                }
                return Ok(false);
            }
            Some(next) => next,
        };
    }
    Err(format!(
        "the parent lineage of OpenCode session '{id}' exceeds the {MAX_PARENT_EDGES}-edge limit"
    ))
}

/// The authoritative answers of the family's roots. Every answer must name
/// the session that was asked for and report a usable absolute location. An
/// exact, authoritative `SessionNotFoundError` is the one absence signal; it
/// is returned separately so the caller can require the current occupancy
/// listing to agree before treating the session as gone. Transport,
/// authentication, malformed, or otherwise uncertain answers keep.
struct LocatedRoots {
    located: Vec<LocatedSession>,
    absent: Vec<String>,
}

fn locate_roots(api: &dyn HostApi, roots: &[String]) -> Result<LocatedRoots, String> {
    let mut located = Vec::with_capacity(roots.len());
    let mut absent = Vec::new();
    for (id, answer) in session_reads(api, roots) {
        match answer {
            Ok(session) if session.id != *id => {
                return Err(format!(
                    "the host answered for OpenCode session '{id}' with a different session '{}'",
                    crate::lifecycle::bounded(&session.id)
                ));
            }
            Ok(session) if !Path::new(&session.directory).is_absolute() => {
                return Err(format!(
                    "the host answered for OpenCode session '{id}' with a non-absolute location '{}'",
                    crate::lifecycle::bounded(&session.directory)
                ));
            }
            Ok(session) => located.push(session),
            Err(error) if error.is_session_not_found() => absent.push(id.clone()),
            Err(error) => {
                return Err(format!(
                    "OpenCode session '{id}' could not be located: {}",
                    crate::lifecycle::bounded(&error.message)
                ));
            }
        }
    }
    Ok(LocatedRoots { located, absent })
}

/// The connected service's currently running sessions and their reported
/// locations. Only a complete, self-consistent answer is usable.
pub(crate) fn running_sessions(api: &dyn HostApi) -> Result<Vec<(String, String)>, String> {
    let ids = api.active_sessions().map_err(|error| {
        format!(
            "the running-session query failed: {}",
            crate::lifecycle::bounded(&error.message)
        )
    })?;
    let mut seen = BTreeSet::new();
    let ids: Vec<_> = ids
        .into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect();
    let mut locations: Vec<(String, String)> = Vec::with_capacity(ids.len());
    for (id, answer) in session_reads(api, &ids) {
        let session = answer.map_err(|error| {
            format!(
                "running session '{id}' could not be located: {}",
                crate::lifecycle::bounded(&error.message)
            )
        })?;
        if session.id != *id {
            return Err(format!(
                "the host answered for running session '{id}' with a different session '{}'",
                crate::lifecycle::bounded(&session.id)
            ));
        }
        if !Path::new(&session.directory).is_absolute() {
            return Err(format!(
                "running session '{id}' reported a non-absolute directory"
            ));
        }
        locations.push((id.clone(), session.directory));
    }
    Ok(locations)
}

fn session_reads<'a>(
    api: &'a dyn HostApi,
    ids: &'a [String],
) -> impl Iterator<Item = (&'a String, Result<LocatedSession, ApiError>)> {
    ids.chunks(4).flat_map(move |chunk| {
        let mut reads = api.session_batch(chunk).into_iter();
        chunk.iter().map(move |id| {
            (
                id,
                reads
                    .next()
                    .map(|r| r.0)
                    .unwrap_or_else(|| Err(ApiError::plain("incomplete session lookup"))),
            )
        })
    })
}

/// The reason a directory that still hosts one of our sessions is kept.
fn hosted_reason(hosted: &[String]) -> String {
    match hosted {
        [single] => format!("OpenCode session '{single}' is still hosted here"),
        many => format!("{} OpenCode sessions are still hosted here", many.len()),
    }
}

fn incomplete(error: &ApiError) -> String {
    format!(
        "the OpenCode occupancy listing is incomplete: {}",
        crate::lifecycle::bounded(&error.message)
    )
}
