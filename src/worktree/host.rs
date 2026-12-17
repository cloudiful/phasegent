use super::opencode;
pub(crate) use super::opencode::{
    ApiError, Inventory, LocatedSession, OpenCodeApi as HostApi, all_sessions, cache_base_dir,
    occupants_of_directory, projects,
};

pub(crate) fn production() -> impl HostApi + Inventory {
    opencode::ProcessOpenCodeApi::new()
}

pub(crate) fn owns_session(session: &str) -> bool {
    opencode::is_opencode_session(session)
}
