use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::cli::print_json;
use crate::infra::storage::Storage;
use crate::worktree::{
    self, DirectoryRecord, ProcessWorktreeRunner, WorktreeError, WorktreeRunner, git, registry,
};

use super::storage_error;

#[derive(Debug, Serialize)]
struct DetachLegacyJson {
    directory_id: String,
    repo_identity: String,
    bare_issues: Vec<u64>,
    applied: bool,
    removed: usize,
}

fn verified_main_checkout(runner: &dyn WorktreeRunner) -> Result<(PathBuf, String), WorktreeError> {
    let cwd = std::env::current_dir().map_err(|error| {
        WorktreeError::new(
            "state",
            format!("could not resolve current directory: {error}"),
        )
    })?;
    let path = cwd.canonicalize().map_err(|error| {
        WorktreeError::new(
            "state",
            format!("could not resolve current checkout path: {error}"),
        )
    })?;
    let root = git::checkout_root(runner, &path)?;
    if root != path {
        return Err(WorktreeError::new(
            "state",
            "worktree detach-legacy must run at the current main checkout root",
        ));
    }
    let (git_dir, common) = git::checkout_git_dirs(runner, &path)?;
    if !worktree::same_directory(Path::new(&git_dir), Path::new(&common)) {
        return Err(WorktreeError::new(
            "state",
            "worktree detach-legacy must run at the current main checkout root",
        ));
    }
    let identity = worktree::repo_identity(runner, &path)?;
    if !worktree::same_directory(Path::new(&identity), Path::new(&common)) {
        return Err(WorktreeError::new(
            "identity",
            "the checkout repository identity does not match its Git common directory",
        ));
    }
    Ok((path, identity))
}

fn bare_issues(record: &DirectoryRecord) -> Vec<u64> {
    let mut issues: Vec<u64> = record
        .legacy_issues
        .iter()
        .filter(|issue| {
            issue.provider.is_empty() && issue.project.is_empty() && issue.external_id == 0
        })
        .map(|issue| issue.issue)
        .collect();
    issues.sort_unstable();
    issues.dedup();
    issues
}

fn find_main_record(
    storage: &Storage,
    identity: &str,
    path: &Path,
) -> Result<DirectoryRecord, WorktreeError> {
    let canonical = worktree::canonical_or_self(path);
    registry::load_records(storage, Some(identity))?
        .into_iter()
        .find(|record| record.canonical_path() == canonical)
        .ok_or_else(|| {
            WorktreeError::new(
                "conflict",
                "no registered directory matches the verified current main checkout",
            )
        })
}

fn sorted_expected(expected: &[u64]) -> Result<Vec<u64>, WorktreeError> {
    if expected.is_empty() {
        return Err(WorktreeError::new(
            "argument",
            "detaching legacy associations requires at least one expected issue",
        ));
    }
    let mut sorted = expected.to_vec();
    sorted.sort_unstable();
    if sorted
        .iter()
        .any(|issue| *issue == 0 || *issue > i64::MAX as u64)
        || sorted.windows(2).any(|pair| pair[0] == pair[1])
    {
        return Err(WorktreeError::new(
            "argument",
            "expected issues must be unique positive integers within range",
        ));
    }
    Ok(sorted)
}

fn preview(runner: &dyn WorktreeRunner) -> Result<DetachLegacyJson, WorktreeError> {
    let (path, identity) = verified_main_checkout(runner)?;
    let storage = Storage::open_existing_read_only()
        .map_err(|error| WorktreeError::new("storage", error))?
        .ok_or_else(|| WorktreeError::new("storage", "no worktree registry database is present"))?;
    let record = find_main_record(&storage, &identity, &path)?;
    let issues = bare_issues(&record);
    Ok(DetachLegacyJson {
        directory_id: record.directory_id,
        repo_identity: identity,
        bare_issues: issues,
        applied: false,
        removed: 0,
    })
}

fn apply(
    runner: &dyn WorktreeRunner,
    directory_id: &str,
    expected: &[u64],
) -> Result<DetachLegacyJson, WorktreeError> {
    let expected = sorted_expected(expected)?;
    let (initial_path, initial_identity) = verified_main_checkout(runner)?;
    let _lock = worktree::operation_lock::acquire(&initial_identity)?;
    let (fresh_path, fresh_identity) = verified_main_checkout(runner)?;
    if fresh_path != initial_path || fresh_identity != initial_identity {
        return Err(WorktreeError::new(
            "conflict",
            "the verified main checkout changed while acquiring the operation lock",
        ));
    }
    let existing = Storage::open_existing_read_only()
        .map_err(|error| WorktreeError::new("storage", error))?
        .ok_or_else(|| WorktreeError::new("storage", "no worktree registry database is present"))?;
    let record = find_main_record(&existing, &fresh_identity, &fresh_path)?;
    if record.directory_id != directory_id {
        return Err(WorktreeError::new(
            "conflict",
            "the directory id does not match the verified current main checkout",
        ));
    }
    if bare_issues(&record) != expected {
        return Err(WorktreeError::new(
            "conflict",
            "the expected bare legacy issue list does not match the current registry set",
        ));
    }
    drop(existing);
    let storage = Storage::open().map_err(|error| WorktreeError::new("storage", error))?;
    registry::ensure_schema(&storage).map_err(|error| WorktreeError::new("storage", error))?;
    let removed = registry::detach_legacy_associations(
        &storage,
        &fresh_identity,
        directory_id,
        &fresh_path,
        &expected,
    )?;
    Ok(DetachLegacyJson {
        directory_id: directory_id.to_owned(),
        repo_identity: fresh_identity,
        bare_issues: removed.clone(),
        applied: true,
        removed: removed.len(),
    })
}

pub(crate) fn execute_detach_legacy(
    apply_requested: bool,
    directory_id: Option<&str>,
    issues: &[u64],
) -> i32 {
    let runner = ProcessWorktreeRunner::new();
    let result = if apply_requested {
        let Some(directory_id) = directory_id else {
            return storage_error(&WorktreeError::new(
                "argument",
                "worktree detach-legacy --apply requires --directory-id",
            ));
        };
        if directory_id.trim().is_empty() {
            return storage_error(&WorktreeError::new(
                "argument",
                "worktree detach-legacy --apply requires a non-empty --directory-id",
            ));
        }
        apply(&runner, directory_id, issues)
    } else {
        preview(&runner)
    };
    match result {
        Ok(outcome) => print_json(&outcome),
        Err(error) => storage_error(&error),
    }
}
