//! The injectable move-confirmation policy of the shared cleanup.
//!
//! An accepted `session.move` is not proof that the session relocated: the
//! host may defer delivery until the next prompt boundary. `issue close`,
//! `issue sync`, and the prune preview keep their historical no-wait
//! behaviour, while an actual prune may spend one invocation-shared short
//! budget confirming a pending move. The budget is policy about deliberate
//! polling, never a promise about the latency of an external command.
//!
//! The first read after an accepted move is always immediate. Only a readable
//! answer that still places the exact session in the old candidate enters the
//! wait loop; a destination is confirmed, and a third location, a mismatched
//! id, a non-absolute location, or an unreadable answer keeps immediately. The
//! loop never reissues the move and re-reads running state on every poll so a
//! session that starts running stops the wait.

use std::path::Path;

use crate::worktree::opencode::{LocatedSession, OpenCodeApi};
use crate::worktree::{bounded, same_directory};

/// Which confirmation discipline one cleanup pass uses.
#[derive(Clone, Copy)]
pub(crate) enum MovePolicy {
    /// Historical behaviour: one immediate read, no waiting.
    NoWait,
}

/// Where the host currently places an exact session, reduced to the three
/// answers the confirmation distinguishes.
enum Placement {
    Destination,
    Old,
    Third(String),
    WrongId(String),
    NonAbsolute(String),
}

/// The immediate result of one accepted move request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RequestOutcome {
    /// The exact session already sits at the verified destination.
    Confirmed,
    /// The request was accepted and the session still reports the old candidate.
    Pending,
    /// The answer is unsafe; stop issuing new requests.
    Unsafe(String),
}

impl MovePolicy {
    /// Observe one accepted move immediately without starting the wait budget.
    pub(crate) fn observe_request(
        &self,
        api: &dyn OpenCodeApi,
        id: &str,
        old: &Path,
        destination: &Path,
    ) -> RequestOutcome {
        match self.observe(api, id, old, destination) {
            Ok(Placement::Destination) => RequestOutcome::Confirmed,
            Ok(Placement::Old) => RequestOutcome::Pending,
            Ok(other) => RequestOutcome::Unsafe(self.keep_reason(id, other)),
            Err(reason) => RequestOutcome::Unsafe(reason),
        }
    }

    fn keep_reason(&self, id: &str, placement: Placement) -> String {
        match placement {
            Placement::WrongId(other) => format!(
                "the host answered for the moved OpenCode session '{id}' with a different session '{}'",
                bounded(&other)
            ),
            Placement::NonAbsolute(location) => format!(
                "the host answered for the moved OpenCode session '{id}' with a non-absolute location '{}'",
                bounded(&location)
            ),
            Placement::Third(location) => format!(
                "OpenCode session '{id}' is now in '{}', not the directory it was to be returned from",
                bounded(&location)
            ),
            Placement::Destination | Placement::Old => String::new(),
        }
    }

    fn observe(
        &self,
        api: &dyn OpenCodeApi,
        id: &str,
        old: &Path,
        destination: &Path,
    ) -> Result<Placement, String> {
        let located = match api.session(id) {
            Ok(located) => located,
            Err(error) => {
                return Err(format!(
                    "the OpenCode session '{id}' could not be confirmed after the move request: {}",
                    bounded(&error.message)
                ));
            }
        };
        Ok(placement(located, id, old, destination))
    }
}

fn placement(located: LocatedSession, id: &str, old: &Path, destination: &Path) -> Placement {
    if located.id != id {
        return Placement::WrongId(located.id);
    }
    if !Path::new(&located.directory).is_absolute() {
        return Placement::NonAbsolute(located.directory);
    }
    let reported = Path::new(&located.directory);
    if same_directory(reported, destination) {
        Placement::Destination
    } else if same_directory(reported, old) {
        Placement::Old
    } else {
        Placement::Third(located.directory)
    }
}

pub(super) fn not_left(id: &str) -> String {
    format!("the OpenCode session '{id}' has not left the directory yet")
}
