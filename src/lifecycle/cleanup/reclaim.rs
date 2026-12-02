use std::path::Path;

use crate::infra::storage::Storage;
use crate::worktree::probe::path_absent;
use crate::worktree::registry::{self, DirectoryRecord};

pub(super) fn after_removal(
    storage: &Storage,
    identity: &str,
    expected: &DirectoryRecord,
) -> Result<(), String> {
    reclaim(
        expected,
        || {
            Ok(super::context::load_repository(storage, identity)?
                .into_iter()
                .find(|record| record.directory_id == expected.directory_id))
        },
        || path_absent(Path::new(&expected.worktree_path)),
        || {
            registry::remove_directory(storage, identity, &expected.directory_id)
                .map_err(|error| error.message)
        },
    )
}

fn reclaim(
    expected: &DirectoryRecord,
    mut read: impl FnMut() -> Result<Option<DirectoryRecord>, String>,
    absent: impl FnOnce() -> Result<bool, String>,
    remove: impl FnOnce() -> Result<u64, String>,
) -> Result<(), String> {
    let Some(fresh) = read()? else {
        return Ok(());
    };
    if &fresh != expected {
        return Err("directory registration changed after removal; retained".to_owned());
    }
    if !absent()? {
        return Err("directory path reappeared after removal; registration retained".to_owned());
    }
    match remove()? {
        1 => Ok(()),
        0 if read()?.is_none() => Ok(()),
        _ => Err("directory registration changed during reclamation".to_owned()),
    }
}
